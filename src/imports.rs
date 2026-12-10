use crate::{
    assets::Status,
    credentials::Principal,
    error::Error,
    ids::{AssetId, ItemId},
    pagination::{Page, PageQuery, page_limit},
    scan::ScanFailure,
};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

const MAX_RELATIVE_PATH_BYTES: usize = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImportFileInput {
    relative_path: String,
    asset_id: AssetId,
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct ImportSummary {
    id: Uuid,
    created_at: DateTime<Utc>,
    total_files: i64,
    uploading_files: i64,
    processing_files: i64,
    ready_files: i64,
    failed_files: i64,
    total_bytes: i64,
    uploaded_bytes: i64,
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct ImportFile {
    relative_path: String,
    asset_id: AssetId,
    item_id: ItemId,
    size_bytes: i64,
    uploaded_bytes: i64,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    scan_failure: Option<ScanFailure>,
}

pub(crate) async fn open(pool: &PgPool, principal: Principal, id: Uuid) -> Result<(), Error> {
    principal.require_write()?;
    sqlx::query(
        "INSERT INTO import_sessions (workspace_id, id) VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) async fn register_file(
    pool: &PgPool,
    principal: Principal,
    id: Uuid,
    input: ImportFileInput,
) -> Result<(), Error> {
    principal.require_write()?;
    let path = input.relative_path;
    validate_relative_path(&path)?;
    let path_hash: [u8; 32] = Sha256::digest(path.as_bytes()).into();
    let inserted = sqlx::query(
        "INSERT INTO import_files (workspace_id, import_id, path_hash, relative_path, asset_id)
         SELECT s.workspace_id, s.id, $3, $4, a.id
         FROM import_sessions s JOIN assets a ON a.workspace_id = s.workspace_id
         WHERE (s.workspace_id, s.id) = ($1, $2) AND a.id = $5 AND a.trashed_at IS NULL
         ON CONFLICT DO NOTHING",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .bind(path_hash.as_slice())
    .bind(&path)
    .bind(input.asset_id)
    .execute(pool)
    .await?;
    if inserted.rows_affected() != 0 {
        return Ok(());
    }

    let replay: Option<(bool, bool)> = sqlx::query_as(
        "SELECT a.id IS NOT NULL,
                EXISTS (SELECT 1 FROM import_files f
                        WHERE (f.workspace_id, f.import_id, f.path_hash, f.asset_id)
                              = (s.workspace_id, s.id, $3, a.id) AND f.relative_path = $4)
         FROM import_sessions s LEFT JOIN assets a
              ON (a.workspace_id, a.id) = (s.workspace_id, $5) AND a.trashed_at IS NULL
         WHERE (s.workspace_id, s.id) = ($1, $2)",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .bind(path_hash.as_slice())
    .bind(&path)
    .bind(input.asset_id)
    .fetch_optional(pool)
    .await?;
    match replay {
        Some((true, true)) => Ok(()),
        Some((true, false)) => Err(Error::Conflict(
            "import path or asset is already registered",
        )),
        Some((false, _)) => Err(Error::AssetNotFound),
        None => Err(Error::ImportNotFound),
    }
}

pub(crate) async fn get(
    pool: &PgPool,
    principal: Principal,
    id: Uuid,
) -> Result<ImportSummary, Error> {
    sqlx::query_as(
        "SELECT s.id, s.created_at,
                count(a.id) AS total_files,
                count(*) FILTER (WHERE a.status = 'uploading') AS uploading_files,
                count(*) FILTER (WHERE a.status = 'quarantined') AS processing_files,
                count(*) FILTER (WHERE a.status = 'ready') AS ready_files,
                count(*) FILTER (WHERE a.status IN ('rejected', 'scan_failed')) AS failed_files,
                coalesce(sum(a.size_bytes), 0)::bigint AS total_bytes,
                coalesce(sum(a.uploaded_bytes), 0)::bigint AS uploaded_bytes
         FROM import_sessions s
         LEFT JOIN import_files f ON (f.workspace_id, f.import_id) = (s.workspace_id, s.id)
         LEFT JOIN assets a ON (a.workspace_id, a.id) = (f.workspace_id, f.asset_id)
                               AND a.trashed_at IS NULL
         WHERE (s.workspace_id, s.id) = ($1, $2)
         GROUP BY s.workspace_id, s.id",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::ImportNotFound)
}

pub(crate) async fn list_files(
    pool: &PgPool,
    principal: Principal,
    id: Uuid,
    page: PageQuery<AssetId>,
) -> Result<Page<ImportFile, AssetId>, Error> {
    let limit = page_limit(page.limit)?;
    ensure_session(pool, principal, id).await?;
    let files = sqlx::query_as(
        "SELECT f.relative_path, f.asset_id, a.item_id, a.size_bytes, a.uploaded_bytes,
                a.status, a.scan_failure
         FROM import_files f JOIN assets a
              ON (a.workspace_id, a.id) = (f.workspace_id, f.asset_id)
         WHERE (f.workspace_id, f.import_id) = ($1, $2) AND f.asset_id < $3
               AND a.trashed_at IS NULL
         ORDER BY f.asset_id DESC LIMIT $4",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .bind(page.cursor.unwrap_or(Uuid::max().into()))
    .bind(i64::from(limit) + 1)
    .fetch_all(pool)
    .await?;
    Ok(Page::from_rows(files, limit, |file: &ImportFile| {
        file.asset_id
    }))
}

async fn ensure_session(pool: &PgPool, principal: Principal, id: Uuid) -> Result<(), Error> {
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM import_sessions WHERE (workspace_id, id) = ($1, $2))",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .fetch_one(pool)
    .await?;
    if !found {
        return Err(Error::ImportNotFound);
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<(), Error> {
    let invalid = || Error::Invalid("import path must be relative and slash-separated");
    let drive_prefix = path
        .as_bytes()
        .get(..2)
        .is_some_and(|prefix| prefix[0].is_ascii_alphabetic() && prefix[1] == b':');
    if path.len() > MAX_RELATIVE_PATH_BYTES
        || drive_prefix
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(invalid());
    }
    Ok(())
}
