use crate::{
    assets,
    credentials::Principal,
    error::Error,
    ids::{AssetId, CmsId, ThumbnailClaimId},
    storage::Storage,
};
use anyhow::ensure;
use imagesize::ImageSize;
use schemars::JsonSchema;
use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{fs::File, io::AsyncReadExt, process::Command};

const SIDE: usize = 512;
const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_INPUT_PIXELS: usize = 64_000_000;
const MAX_INPUT_SIDE: usize = 32_768;
const MAX_OUTPUT_BYTES: u64 = 1024 * 1024;
const OUTPUT_FILE: &str = "preview.jpg";
const MAX_ATTEMPTS: i32 = 3;

#[derive(Clone, Copy, Eq, JsonSchema, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_thumbnail_status", rename_all = "snake_case")]
enum Status {
    Pending,
    Ready,
    Unsupported,
    Failed,
}

#[derive(Clone, Copy, Debug, JsonSchema, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_thumbnail_failure", rename_all = "snake_case")]
enum Failure {
    InvalidImage,
    SourceLimit,
    StorageUnavailable,
    ProcessorUnavailable,
    ProcessorFailed,
    TimedOut,
}

impl Failure {
    fn retryable(self) -> bool {
        matches!(
            self,
            Self::StorageUnavailable | Self::ProcessorUnavailable | Self::TimedOut
        )
    }
}

#[derive(FromRow)]
struct Claim {
    workspace_id: CmsId,
    asset_id: AssetId,
    claim_id: ThumbnailClaimId,
    attempts: i32,
    storage_location: String,
    size_bytes: i64,
}

struct Preview {
    temporary: tempfile::TempDir,
    width: i32,
    height: i32,
    size_bytes: i64,
}

pub struct Thumbnailer {
    executable: PathBuf,
    timeout: Duration,
}

impl Thumbnailer {
    pub fn new(executable: PathBuf, timeout: Duration) -> anyhow::Result<Self> {
        ensure!(
            !executable.as_os_str().is_empty(),
            "libvips executable is required"
        );
        ensure!(
            !timeout.is_zero() && timeout <= Duration::from_secs(600),
            "thumbnail timeout must be greater than zero and at most ten minutes"
        );
        Ok(Self {
            executable,
            timeout,
        })
    }

