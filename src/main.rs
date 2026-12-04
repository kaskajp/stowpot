use anyhow::{Context, ensure};
use clap::{Parser, Subcommand};
use std::{io::Write, net::SocketAddr};
use stowpot::{
    connect_database, credentials,
    ids::{TokenId, UserId},
    router,
    storage::Storage,
};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[arg(
        long,
        env = "STOWPOT_LISTEN",
        default_value = "127.0.0.1:8080",
        global = true
    )]
    listen: SocketAddr,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    Serve,
    /// Initialize the CMS administrator and print its first admin token once.
    Bootstrap {
        name: String,
    },
    /// Issue a scoped token for a user.
    IssueToken {
        user_id: UserId,
        #[arg(long, value_enum)]
        scope: credentials::Scope,
    },
    /// Revoke a token by ID.
    RevokeToken {
        token_id: TokenId,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Command::Serve);
    let is_server = matches!(command, Command::Serve);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(move || -> Box<dyn Write> {
            if is_server {
                Box::new(std::io::stdout())
            } else {
                Box::new(std::io::stderr())
            }
        })
        .json()
        .init();

    let database_url = std::env::var("DATABASE_URL").ok();
    let pool = connect_database(database_url.as_deref())
        .await
        .context("could not initialize PostgreSQL")?;
    match command {
        Command::Serve => {
            let storage = Storage::from_env()?;
            let listener = tokio::net::TcpListener::bind(cli.listen)
                .await
                .context("could not bind HTTP listener")?;
            tracing::info!(address = %listener.local_addr()?, "Stowpot listening");
            axum::serve(listener, router(pool, storage))
                .with_graceful_shutdown(shutdown())
                .await?;
        }
        Command::Bootstrap { name } => {
            let issued = credentials::bootstrap(&pool, &name).await?;
            println!("{}", serde_json::to_string(&issued)?);
        }
        Command::IssueToken { user_id, scope } => {
            let issued = credentials::issue_token(&pool, user_id, scope).await?;
            println!("{}", serde_json::to_string(&issued)?);
        }
        Command::RevokeToken { token_id } => {
            ensure!(
                credentials::revoke_token(&pool, token_id).await?,
                "no active token with that ID"
            );
        }
    }
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        return;
    }

    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "could not listen for shutdown");
        std::future::pending::<()>().await;
    }
}
