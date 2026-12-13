pub mod apple;
mod asset_revisions;
mod assets;
pub mod audio;
mod content_types;
pub mod credentials;
mod download;
mod error;
pub mod extraction;
mod grants;
mod households;
mod idempotency;
pub mod ids;
pub mod image_enrichment;
mod imports;
mod items;
pub mod lifecycle;
mod mcp;
mod media;
mod metrics;
pub mod oauth;
pub mod ocr;
mod pagination;
mod personal;
mod processing;
mod public_assets;
pub mod scan;
pub mod storage;
pub mod thumbnails;
mod users;
pub mod video;
mod web;

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::time::Duration;

pub use web::{router, router_with_media_grants, router_with_options, router_with_sign_in};

pub async fn connect_database(database_url: Option<&str>) -> anyhow::Result<PgPool> {
    let max_connections = match std::env::var("STOWPOT_DB_MAX_CONNECTIONS") {
        Ok(value) => value.parse::<u32>()?,
        Err(std::env::VarError::NotPresent) => 12,
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        (1..=128).contains(&max_connections),
        "database connection limit must be between 1 and 128"
    );
    let options = match database_url {
        Some(url) => url.parse()?,
        None => PgConnectOptions::new(),
    };
    let pool = PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await?;
    sqlx::migrate!().run(&pool).await?;
    Ok(pool)
}
