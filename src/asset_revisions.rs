use crate::{
    assets::{self, Asset, AssetInput, Status},
    credentials::Principal,
    error::Error,
    idempotency::{CreateOutcome, validate_idempotency_key},
    ids::{AssetId, AssetSeriesId, CmsId},
    pagination::{Page, PageQuery, page_limit},
    storage::Storage,
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

pub(crate) async fn lock_series(
    transaction: &mut Transaction<'_, Postgres>,
    workspace: CmsId,
    asset: AssetId,
) -> Result<Option<AssetSeriesId>, sqlx::Error> {
    let id: Option<AssetSeriesId> =
        sqlx::query_scalar("SELECT series_id FROM assets WHERE (workspace_id, id) = ($1, $2)")
            .bind(workspace)
            .bind(asset)
            .fetch_optional(&mut **transaction)
            .await?;
    if let Some(id) = id {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(id.to_string())
            .execute(&mut **transaction)
            .await?;
    }
    Ok(id)
}

pub(crate) async fn create(
    pool: &PgPool,
    storage: &Storage,
    principal: Principal,
    id: AssetId,
    input: AssetInput,
    key: &str,
) -> Result<CreateOutcome<Asset>, Error> {
    principal.require_write()?;
    let key = validate_idempotency_key(Some(key))?;
    let filename = assets::validate_filename(&input.filename)?;
    let mut transaction = pool.begin().await?;
    let series = lock_series(&mut transaction, principal.workspace_id, id)
        .await?
        .ok_or(Error::AssetNotFound)?;
    let source: Asset = sqlx::query_as(
        "SELECT id, item_id, series_id, version, is_current, storage_location, filename,
                size_bytes, uploaded_bytes, status, scan_failure, encode(sha256, 'hex') AS sha256, created_at
         FROM assets WHERE (workspace_id, id) = ($1, $2) AND trashed_at IS NULL",
    ).bind(principal.workspace_id).bind(id).fetch_optional(&mut *transaction).await?.ok_or(Error::AssetNotFound)?;
    let location = storage.select(
        input
            .storage_location
            .as_deref()
            .or(Some(&source.storage_location)),
        input.size_bytes,
    )?;
    let replay: Option<Asset> = sqlx::query_as(
        "SELECT id, item_id, series_id, version, is_current, storage_location, filename,
                size_bytes, uploaded_bytes, status, scan_failure, encode(sha256, 'hex') AS sha256, created_at
         FROM assets WHERE (workspace_id, item_id, creation_key) = ($1, $2, $3) AND trashed_at IS NULL",
    ).bind(principal.workspace_id).bind(source.item_id).bind(key).fetch_optional(&mut *transaction).await?;
    if let Some(existing) = replay {
        if existing.series_id != series
            || existing.version <= source.version
            || existing.filename != filename
            || existing.storage_location != location
            || existing.size_bytes != input.size_bytes
        {
            return Err(Error::Conflict(
                "idempotency key already used for a different file",
            ));
        }
        transaction.commit().await?;
        return Ok(CreateOutcome::Replayed(existing));
    }
    if !source.is_current || source.status != Status::Ready {
        return Err(Error::Conflict("replace the current cleared revision"));
    }
    let allowed: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM assets WHERE (workspace_id, series_id) = ($1, $2)
            AND NOT is_current AND status IN ('uploading', 'quarantined'))",
    )
    .bind(principal.workspace_id)
    .bind(series)
    .fetch_one(&mut *transaction)
    .await?;
    if !allowed {
        return Err(Error::Conflict("a replacement is already in progress"));
    }
    let asset = sqlx::query_as(
        "INSERT INTO assets (workspace_id, id, item_id, series_id, version, is_current, storage_location, filename, size_bytes, creation_key)
         SELECT $1, $2, $3, $4, MAX(version) + 1, false, $5, $6, $7, $8
         FROM assets WHERE (workspace_id, series_id) = ($1, $4)
         ON CONFLICT (workspace_id, item_id, creation_key) DO NOTHING
         RETURNING id, item_id, series_id, version, is_current, storage_location, filename,
                   size_bytes, uploaded_bytes, status, scan_failure, encode(sha256, 'hex') AS sha256, created_at",
    )
    .bind(principal.workspace_id).bind(AssetId::generate()).bind(source.item_id).bind(series)
    .bind(location).bind(filename).bind(input.size_bytes).bind(key).fetch_optional(&mut *transaction).await?
    .ok_or(Error::Conflict("idempotency key already used for a different file"))?;
    transaction.commit().await?;
    Ok(CreateOutcome::Created(asset))
}

pub(crate) async fn list(
    pool: &PgPool,
    principal: Principal,
    id: AssetId,
    page: PageQuery<AssetId>,
) -> Result<Page<Asset, AssetId>, Error> {
    let limit = page_limit(page.limit)?;
    let source = assets::get(pool, principal, id).await?;
    let rows = sqlx::query_as(
        "SELECT id, item_id, series_id, version, is_current, storage_location, filename,
                size_bytes, uploaded_bytes, status, scan_failure, encode(sha256, 'hex') AS sha256, created_at
         FROM assets WHERE (workspace_id, series_id) = ($1, $2)
           AND trashed_at IS NULL AND id < $3 ORDER BY id DESC LIMIT $4",
    ).bind(principal.workspace_id).bind(source.series_id).bind(page.cursor.unwrap_or(Uuid::max().into()))
        .bind(i64::from(limit) + 1).fetch_all(pool).await?;
    Ok(Page::from_rows(rows, limit, |asset: &Asset| asset.id))
}

pub(crate) async fn promote(
    transaction: &mut Transaction<'_, Postgres>,
    workspace: CmsId,
    id: AssetId,
) -> Result<(), sqlx::Error> {
    let old: Option<AssetId> = sqlx::query_scalar(
        "UPDATE assets old SET is_current = false FROM assets next
         WHERE (next.workspace_id, next.id) = ($1, $2) AND next.trashed_at IS NULL
           AND old.workspace_id = next.workspace_id AND old.series_id = next.series_id
           AND old.is_current AND old.trashed_at IS NULL AND old.version < next.version
           AND NOT EXISTS (SELECT 1 FROM assets newer
             WHERE (newer.workspace_id, newer.series_id) = (next.workspace_id, next.series_id) AND newer.version > next.version)
         RETURNING old.id",
    ).bind(workspace).bind(id).fetch_optional(&mut **transaction).await?;
    if let Some(old) = old {
        sqlx::query("UPDATE assets SET is_current = true WHERE (workspace_id, id) = ($1, $2)")
            .bind(workspace)
            .bind(id)
            .execute(&mut **transaction)
            .await?;
        sqlx::query("UPDATE media_grants SET revoked_at = now() WHERE (workspace_id, asset_id) = ($1, $2) AND revoked_at IS NULL")
            .bind(workspace).bind(old).execute(&mut **transaction).await?;
    }
    Ok(())
}