    pub async fn run(&self, pool: &PgPool, storage: &Storage) -> anyhow::Result<()> {
        loop {
            if !self.run_one(pool, storage).await? {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }

    pub async fn run_one(&self, pool: &PgPool, storage: &Storage) -> anyhow::Result<bool> {
        let Some(claim) = self.claim(pool).await? else {
            return Ok(false);
        };
        let outcome = tokio::time::timeout(self.timeout, self.render(storage, &claim))
            .await
            .unwrap_or(Err(Failure::TimedOut));
        match outcome {
            Ok(Some(preview)) => self.publish(pool, storage, &claim, preview).await?,
            Ok(None) => finish_without_preview(pool, &claim, None).await?,
            Err(failure) => finish_without_preview(pool, &claim, Some(failure)).await?,
        }
        Ok(true)
    }

    async fn claim(&self, pool: &PgPool) -> Result<Option<Claim>, sqlx::Error> {
        let lease = self.timeout.as_secs() as i64 + 30;
        sqlx::query_as(
            "WITH next AS (
                 SELECT t.workspace_id, t.asset_id, a.storage_location, a.size_bytes
                 FROM asset_thumbnails t
                 JOIN assets a ON (a.workspace_id, a.id) = (t.workspace_id, t.asset_id)
                 WHERE t.status = 'pending' AND a.status = 'ready' AND a.trashed_at IS NULL AND t.available_at <= now()
                   AND (t.lease_until IS NULL OR t.lease_until <= now())
                 ORDER BY t.available_at, t.asset_id
                 LIMIT 1 FOR UPDATE OF t, a SKIP LOCKED
             )
             UPDATE asset_thumbnails t
             SET claim_id = $1, lease_until = now() + $2::bigint * interval '1 second',
                 attempts = t.attempts + 1
             FROM next
             WHERE (t.workspace_id, t.asset_id) = (next.workspace_id, next.asset_id)
             RETURNING t.workspace_id, t.asset_id, t.claim_id, t.attempts, next.storage_location, next.size_bytes",
        )
        .bind(ThumbnailClaimId::generate())
        .bind(lease)
        .fetch_optional(pool)
        .await
    }

    async fn render(&self, storage: &Storage, claim: &Claim) -> Result<Option<Preview>, Failure> {
        let directory = storage
            .directory(&claim.storage_location)
            .map_err(|_| Failure::StorageUnavailable)?;
        let input = Storage::file_path(directory, claim.asset_id);
        let source_size = claim.size_bytes as u64;
        let probe = tokio::task::spawn_blocking(move || probe_image(&input, source_size))
            .await
            .map_err(|_| Failure::InvalidImage)??;
        let Some(source) = probe else {
            return Ok(None);
        };

        let directory_for_temp = directory.to_owned();
        let temporary = tokio::task::spawn_blocking(move || {
            tempfile::Builder::new()
                .prefix(".thumbnail-")
                .tempdir_in(directory_for_temp)
        })
        .await
        .map_err(|_| Failure::StorageUnavailable)?
        .map_err(|_| Failure::StorageUnavailable)?;
        let temporary_name = temporary
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(Failure::StorageUnavailable)?;
        let output = format!("{temporary_name}/{OUTPUT_FILE}[Q=82,strip]");
        let mut command = Command::new(&self.executable);
        command.env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        #[cfg(windows)]
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", system_root);
        }
        let status = command
            .current_dir(directory)
            .env("VIPS_CONCURRENCY", "1")
            .arg("thumbnail")
            .arg(format!("{}.staged", claim.asset_id))
            .arg(output)
            .args(["512", "--height=512", "--size=down", "--fail-on=warning"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await
            .map_err(|_| Failure::ProcessorUnavailable)?;
        if !status.success() {
            return Err(Failure::ProcessorFailed);
        }

        let preview_path = temporary.path().join(OUTPUT_FILE);
        let (width, height, size_bytes) =
            tokio::task::spawn_blocking(move || verify_output(&preview_path, source))
                .await
                .map_err(|_| Failure::ProcessorFailed)??;
        Ok(Some(Preview {
            temporary,
            width,
            height,
            size_bytes,
        }))
    }

    async fn publish(
        &self,
        pool: &PgPool,
        storage: &Storage,
        claim: &Claim,
        preview: Preview,
    ) -> anyhow::Result<()> {
        let mut transaction = pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE asset_thumbnails
             SET status = 'ready', width = $4, height = $5, size_bytes = $6,
                 failure = NULL, claim_id = NULL, lease_until = NULL
             WHERE (workspace_id, asset_id, claim_id) = ($1, $2, $3) AND status = 'pending'",
        )
        .bind(claim.workspace_id)
        .bind(claim.asset_id)
        .bind(claim.claim_id)
        .bind(preview.width)
        .bind(preview.height)
        .bind(preview.size_bytes)
        .execute(&mut *transaction)
        .await?;
        if updated.rows_affected() == 0 {
            transaction.rollback().await?;
            return Ok(());
        }

        let directory = storage.directory(&claim.storage_location)?;
        let path = Storage::thumbnail_path(directory, claim.asset_id);
        if Storage::publish_file(
            &preview.temporary.path().join(OUTPUT_FILE),
            &path,
            directory,
        )
        .await
        .is_err()
        {
            transaction.rollback().await?;
            finish_without_preview(pool, claim, Some(Failure::StorageUnavailable)).await?;
            return Ok(());
        }
        transaction.commit().await?;
        tracing::debug!(asset_id = %claim.asset_id, "thumbnail ready");
        Ok(())
    }
}

fn probe_image(path: &Path, expected_size: u64) -> Result<Option<ImageSize>, Failure> {
    let source = std::fs::File::open(path).map_err(|_| Failure::StorageUnavailable)?;
    if source
        .metadata()
        .map_err(|_| Failure::StorageUnavailable)?
        .len()
        != expected_size
    {
        return Err(Failure::StorageUnavailable);
    }
    let mut reader = std::io::BufReader::new(source);
    let kind = match imagesize::reader_type(&mut reader) {
        Ok(kind) => kind,
        Err(imagesize::ImageError::NotSupported) => return Ok(None),
        Err(imagesize::ImageError::IoError(error)) if error.kind() == ErrorKind::UnexpectedEof => {
            return Ok(None);
        }
        Err(_) => return Err(Failure::InvalidImage),
    };
    if !matches!(
        kind,
        imagesize::ImageType::Jpeg | imagesize::ImageType::Png | imagesize::ImageType::Webp
    ) {
        return Ok(None);
    }
    if expected_size > MAX_INPUT_BYTES {
        return Err(Failure::SourceLimit);
    }
    let size = kind
        .reader_size(&mut reader)
        .map_err(|_| Failure::InvalidImage)?;
    if !(1..=MAX_INPUT_SIDE).contains(&size.width)
        || !(1..=MAX_INPUT_SIDE).contains(&size.height)
        || size.width.saturating_mul(size.height) > MAX_INPUT_PIXELS
    {
        return Err(Failure::SourceLimit);
    }
    Ok(Some(size))
}

fn verify_output(path: &Path, source: ImageSize) -> Result<(i32, i32, i64), Failure> {
    let preview = std::fs::File::open(path).map_err(|_| Failure::ProcessorFailed)?;
    let size_bytes = preview
        .metadata()
        .map_err(|_| Failure::ProcessorFailed)?
        .len();
    if size_bytes == 0 || size_bytes > MAX_OUTPUT_BYTES {
        return Err(Failure::ProcessorFailed);
    }
    let mut reader = std::io::BufReader::new(preview);
    let kind = imagesize::reader_type(&mut reader).map_err(|_| Failure::ProcessorFailed)?;
    if kind != imagesize::ImageType::Jpeg {
        return Err(Failure::ProcessorFailed);
    }
    let size = kind
        .reader_size(&mut reader)
        .map_err(|_| Failure::ProcessorFailed)?;
    if !(1..=SIDE).contains(&size.width)
        || !(1..=SIDE).contains(&size.height)
        || size.width * size.height > source.width * source.height
    {
        return Err(Failure::ProcessorFailed);
    }
    Ok((size.width as i32, size.height as i32, size_bytes as i64))
}

pub(crate) async fn enqueue(
    transaction: &mut Transaction<'_, Postgres>,
    cms_id: CmsId,
    asset_id: AssetId,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO asset_thumbnails (workspace_id, asset_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(cms_id)
        .bind(asset_id)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn finish_without_preview(
    pool: &PgPool,
    claim: &Claim,
    failure: Option<Failure>,
) -> Result<(), sqlx::Error> {
    let status = match failure {
        Some(failure) if failure.retryable() && claim.attempts < MAX_ATTEMPTS => Status::Pending,
        Some(_) => Status::Failed,
        None => Status::Unsupported,
    };
    let updated = sqlx::query(
        "UPDATE asset_thumbnails
         SET status = $4, failure = $5, claim_id = NULL, lease_until = NULL,
             available_at = now() + interval '15 seconds'
         WHERE (workspace_id, asset_id, claim_id) = ($1, $2, $3) AND status = 'pending'",
    )
    .bind(claim.workspace_id)
    .bind(claim.asset_id)
    .bind(claim.claim_id)
    .bind(status)
    .bind(failure)
    .execute(pool)
    .await?;
    if updated.rows_affected() == 1 && status == Status::Failed {
        tracing::warn!(asset_id = %claim.asset_id, ?failure, "thumbnail generation failed");
    }
    Ok(())
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct Thumbnail {
    asset_id: AssetId,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<Failure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    width: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    height: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size_bytes: Option<i64>,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    href: Option<String>,
}

#[derive(FromRow)]
struct Visible {
    #[sqlx(flatten)]
    thumbnail: Thumbnail,
    storage_location: String,
}

async fn visible(pool: &PgPool, principal: Principal, asset: AssetId) -> Result<Visible, Error> {
    let record: Option<Visible> = sqlx::query_as(
        "SELECT t.asset_id, t.status, t.failure, t.width, t.height, t.size_bytes, a.storage_location
         FROM asset_thumbnails t JOIN assets a ON (a.workspace_id, a.id) = (t.workspace_id, t.asset_id)
         WHERE t.workspace_id = $1 AND t.asset_id = $2 AND a.status = 'ready' AND a.trashed_at IS NULL",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .fetch_optional(pool)
    .await?;
    if let Some(record) = record {
        return Ok(record);
    }
    assets::get(pool, principal, asset).await?;
    Err(Error::Conflict("asset thumbnail is not available"))
}

pub(crate) async fn get(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<Thumbnail, Error> {
    let mut thumbnail = visible(pool, principal, asset).await?.thumbnail;
    if thumbnail.status == Status::Ready {
        thumbnail.href = Some(format!("/v1/assets/{asset}/thumbnail/content"));
    }
    Ok(thumbnail)
}

pub(crate) async fn read(
    pool: &PgPool,
    storage: &Storage,
    principal: Principal,
    asset: AssetId,
) -> Result<Vec<u8>, Error> {
    let record = visible(pool, principal, asset).await?;
    if record.thumbnail.status != Status::Ready {
        return Err(Error::Conflict("asset thumbnail is not ready"));
    }
    read_preview(
        storage,
        &record.storage_location,
        asset,
        record.thumbnail.size_bytes,
    )
    .await
}

pub(crate) async fn read_preview(
    storage: &Storage,
    location: &str,
    asset: AssetId,
    size_bytes: Option<i64>,
) -> Result<Vec<u8>, Error> {
    let size = size_bytes
        .filter(|&size| (1..=MAX_OUTPUT_BYTES as i64).contains(&size))
        .ok_or(Error::StorageInconsistent)? as u64;
    let directory = storage.directory(location)?;
    let file = File::open(Storage::thumbnail_path(directory, asset)).await?;
    let mut data = Vec::with_capacity(size as usize);
    file.take(size + 1).read_to_end(&mut data).await?;
    if data.len() as u64 != size {
        return Err(Error::StorageInconsistent);
    }
    Ok(data)
}
