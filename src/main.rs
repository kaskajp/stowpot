use anyhow::{Context, ensure};
use clap::{Parser, Subcommand};
use std::{io::Write, net::SocketAddr, path::PathBuf, time::Duration};
use stowpot::{
    apple::AppleSignIn,
    audio::AudioTranscoder,
    connect_database, credentials,
    extraction::Extractor,
    ids::{TokenId, UserId},
    image_enrichment::ImageEnrichmentWorker,
    lifecycle,
    oauth::OAuth,
    ocr::{OcrConfig, OcrWorker},
    router_with_sign_in,
    scan::Scanner,
    storage::Storage,
    thumbnails::Thumbnailer,
    video::VideoTranscoder,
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
    #[arg(long, env = "STOWPOT_ENABLE_MEDIA_GRANTS", default_value_t = false)]
    enable_media_grants: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    Serve,
    /// Permanently remove files whose trash retention has expired.
    Purge {
        #[arg(long)]
        once: bool,
    },
    /// Scan quarantined uploads with a private clamd daemon.
    Scan {
        #[arg(long, env = "STOWPOT_CLAMD_ADDR")]
        clamd: String,
        #[arg(long, env = "STOWPOT_SCAN_MAX_BYTES", default_value_t = 100 * 1024 * 1024)]
        max_file_bytes: i64,
        #[arg(long, env = "STOWPOT_SCAN_TIMEOUT_SECONDS", default_value_t = 300)]
        timeout_seconds: u64,
        #[arg(long)]
        once: bool,
    },
    /// Generate private JPEG previews for scanned image assets.
    Thumbnail {
        #[arg(long, env = "STOWPOT_VIPS", default_value = "vips")]
        vips: PathBuf,
        #[arg(long, env = "STOWPOT_THUMBNAIL_TIMEOUT_SECONDS", default_value_t = 60)]
        timeout_seconds: u64,
        #[arg(long)]
        once: bool,
    },
    /// Generate search suggestions with a local Ollama vision model.
    EnrichImages {
        #[arg(long, env = "STOWPOT_IMAGE_ENRICHMENT_MODEL")]
        model: String,
        #[arg(long, env = "STOWPOT_OLLAMA_PORT", default_value_t = 11434)]
        ollama_port: u16,
        #[arg(
            long,
            env = "STOWPOT_IMAGE_ENRICHMENT_TIMEOUT_SECONDS",
            default_value_t = 120
        )]
        timeout_seconds: u64,
        #[arg(long)]
        once: bool,
    },
    /// Extract searchable metadata and text from scanned assets.
    Extract {
        #[arg(long, env = "STOWPOT_EXIFTOOL", default_value = "exiftool")]
        exiftool: PathBuf,
        #[arg(long, env = "STOWPOT_PDFTOTEXT", default_value = "pdftotext")]
        pdftotext: PathBuf,
        #[arg(long, env = "STOWPOT_EXTRACTION_TIMEOUT_SECONDS", default_value_t = 60)]
        timeout_seconds: u64,
        #[arg(long)]
        once: bool,
    },
    /// Recognize searchable text in scanned images and PDFs.
    Ocr {
        #[arg(long, env = "STOWPOT_TESSERACT", default_value = "tesseract")]
        tesseract: PathBuf,
        #[arg(long, env = "STOWPOT_PDFTOTEXT", default_value = "pdftotext")]
        pdftotext: PathBuf,
        #[arg(long, env = "STOWPOT_PDFTOPPM", default_value = "pdftoppm")]
        pdftoppm: PathBuf,
        #[arg(long, env = "STOWPOT_OCR_LANGUAGES", default_value = "eng")]
        languages: String,
        #[arg(long, env = "STOWPOT_TESSDATA")]
        tessdata: Option<PathBuf>,
        #[arg(long, env = "STOWPOT_OCR_TIMEOUT_SECONDS", default_value_t = 120)]
        timeout_seconds: u64,
        #[arg(long)]
        once: bool,
    },
    /// Create seekable private AAC playback copies of cleared audio assets.
    Audio {
        #[arg(long, env = "STOWPOT_FFMPEG", default_value = "ffmpeg")]
        ffmpeg: PathBuf,
        #[arg(long, env = "STOWPOT_FFPROBE", default_value = "ffprobe")]
        ffprobe: PathBuf,
        #[arg(long, env = "STOWPOT_AUDIO_TIMEOUT_SECONDS", default_value_t = 300)]
        timeout_seconds: u64,
        #[arg(long)]
        once: bool,
    },
    /// Encode cleared videos as private adaptive HLS.
    Video {
        #[arg(long, env = "STOWPOT_FFMPEG", default_value = "ffmpeg")]
        ffmpeg: PathBuf,
        #[arg(long, env = "STOWPOT_FFPROBE", default_value = "ffprobe")]
        ffprobe: PathBuf,
        #[arg(long, env = "STOWPOT_VIDEO_TIMEOUT_SECONDS", default_value_t = 1800)]
        timeout_seconds: u64,
        #[arg(long)]
        once: bool,
    },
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
    let log_to_stdout = matches!(
        command,
        Command::Serve
            | Command::Purge { once: false }
            | Command::Scan { once: false, .. }
            | Command::Thumbnail { once: false, .. }
            | Command::EnrichImages { once: false, .. }
            | Command::Extract { once: false, .. }
            | Command::Ocr { once: false, .. }
            | Command::Audio { once: false, .. }
            | Command::Video { once: false, .. }
    );
    // Stateless MCP starts and stops a service for every request.
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,rmcp::service=warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(move || -> Box<dyn Write> {
            if log_to_stdout {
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
            let public_url = public_url()?;
            let oauth = OAuth::from_env(public_url.as_ref())?;
            let apple = AppleSignIn::from_env(public_url.as_ref())?;
            let listener = tokio::net::TcpListener::bind(cli.listen)
                .await
                .context("could not bind HTTP listener")?;
            tracing::info!(address = %listener.local_addr()?, "Stowpot listening");
            axum::serve(
                listener,
                router_with_sign_in(
                    pool,
                    storage,
                    cli.enable_media_grants,
                    oauth,
                    public_url.as_ref(),
                    apple,
                ),
            )
            .with_graceful_shutdown(shutdown())
            .await?;
        }
        Command::Purge { once } => {
            let storage = Storage::from_env()?;
            if once {
                let claimed = lifecycle::purge_one(&pool, &storage).await?;
                tracing::info!(claimed, "purge command complete");
            } else {
                tracing::info!("purge worker started");
                tokio::select! {
                    result = lifecycle::run_purge(&pool, &storage) => result?,
                    _ = shutdown() => {},
                }
            }
        }
        Command::Scan {
            clamd,
            max_file_bytes,
            timeout_seconds,
            once,
        } => {
            let storage = Storage::from_env()?;
            let scanner =
                Scanner::new(clamd, max_file_bytes, Duration::from_secs(timeout_seconds))?;
            if once {
                let claimed = scanner.scan_one(&pool, &storage).await?;
                tracing::info!(claimed, "scan command complete");
            } else {
                tracing::info!("scan worker started");
                tokio::select! {
                    result = scanner.run(&pool, &storage) => result?,
                    _ = shutdown() => {},
                }
            }
        }
        Command::Thumbnail {
            vips,
            timeout_seconds,
            once,
        } => {
            let storage = Storage::from_env()?;
            let worker = Thumbnailer::new(vips, Duration::from_secs(timeout_seconds))?;
            if once {
                let claimed = worker.run_one(&pool, &storage).await?;
                tracing::info!(claimed, "thumbnail command complete");
            } else {
                tracing::info!("thumbnail worker started");
                tokio::select! {
                    result = worker.run(&pool, &storage) => result?,
                    _ = shutdown() => {},
                }
            }
        }
        Command::EnrichImages {
            model,
            ollama_port,
            timeout_seconds,
            once,
        } => {
            let storage = Storage::from_env()?;
            let worker = ImageEnrichmentWorker::new(
                model,
                ollama_port,
                Duration::from_secs(timeout_seconds),
            )?;
            if once {
                let claimed = worker.run_one(&pool, &storage).await?;
                tracing::info!(claimed, "image enrichment command complete");
            } else {
                tracing::info!("image enrichment worker started");
                tokio::select! {
                    result = worker.run(&pool, &storage) => result?,
                    _ = shutdown() => {},
                }
            }
        }
        Command::Extract {
            exiftool,
            pdftotext,
            timeout_seconds,
            once,
        } => {
            let storage = Storage::from_env()?;
            let worker = Extractor::new(exiftool, pdftotext, Duration::from_secs(timeout_seconds))?;
            if once {
                let claimed = worker.run_one(&pool, &storage).await?;
                tracing::info!(claimed, "extraction command complete");
            } else {
                tracing::info!("extraction worker started");
                tokio::select! {
                    result = worker.run(&pool, &storage) => result?,
                    _ = shutdown() => {},
                }
            }
        }
        Command::Ocr {
            tesseract,
            pdftotext,
            pdftoppm,
            languages,
            tessdata,
            timeout_seconds,
            once,
        } => {
            let storage = Storage::from_env()?;
            let worker = OcrWorker::new(OcrConfig {
                tesseract,
                pdftotext,
                pdftoppm,
                languages,
                tessdata,
                timeout: Duration::from_secs(timeout_seconds),
            })?;
            worker
                .check_models()
                .await
                .context("could not initialize OCR")?;
            if once {
                let claimed = worker.run_one(&pool, &storage).await?;
                tracing::info!(claimed, "OCR command complete");
            } else {
                tracing::info!("OCR worker started");
                tokio::select! {
                    result = worker.run(&pool, &storage) => result?,
                    _ = shutdown() => {},
                }
            }
        }
        Command::Audio {
            ffmpeg,
            ffprobe,
            timeout_seconds,
            once,
        } => {
            let storage = Storage::from_env()?;
            let worker =
                AudioTranscoder::new(ffmpeg, ffprobe, Duration::from_secs(timeout_seconds))?;
            if once {
                let claimed = worker.run_one(&pool, &storage).await?;
                tracing::info!(claimed, "audio command complete");
            } else {
                tracing::info!("audio worker started");
                tokio::select! {
                    result = worker.run(&pool, &storage) => result?,
                    _ = shutdown() => {},
                }
            }
        }
        Command::Video {
            ffmpeg,
            ffprobe,
            timeout_seconds,
            once,
        } => {
            let storage = Storage::from_env()?;
            let worker =
                VideoTranscoder::new(ffmpeg, ffprobe, Duration::from_secs(timeout_seconds))?;
            if once {
                let claimed = worker.run_one(&pool, &storage).await?;
                tracing::info!(claimed, "video command complete");
            } else {
                tracing::info!("video worker started");
                tokio::select! {
                    result = worker.run(&pool, &storage) => result?,
                    _ = shutdown() => {},
                }
            }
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

fn public_url() -> anyhow::Result<Option<reqwest::Url>> {
    let value = match std::env::var("STOWPOT_PUBLIC_URL") {
        Ok(value) if !value.is_empty() => value,
        Ok(_) | Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let url = reqwest::Url::parse(&value).context("invalid STOWPOT_PUBLIC_URL")?;
    ensure!(
        url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "STOWPOT_PUBLIC_URL must be an HTTPS origin"
    );
    Ok(Some(url))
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
