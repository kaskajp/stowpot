mod assets;
mod content_types;
pub mod credentials;
mod error;
mod idempotency;
pub mod ids;
mod items;
mod mcp;
mod pagination;
pub mod storage;
mod users;
mod web;

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::time::Duration;

pub use web::router;

pub async fn connect_database(database_url: Option<&str>) -> anyhow::Result<PgPool> {
    let options = match database_url {
        Some(url) => url.parse()?,
        None => PgConnectOptions::new(),
    };
    let pool = PgPoolOptions::new()
        .max_connections(12)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await?;
    sqlx::migrate!().run(&pool).await?;
    Ok(pool)
}
