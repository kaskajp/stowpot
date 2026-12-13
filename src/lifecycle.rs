use crate::{
    asset_revisions, assets,
    credentials::Principal,
    error::Error,
    ids::{
        AssetId, AudioRenditionId, AuditEventId, CmsId, ItemId, PurgeClaimId, UserId,
        VideoVariantId,
    },
    items::{self, Item},
    pagination::{Page, PageQuery, page_limit},
    storage::Storage,
    video,
};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::{io::ErrorKind, path::Path, time::Duration};
use uuid::Uuid;

pub(crate) async fn audit(
    transaction: &mut Transaction<'_, Postgres>,
    workspace: CmsId,
    actor: Option<UserId>,
    action: &'static str,
    target: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO audit_events (workspace_id, id, actor_id, action, target_id) VALUES ($1, $2, $3, $4, $5)")
        .bind(workspace).bind(AuditEventId::generate()).bind(actor).bind(action).bind(target)
        .execute(&mut **transaction).await?;
    Ok(())
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct AuditEvent {
    id: AuditEventId,
    actor_id: Option<UserId>,
    action: String,
    target_id: Uuid,
    created_at: DateTime<Utc>,
}

pub(crate) async fn list_audit(
    pool: &PgPool,
    principal: Principal,
    page: PageQuery<AuditEventId>,
) -> Result<Page<AuditEvent, AuditEventId>, Error> {
    principal.require_admin()?;
    let limit = page_limit(page.limit)?;
    let events = sqlx::query_as(
        "SELECT id, actor_id, action, target_id, created_at FROM audit_events
         WHERE workspace_id = $1 AND id < $2 ORDER BY id DESC LIMIT $3",
    )
    .bind(principal.workspace_id)
    .bind(page.cursor.unwrap_or(Uuid::max().into()))
    .bind(i64::from(limit) + 1)
    .fetch_all(pool)
    .await?;
    Ok(Page::from_rows(events, limit, |event: &AuditEvent| {
        event.id
    }))
}

pub(crate) enum Archive {
    Archive,
    Restore,
}

pub(crate) async fn set_archive(
    pool: &PgPool,
    principal: Principal,
    item: ItemId,
    action: Archive,
) -> Result<Item, Error> {
    principal.require_write()?;
    let (archived, event) = match action {
        Archive::Archive => (true, "item_archived"),
        Archive::Restore => (false, "item_restored"),
    };
    let mut transaction = pool.begin().await?;
    let changed = sqlx::query(
        "UPDATE items SET archived_at = CASE WHEN $3 THEN now() END
         WHERE (workspace_id, id) = ($1, $2) AND (archived_at IS NOT NULL) <> $3",
    )
    .bind(principal.workspace_id)
    .bind(item)
    .bind(archived)
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() != 0 {
        audit(
            &mut transaction,
            principal.workspace_id,
            Some(principal.user_id),
            event,
            item.into(),
        )
        .await?;
    }
    transaction.commit().await?;
    items::get(pool, principal, item, None).await
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct TrashedAsset {
    id: AssetId,
    item_id: ItemId,
    filename: String,
    trashed_at: DateTime<Utc>,
    purge_at: DateTime<Utc>,
}

#[derive(Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retention {
    pub(crate) days: i32,
}

pub(crate) async fn retention(pool: &PgPool, principal: Principal) -> Result<Retention, Error> {
    principal.require_admin()?;
    let days = sqlx::query_scalar("SELECT trash_retention_days FROM workspaces WHERE id = $1")
        .bind(principal.workspace_id)
        .fetch_one(pool)
        .await?;
    Ok(Retention { days })
}

pub(crate) async fn set_retention(
    pool: &PgPool,
    principal: Principal,
    retention: Retention,
) -> Result<Retention, Error> {
    principal.require_admin()?;
    if !(0..=90_000_000).contains(&retention.days) {
        return Err(Error::Invalid(
            "retention days must be between 0 and 90000000",
        ));
    }
    let mut transaction = pool.begin().await?;
    let changed = sqlx::query(
        "UPDATE workspaces SET trash_retention_days = $2 WHERE id = $1 AND trash_retention_days <> $2",
    )
    .bind(principal.workspace_id).bind(retention.days).execute(&mut *transaction).await?;
    if changed.rows_affected() != 0 {
        audit(
            &mut transaction,
            principal.workspace_id,
            Some(principal.user_id),
            "retention_changed",
            principal.workspace_id.into(),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(retention)
}

pub(crate) async fn trash(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<TrashedAsset, Error> {
    principal.require_write()?;
    let mut transaction = pool.begin().await?;
    let series = asset_revisions::lock_series(&mut transaction, principal.workspace_id, asset)
        .await?
        .ok_or(Error::AssetNotFound)?;
    let trashed: Option<TrashedAsset> = sqlx::query_as(
        "WITH changed AS (
           UPDATE assets a SET trashed_at = now(), purge_at = now() + make_interval(days => w.trash_retention_days)
           FROM workspaces w WHERE (a.workspace_id, a.series_id) = ($1, $3) AND w.id = a.workspace_id
             AND a.trashed_at IS NULL RETURNING a.id, a.item_id, a.filename, a.trashed_at, a.purge_at
         ) SELECT * FROM changed WHERE id = $2",
    )
    .bind(principal.workspace_id).bind(asset).bind(series).fetch_optional(&mut *transaction).await?;
    let file = if let Some(trashed) = trashed {
        sqlx::query("UPDATE media_grants g SET revoked_at = now() FROM assets a WHERE (a.workspace_id, a.series_id) = ($1, $2) AND (g.workspace_id,g.asset_id) = (a.workspace_id,a.id) AND g.revoked_at IS NULL")
            .bind(principal.workspace_id).bind(series).execute(&mut *transaction).await?;
        audit(
            &mut transaction,
            principal.workspace_id,
            Some(principal.user_id),
            "asset_trashed",
            asset.into(),
        )
        .await?;
        trashed
    } else {
        sqlx::query_as("SELECT id, item_id, filename, trashed_at, purge_at FROM assets WHERE (workspace_id, id) = ($1, $2) AND trashed_at IS NOT NULL")
            .bind(principal.workspace_id).bind(asset).fetch_optional(&mut *transaction).await?.ok_or(Error::AssetNotFound)?
    };
    transaction.commit().await?;
    Ok(file)
}

pub(crate) async fn list_trash(
    pool: &PgPool,
    principal: Principal,
    page: PageQuery<AssetId>,
) -> Result<Page<TrashedAsset, AssetId>, Error> {
    principal.require_write()?;
    let limit = page_limit(page.limit)?;
    let items = sqlx::query_as(
        "SELECT id, item_id, filename, trashed_at, purge_at FROM assets
         WHERE workspace_id = $1 AND trashed_at IS NOT NULL AND is_current AND id < $2 ORDER BY id DESC LIMIT $3",
    )
    .bind(principal.workspace_id)
    .bind(page.cursor.unwrap_or(Uuid::max().into()))
    .bind(i64::from(limit) + 1)
    .fetch_all(pool)
    .await?;
    Ok(Page::from_rows(items, limit, |asset: &TrashedAsset| {
        asset.id
    }))
}

pub(crate) async fn restore(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<assets::Asset, Error> {
    principal.require_write()?;
    let mut transaction = pool.begin().await?;
    let series = asset_revisions::lock_series(&mut transaction, principal.workspace_id, asset)
        .await?
        .ok_or(Error::AssetNotFound)?;
    let changed = sqlx::query(
        "UPDATE assets SET trashed_at = NULL, purge_at = NULL
         WHERE (workspace_id, series_id) = ($1, $2) AND purge_at > now() AND purge_started_at IS NULL",
    )
    .bind(principal.workspace_id)
    .bind(series)
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() != 0 {
        audit(
            &mut transaction,
            principal.workspace_id,
            Some(principal.user_id),
            "asset_restored",
            asset.into(),
        )
        .await?;
    } else {
        let expired = sqlx::query_scalar::<_, bool>(
            "SELECT trashed_at IS NOT NULL FROM assets WHERE (workspace_id, id) = ($1, $2)",
        )
        .bind(principal.workspace_id)
        .bind(asset)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(Error::AssetNotFound)?;
        if expired {
            return Err(Error::Conflict("the file's retention period has ended"));
        }
    }
    transaction.commit().await?;
    assets::get(pool, principal, asset).await
}

pub(crate) async fn request_purge(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<(), Error> {
    principal.require_admin()?;
    let mut transaction = pool.begin().await?;
    let series = asset_revisions::lock_series(&mut transaction, principal.workspace_id, asset)
        .await?
        .ok_or(Error::AssetNotFound)?;
    let changed = sqlx::query(
        "UPDATE assets SET purge_at = LEAST(now(), purge_at)
         WHERE (workspace_id, series_id) = ($1, $2) AND trashed_at IS NOT NULL AND purge_at > now()",
    )
    .bind(principal.workspace_id)
    .bind(series)
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() != 0 {
        audit(
            &mut transaction,
            principal.workspace_id,
            Some(principal.user_id),
            "asset_purge_requested",
            asset.into(),
        )
        .await?;
    } else {
        let trashed = sqlx::query_scalar::<_, bool>(
            "SELECT trashed_at IS NOT NULL FROM assets WHERE (workspace_id, id) = ($1, $2)",
        )
        .bind(principal.workspace_id)
        .bind(asset)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(Error::AssetNotFound)?;
        if !trashed {
            return Err(Error::Conflict(
                "move the file to trash before requesting permanent deletion",
            ));
        }
    }
    transaction.commit().await?;
    Ok(())
}

#[derive(FromRow)]
struct PurgeClaim {
    workspace_id: CmsId,
    id: AssetId,
    storage_location: String,
    purge_claim_id: PurgeClaimId,
}

pub async fn purge_one(pool: &PgPool, storage: &Storage) -> anyhow::Result<bool> {
    if sqlx::query_scalar("SELECT purge_personal_account()")
        .fetch_one(pool)
        .await?
    {
        return Ok(true);
    }
    let claim: Option<PurgeClaim> = sqlx::query_as(
        "WITH next AS (
             SELECT a.workspace_id, a.id FROM assets a
             WHERE a.purge_at <= now() AND (a.purge_retry_at IS NULL OR a.purge_retry_at <= now())
               AND (NOT a.is_current OR NOT EXISTS (SELECT 1 FROM assets older
                 WHERE (older.workspace_id, older.series_id) = (a.workspace_id, a.series_id) AND NOT older.is_current))
               AND (a.purge_lease_until IS NULL OR a.purge_lease_until <= now())
               AND (a.scan_lease_until IS NULL OR a.scan_lease_until <= now())
               AND NOT EXISTS (
                   SELECT 1 FROM asset_thumbnails t WHERE (t.workspace_id, t.asset_id) = (a.workspace_id, a.id) AND t.lease_until > now()
                   UNION ALL
                   SELECT 1 FROM asset_extractions e WHERE (e.workspace_id, e.asset_id) = (a.workspace_id, a.id) AND e.lease_until > now()
                   UNION ALL
                   SELECT 1 FROM asset_ocr o WHERE (o.workspace_id, o.asset_id) = (a.workspace_id, a.id) AND o.lease_until > now()
                   UNION ALL
                   SELECT 1 FROM asset_image_enrichment e WHERE (e.workspace_id, e.asset_id) = (a.workspace_id, a.id) AND e.lease_until > now()
                   UNION ALL
                   SELECT 1 FROM asset_audio s WHERE (s.workspace_id, s.asset_id) = (a.workspace_id, a.id) AND s.lease_until > now()
                   UNION ALL
                   SELECT 1 FROM asset_video v WHERE (v.workspace_id, v.asset_id) = (a.workspace_id, a.id) AND v.lease_until > now()
               )
             ORDER BY a.purge_at, a.id LIMIT 1 FOR UPDATE OF a SKIP LOCKED
         )
         UPDATE assets a SET purge_started_at = COALESCE(a.purge_started_at, now()),
            purge_claim_id = $1, purge_lease_until = now() + interval '2 minutes'
         FROM next WHERE (a.workspace_id, a.id) = (next.workspace_id, next.id)
         RETURNING a.workspace_id, a.id, a.storage_location, a.purge_claim_id",
    )
    .bind(PurgeClaimId::generate()).fetch_optional(pool).await?;
    let Some(claim) = claim else {
        return Ok(false);
    };
    let result =
        tokio::time::timeout(Duration::from_secs(60), remove_bytes(pool, storage, &claim)).await;
    if !matches!(result, Ok(Ok(()))) {
        sqlx::query(
            "UPDATE assets SET purge_claim_id = NULL, purge_lease_until = NULL,
                purge_retry_at = now() + interval '1 minute'
             WHERE (workspace_id, id, purge_claim_id) = ($1, $2, $3)",
        )
        .bind(claim.workspace_id)
        .bind(claim.id)
        .bind(claim.purge_claim_id)
        .execute(pool)
        .await?;
        tracing::warn!(asset_id = %claim.id, timed_out = result.is_err(), "file purge will retry");
        return Ok(true);
    }
    let mut transaction = pool.begin().await?;
    let deleted =
        sqlx::query("DELETE FROM assets WHERE (workspace_id, id, purge_claim_id) = ($1, $2, $3)")
            .bind(claim.workspace_id)
            .bind(claim.id)
            .bind(claim.purge_claim_id)
            .execute(&mut *transaction)
            .await?;
    if deleted.rows_affected() != 0 {
        audit(
            &mut transaction,
            claim.workspace_id,
            None,
            "asset_purged",
            claim.id.into(),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(true)
}

pub async fn run_purge(pool: &PgPool, storage: &Storage) -> anyhow::Result<()> {
    loop {
        if !purge_one(pool, storage).await? {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}

async fn remove_bytes(pool: &PgPool, storage: &Storage, claim: &PurgeClaim) -> anyhow::Result<()> {
    let directory = storage.directory(&claim.storage_location)?;
    // Verify the storage location before treating individual missing files as already removed.
    anyhow::ensure!(
        tokio::fs::metadata(directory).await?.is_dir(),
        "storage location is unavailable"
    );
    let audio: Option<AudioRenditionId> = sqlx::query_scalar(
        "SELECT rendition_id FROM asset_audio WHERE (workspace_id, asset_id) = ($1, $2) AND rendition_id IS NOT NULL",
    ).bind(claim.workspace_id).bind(claim.id).fetch_optional(pool).await?;
    let video: Vec<VideoVariantId> = sqlx::query_scalar(
        "SELECT id FROM asset_video_variants WHERE (workspace_id, asset_id) = ($1, $2)",
    )
    .bind(claim.workspace_id)
    .bind(claim.id)
    .fetch_all(pool)
    .await?;
    video::remove_asset_scratch(directory, claim.id).await?;
    remove_file(&Storage::file_path(directory, claim.id)).await?;
    remove_file(&Storage::thumbnail_path(directory, claim.id)).await?;
    if let Some(audio) = audio {
        remove_file(&Storage::audio_path(directory, audio)).await?;
    }
    for variant in video {
        let result = tokio::fs::remove_dir_all(Storage::video_path(directory, variant)).await;
        if let Err(error) = result
            && error.kind() != ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    Storage::sync_directory(directory).await?;
    Ok(())
}

async fn remove_file(path: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        outcome => outcome,
    }
}
