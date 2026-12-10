use crate::{
    credentials::Principal,
    error::Error,
    idempotency::validate_idempotency_key,
    ids::{AssetId, AssetSeriesId, ItemId},
    pagination::{Page, PageQuery, page_limit},
    scan::ScanFailure,
    storage::{MAX_CHUNK_BYTES, Storage, UploadClass},
};
use axum::body::Body;
use chrono::{DateTime, Utc};
use futures_util::TryStreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use std::{io::SeekFrom, path::Path, time::Duration};
use tokio::{
    fs::{File, OpenOptions},
    io::{AsyncSeekExt, AsyncWriteExt},
};
use tracing::Instrument;
use uuid::Uuid;

const CHUNK_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Eq, JsonSchema, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_asset_status", rename_all = "snake_case")]
pub(crate) enum Status {
    Uploading,
    Quarantined,
    Ready,
    Rejected,
    ScanFailed,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssetInput {
    pub(crate) filename: String,
    pub(crate) size_bytes: i64,
    pub(crate) storage_location: Option<String>,
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct Asset {
    pub(crate) id: AssetId,
    pub(crate) item_id: ItemId,
    pub(crate) series_id: AssetSeriesId,
    pub(crate) version: i32,
    pub(crate) is_current: bool,
    pub(crate) storage_location: String,
    pub(crate) filename: String,
    pub(crate) size_bytes: i64,
    pub(crate) uploaded_bytes: i64,
    pub(crate) status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    scan_failure: Option<ScanFailure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    created_at: DateTime<Utc>,
}

pub(crate) enum CreateOutcome {
    Created(Asset),
    Replayed(Asset),
}

impl CreateOutcome {
    pub(crate) fn into_asset(self) -> Asset {
        match self {
            Self::Created(asset) | Self::Replayed(asset) => asset,
        }
    }
}

pub(crate) async fn create(
    pool: &PgPool,
    storage: &Storage,
    principal: Principal,
    item_id: ItemId,
    input: AssetInput,
    key: Option<&str>,
) -> Result<CreateOutcome, Error> {
    principal.require_write()?;
    let filename = validate_filename(&input.filename)?;
    let location = storage.select(input.storage_location.as_deref(), input.size_bytes)?;
    let key = validate_idempotency_key(key)?;
    let asset: Option<Asset> = sqlx::query_as(
        "INSERT INTO assets (workspace_id, id, item_id, storage_location, filename, size_bytes, creation_key, series_id)
         SELECT workspace_id, $3, id, $4, $5, $6, $7, $8
         FROM items WHERE workspace_id = $1 AND id = $2
         ON CONFLICT (workspace_id, item_id, creation_key) DO NOTHING
         RETURNING id, item_id, series_id, version, is_current, storage_location, filename, size_bytes, uploaded_bytes, status, scan_failure, encode(sha256, 'hex') AS sha256, created_at",
    )
    .bind(principal.workspace_id)
    .bind(item_id)
    .bind(AssetId::generate())
    .bind(location)
    .bind(filename)
    .bind(input.size_bytes)
    .bind(key)
    .bind(AssetSeriesId::generate())
    .fetch_optional(pool)
    .await?;
    if let Some(asset) = asset {
        return Ok(CreateOutcome::Created(asset));
    }
    let Some(key) = key else {
        return Err(Error::NotFound);
    };
    let asset: Asset = sqlx::query_as(
        "SELECT id, item_id, series_id, version, is_current, storage_location, filename, size_bytes, uploaded_bytes, status, scan_failure, encode(sha256, 'hex') AS sha256, created_at
         FROM assets WHERE workspace_id = $1 AND item_id = $2 AND creation_key = $3 AND trashed_at IS NULL",
    )
    .bind(principal.workspace_id)
    .bind(item_id)
    .bind(key)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)?;
    if asset.filename != filename
        || asset.storage_location != location
        || asset.size_bytes != input.size_bytes
    {
        return Err(Error::Conflict(
            "idempotency key already used for a different file",
        ));
    }
    Ok(CreateOutcome::Replayed(asset))
}

pub(crate) async fn get(pool: &PgPool, principal: Principal, id: AssetId) -> Result<Asset, Error> {
    sqlx::query_as(
        "SELECT id, item_id, series_id, version, is_current, storage_location, filename, size_bytes, uploaded_bytes, status, scan_failure, encode(sha256, 'hex') AS sha256, created_at
         FROM assets WHERE workspace_id = $1 AND id = $2 AND trashed_at IS NULL",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::AssetNotFound)
}

pub(crate) async fn list(
    pool: &PgPool,
    principal: Principal,
    item_id: ItemId,
    page: PageQuery<AssetId>,
) -> Result<Page<Asset, AssetId>, Error> {
    let limit = page_limit(page.limit)?;
    let assets = sqlx::query_as(
        "SELECT id, item_id, series_id, version, is_current, storage_location, filename, size_bytes, uploaded_bytes, status, scan_failure, encode(sha256, 'hex') AS sha256, created_at
         FROM assets WHERE workspace_id = $1 AND item_id = $2 AND trashed_at IS NULL AND is_current AND id < $3 ORDER BY id DESC LIMIT $4",
    )
    .bind(principal.workspace_id)
    .bind(item_id)
    .bind(page.cursor.unwrap_or(Uuid::max().into()))
    .bind(i64::from(limit) + 1)
    .fetch_all(pool)
    .await?;
    Ok(Page::from_rows(assets, limit, |asset: &Asset| asset.id))
}

pub(crate) async fn retry_scan(
    pool: &PgPool,
    principal: Principal,
    id: AssetId,
) -> Result<Asset, Error> {
    principal.require_admin()?;
    let asset = sqlx::query_as(
        "UPDATE assets SET status = 'quarantined', scan_attempts = 0, scan_after = now(),
                           scan_failure = NULL
         WHERE workspace_id = $1 AND id = $2 AND status = 'scan_failed' AND trashed_at IS NULL
         RETURNING id, item_id, series_id, version, is_current, storage_location, filename, size_bytes, uploaded_bytes,
                   status, scan_failure, encode(sha256, 'hex') AS sha256, created_at",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .fetch_optional(pool)
    .await?;
    if let Some(asset) = asset {
        tracing::info!(actor_id = %principal.user_id, asset_id = %id, "asset scan requeued");
        return Ok(asset);
    }
    get(pool, principal, id).await?;
    Err(Error::Conflict("only a failed scan can be retried"))
}

pub(crate) struct UploadChunk {
    pub(crate) offset: i64,
    pub(crate) sha256: Option<[u8; 32]>,
    pub(crate) class: UploadClass,
    pub(crate) body: Body,
}

pub(crate) async fn upload(
    pool: &PgPool,
    storage: &Storage,
    principal: Principal,
    id: AssetId,
    chunk: UploadChunk,
) -> Result<Asset, Error> {
    principal.require_write()?;
    let initial = get(pool, principal, id).await?;
    let offset = chunk.offset;
    initial.check_offset(offset)?;
    let directory = storage.directory(&initial.storage_location)?.to_owned();
    let slot = storage.permit(chunk.class)?;
    let max = MAX_CHUNK_BYTES.min((initial.size_bytes - initial.uploaded_bytes) as u64);
    let (spool, length) = tokio::time::timeout(
        CHUNK_TIMEOUT,
        spool_chunk(&directory, chunk.body, max, chunk.sha256),
    )
    .await
    .map_err(|_| Error::UploadTimeout)?
    .map_err(upload_storage_error)?;
    if length == 0 && initial.size_bytes != 0 {
        return Err(Error::Invalid("upload chunk must contain bytes"));
    }

    let pool = pool.clone();
    // Keep the row lock until disk writes finish, even if the HTTP request is cancelled.
    tokio::spawn(
        async move {
            let _slot = slot;
            commit_chunk(&pool, principal, id, &directory, offset, spool, length).await
        }
        .in_current_span(),
    )
    .await
    .map_err(|_| Error::StorageUnavailable)?
}

async fn commit_chunk(
    pool: &PgPool,
    principal: Principal,
    id: AssetId,
    directory: &Path,
    offset: i64,
    mut spool: File,
    length: u64,
) -> Result<Asset, Error> {
    let mut transaction = pool.begin().await?;
    let asset: Asset = sqlx::query_as(
        "SELECT id, item_id, series_id, version, is_current, storage_location, filename, size_bytes, uploaded_bytes, status, scan_failure, encode(sha256, 'hex') AS sha256, created_at
         FROM assets WHERE workspace_id = $1 AND id = $2 AND trashed_at IS NULL FOR UPDATE",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Error::AssetNotFound)?;
    asset.check_offset(offset)?;
    append_chunk(directory, &asset, &mut spool, length)
        .await
        .map_err(upload_storage_error)?;

    let uploaded_bytes = offset + length as i64;
    let status = if uploaded_bytes == asset.size_bytes {
        Status::Quarantined
    } else {
        Status::Uploading
    };
    sqlx::query(
        "UPDATE assets SET uploaded_bytes = $3, status = $4 WHERE workspace_id = $1 AND id = $2",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .bind(uploaded_bytes)
    .bind(status)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    if status == Status::Quarantined {
        tracing::info!(asset_id = %id, item_id = %asset.item_id, storage_location = %asset.storage_location, "asset uploaded and quarantined");
    }
    Ok(Asset {
        uploaded_bytes,
        status,
        ..asset
    })
}

impl Asset {
    fn check_offset(&self, offset: i64) -> Result<(), Error> {
        if self.uploaded_bytes != offset {
            return Err(Error::UploadOffset(self.uploaded_bytes));
        }
        if self.status != Status::Uploading {
            return Err(Error::Conflict("upload is already complete"));
        }
        Ok(())
    }
}

async fn spool_chunk(
    directory: &Path,
    body: Body,
    max: u64,
    sha256: Option<[u8; 32]>,
) -> Result<(File, u64), Error> {
    let directory = directory.to_owned();
    let spool = tokio::task::spawn_blocking(move || tempfile::tempfile_in(directory))
        .await
        .map_err(|_| Error::StorageUnavailable)??;
    let mut spool = File::from_std(spool);
    let mut stream = body.into_data_stream();
    let mut length = 0;
    let mut digest = sha256.map(|_| Sha256::new());
    while let Some(bytes) = stream.try_next().await.map_err(|_| Error::UploadBody)? {
        length += bytes.len() as u64;
        if length > max {
            return Err(Error::TooLarge);
        }
        if let Some(digest) = &mut digest {
            digest.update(&bytes);
        }
        spool.write_all(&bytes).await?;
    }
    if let Some((expected, digest)) = sha256.zip(digest)
        && expected != <[u8; 32]>::from(digest.finalize())
    {
        return Err(Error::Invalid("upload chunk SHA-256 does not match"));
    }
    spool.flush().await?;
    spool.seek(SeekFrom::Start(0)).await?;
    Ok((spool, length))
}

fn upload_storage_error(error: Error) -> Error {
    let Error::Storage(error) = error else {
        return error;
    };
    match error.kind() {
        std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => Error::StorageFull,
        std::io::ErrorKind::NotFound
        | std::io::ErrorKind::NotADirectory
        | std::io::ErrorKind::PermissionDenied
        | std::io::ErrorKind::ReadOnlyFilesystem => Error::StorageUnavailable,
        _ => Error::Storage(error),
    }
}

async fn append_chunk(
    directory: &Path,
    asset: &Asset,
    spool: &mut File,
    length: u64,
) -> Result<(), Error> {
    let offset = asset.uploaded_bytes as u64;
    let mut options = OpenOptions::new();
    options.write(true).create(offset == 0).truncate(false);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(Storage::file_path(directory, asset.id))
        .await
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound && offset != 0 {
                return Error::StorageInconsistent;
            }
            error.into()
        })?;
    let actual = file.metadata().await?.len();
    if actual < offset {
        return Err(Error::StorageInconsistent);
    }
    if actual > offset {
        // A crash before the offset committed can leave extra bytes on disk.
        file.set_len(offset).await?;
    }
    file.seek(SeekFrom::Start(offset)).await?;
    if tokio::io::copy(spool, &mut file).await? != length {
        return Err(Error::StorageInconsistent);
    }
    file.sync_all().await?;
    if offset == 0 {
        Storage::sync_directory(directory).await?;
    }
    Ok(())
}

pub(crate) fn validate_filename(value: &str) -> Result<&str, Error> {
    let filename = value.trim();
    if filename.is_empty()
        || matches!(filename, "." | "..")
        || filename.chars().count() > 255
        || filename
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\'))
    {
        return Err(Error::Invalid(
            "filename must be a single name of 1 to 255 characters",
        ));
    }
    Ok(filename)
}
