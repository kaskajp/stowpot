use crate::{
    credentials::Principal,
    error::Error,
    idempotency::validate_idempotency_key,
    ids::{AssetId, ItemId},
    pagination::{Page, PageQuery, page_limit},
    storage::{MAX_CHUNK_BYTES, Storage},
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
enum Status {
    Uploading,
    Quarantined,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssetInput {
    filename: String,
    size_bytes: i64,
    storage_location: Option<String>,
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct Asset {
    pub(crate) id: AssetId,
    item_id: ItemId,
    storage_location: String,
    filename: String,
    size_bytes: i64,
    pub(crate) uploaded_bytes: i64,
    status: Status,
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
    let filename = input.filename.trim();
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
    let location = storage.select(input.storage_location.as_deref(), input.size_bytes)?;
    let key = validate_idempotency_key(key)?;
    let asset: Option<Asset> = sqlx::query_as(
        "INSERT INTO assets (workspace_id, id, item_id, storage_location, filename, size_bytes, creation_key)
         SELECT workspace_id, $3, id, $4, $5, $6, $7
         FROM items WHERE workspace_id = $1 AND id = $2
         ON CONFLICT (workspace_id, item_id, creation_key) DO NOTHING
         RETURNING id, item_id, storage_location, filename, size_bytes, uploaded_bytes, status, created_at",
    )
    .bind(principal.workspace_id)
    .bind(item_id)
    .bind(AssetId::generate())
    .bind(location)
    .bind(filename)
    .bind(input.size_bytes)
    .bind(key)
    .fetch_optional(pool)
    .await?;
    if let Some(asset) = asset {
        return Ok(CreateOutcome::Created(asset));
    }
    let Some(key) = key else {
        return Err(Error::NotFound);
    };
    let asset: Asset = sqlx::query_as(
        "SELECT id, item_id, storage_location, filename, size_bytes, uploaded_bytes, status, created_at
         FROM assets WHERE workspace_id = $1 AND item_id = $2 AND creation_key = $3",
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
        "SELECT id, item_id, storage_location, filename, size_bytes, uploaded_bytes, status, created_at
         FROM assets WHERE workspace_id = $1 AND id = $2",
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
        "SELECT id, item_id, storage_location, filename, size_bytes, uploaded_bytes, status, created_at
         FROM assets WHERE workspace_id = $1 AND item_id = $2 AND id < $3 ORDER BY id DESC LIMIT $4",
    )
    .bind(principal.workspace_id)
    .bind(item_id)
    .bind(page.cursor.unwrap_or(Uuid::max().into()))
    .bind(i64::from(limit) + 1)
    .fetch_all(pool)
    .await?;
    Ok(Page::from_rows(assets, limit, |asset: &Asset| asset.id))
}

pub(crate) struct UploadChunk {
    pub(crate) offset: i64,
    pub(crate) sha256: Option<[u8; 32]>,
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
    let slot = storage.permit()?;
    let max = MAX_CHUNK_BYTES.min((initial.size_bytes - initial.uploaded_bytes) as u64);
    let (spool, length) = tokio::time::timeout(
        CHUNK_TIMEOUT,
        spool_chunk(&directory, chunk.body, max, chunk.sha256),
    )
    .await
    .map_err(|_| Error::UploadTimeout)??;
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
        "SELECT id, item_id, storage_location, filename, size_bytes, uploaded_bytes, status, created_at
         FROM assets WHERE workspace_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Error::AssetNotFound)?;
    asset.check_offset(offset)?;
    append_chunk(directory, &asset, &mut spool, length).await?;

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
        if self.status == Status::Quarantined {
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
        .map_err(|_| Error::StorageUnavailable)?
        .map_err(|error| {
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::NotADirectory
                    | std::io::ErrorKind::PermissionDenied
            ) {
                return Error::StorageUnavailable;
            }
            error.into()
        })?;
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
    #[cfg(unix)]
    if offset == 0 {
        File::open(directory).await?.sync_all().await?;
    }
    Ok(())
}
