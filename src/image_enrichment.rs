mod ollama;

use crate::{
    assets,
    credentials::Principal,
    error::Error,
    ids::{AssetId, CmsId, ImageEnrichmentClaimId},
    storage::Storage,
    thumbnails,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction, types::Json};
use std::time::Duration;

const CLAIM_LOCK: i64 = 0x5354_4f57_494d_4745;
const MAX_ATTEMPTS: i32 = 3;
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_TAGS: usize = 16;
const MAX_CATEGORIES: usize = 8;
const MAX_LABEL_LENGTH: usize = 64;
const MAX_DESCRIPTION_LENGTH: usize = 500;

#[derive(Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Suggestions {
    tags: Vec<String>,
    categories: Vec<String>,
    description: String,
}

impl Suggestions {
    fn normalize(mut self) -> Result<Self, Error> {
        self.description = normalize_text(self.description, MAX_DESCRIPTION_LENGTH)?;
        self.tags = normalize_labels(self.tags, MAX_TAGS)?;
        self.categories = normalize_labels(self.categories, MAX_CATEGORIES)?;
        Ok(self)
    }
}

fn normalize_labels(labels: Vec<String>, limit: usize) -> Result<Vec<String>, Error> {
    if labels.len() > limit {
        return Err(Error::Invalid("too many image enrichment labels"));
    }
    labels
        .into_iter()
        .map(|label| normalize_text(label, MAX_LABEL_LENGTH))
        .collect()
}

fn normalize_text(text: String, limit: usize) -> Result<String, Error> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > limit || text.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "invalid length or characters in image enrichment text",
        ));
    }
    Ok(text.to_owned())
}

#[derive(JsonSchema, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(
    type_name = "stowpot_image_enrichment_status",
    rename_all = "snake_case"
)]
enum Status {
    Pending,
    Ready,
    Failed,
    Removed,
}

#[derive(Clone, Copy, Debug, JsonSchema, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(
    type_name = "stowpot_image_enrichment_failure",
    rename_all = "snake_case"
)]
enum Failure {
    StorageUnavailable,
    ModelUnavailable,
    ModelNotLocal,
    InvalidOutput,
    TimedOut,
    Interrupted,
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct Enrichment {
    asset_id: AssetId,
    status: Status,
    failure: Option<Failure>,
    model: Option<String>,
    model_digest: Option<String>,
    reviewed: bool,
    #[sqlx(json(nullable))]
    suggestions: Option<Suggestions>,
}

#[derive(FromRow)]
struct Claim {
    workspace_id: CmsId,
    asset_id: AssetId,
    claim_id: ImageEnrichmentClaimId,
    storage_location: String,
    size_bytes: i64,
}

/// Processes ready image previews through a local Ollama instance.
pub struct ImageEnrichmentWorker {
    model: ollama::Model,
    timeout: Duration,
}

impl ImageEnrichmentWorker {
    pub fn new(model: String, port: u16, timeout: Duration) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (Duration::from_secs(1)..=Duration::from_secs(600)).contains(&timeout),
            "image enrichment timeout must be between 1 second and 10 minutes"
        );
        Ok(Self {
            model: ollama::Model::new(model, port)?,
            timeout,
        })
    }

    pub async fn run(&self, pool: &PgPool, storage: &Storage) -> anyhow::Result<()> {
        loop {
            self.run_one(pool, storage).await?;
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    pub async fn run_one(&self, pool: &PgPool, storage: &Storage) -> anyhow::Result<bool> {
        let Some(claim) = self.claim(pool).await? else {
            return Ok(false);
        };
        let outcome = tokio::time::timeout(self.timeout, self.infer(storage, &claim))
            .await
            .unwrap_or(Err(Failure::TimedOut));
        match outcome {
            Ok(output) => self.finish(pool, &claim, output).await?,
            Err(failure) => fail(pool, &claim, failure).await?,
        }
        Ok(true)
    }

    async fn claim(&self, pool: &PgPool) -> Result<Option<Claim>, sqlx::Error> {
        let mut transaction = pool.begin().await?;
        // Serialize lease changes across worker processes without holding a connection during inference.
        let locked: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock(hashtextextended(current_schema(), $1))",
        )
        .bind(CLAIM_LOCK)
        .fetch_one(&mut *transaction)
        .await?;
        if !locked {
            transaction.rollback().await?;
            return Ok(None);
        }
        sqlx::query(
            "UPDATE asset_image_enrichment
             SET claim_id = NULL, lease_until = NULL, failure = 'interrupted',
                 status = CASE WHEN attempts >= $1 THEN 'failed'::stowpot_image_enrichment_status ELSE status END
             WHERE claim_id IS NOT NULL AND lease_until <= now()",
        )
        .bind(MAX_ATTEMPTS)
        .execute(&mut *transaction)
        .await?;
        let claim = sqlx::query_as(
            "WITH next AS (
                 SELECT e.workspace_id, e.asset_id, a.storage_location, t.size_bytes
                 FROM asset_image_enrichment e
                 JOIN assets a ON (a.workspace_id, a.id) = (e.workspace_id, e.asset_id)
                 JOIN asset_thumbnails t ON (t.workspace_id, t.asset_id) = (e.workspace_id, e.asset_id)
                 WHERE e.status = 'pending' AND e.available_at <= now()
                   AND NOT EXISTS (SELECT 1 FROM asset_image_enrichment WHERE claim_id IS NOT NULL)
                   AND a.status = 'ready' AND a.trashed_at IS NULL AND a.is_current
                   AND t.status = 'ready'
                 ORDER BY e.available_at, e.asset_id
                 LIMIT 1 FOR UPDATE OF a, e SKIP LOCKED
             )
             UPDATE asset_image_enrichment e
             SET claim_id = $1, lease_until = now() + $2 * interval '1 second', attempts = e.attempts + 1
             FROM next
             WHERE (e.workspace_id, e.asset_id) = (next.workspace_id, next.asset_id)
             RETURNING e.workspace_id, e.asset_id, e.claim_id, next.storage_location, next.size_bytes",
        )
        .bind(ImageEnrichmentClaimId::generate())
        .bind(self.timeout.as_secs() as i32 + 30)
        .fetch_optional(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(claim)
    }

    async fn infer(&self, storage: &Storage, claim: &Claim) -> Result<ollama::Output, Failure> {
        let jpeg = thumbnails::read_preview(
            storage,
            &claim.storage_location,
            claim.asset_id,
            Some(claim.size_bytes),
        )
        .await
        .map_err(|_| Failure::StorageUnavailable)?;
        self.model.describe(jpeg).await
    }

    async fn finish(
        &self,
        pool: &PgPool,
        claim: &Claim,
        output: ollama::Output,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE asset_image_enrichment
             SET status = 'ready', failure = NULL, claim_id = NULL, lease_until = NULL,
                 suggestions = $4, model = $5, model_digest = $6
             WHERE (workspace_id, asset_id, claim_id) = ($1, $2, $3) AND lease_until > now()",
        )
        .bind(claim.workspace_id)
        .bind(claim.asset_id)
        .bind(claim.claim_id)
        .bind(Json(output.suggestions))
        .bind(self.model.name())
        .bind(output.digest)
        .execute(pool)
        .await?;
        Ok(())
    }
}

async fn fail(pool: &PgPool, claim: &Claim, failure: Failure) -> anyhow::Result<()> {
    let retryable = matches!(
        failure,
        Failure::StorageUnavailable | Failure::ModelUnavailable | Failure::TimedOut
    );
    let result = sqlx::query(
        "UPDATE asset_image_enrichment
         SET status = CASE WHEN $5 AND attempts < $6 THEN 'pending' ELSE 'failed' END::stowpot_image_enrichment_status,
             failure = $4, claim_id = NULL, lease_until = NULL,
             available_at = now() + attempts * interval '1 minute'
         WHERE (workspace_id, asset_id, claim_id) = ($1, $2, $3) AND lease_until > now()",
    )
    .bind(claim.workspace_id)
    .bind(claim.asset_id)
    .bind(claim.claim_id)
    .bind(failure)
    .bind(retryable)
    .bind(MAX_ATTEMPTS)
    .execute(pool)
    .await?;
    if result.rows_affected() != 0 {
        tracing::debug!(asset_id = %claim.asset_id, ?failure, "image enrichment attempt failed");
    }
    Ok(())
}

pub(crate) async fn get(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<Enrichment, Error> {
    let row = sqlx::query_as(
        "SELECT e.asset_id, e.status, e.failure, e.model, e.model_digest, e.reviewed, e.suggestions
         FROM asset_image_enrichment e JOIN assets a ON (a.workspace_id, a.id) = (e.workspace_id, e.asset_id)
         WHERE (e.workspace_id, e.asset_id) = ($1, $2) AND a.status = 'ready' AND a.trashed_at IS NULL",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .fetch_optional(pool)
    .await?;
    if let Some(row) = row {
        return Ok(row);
    }
    assets::get(pool, principal, asset).await?;
    Err(Error::Conflict(
        "asset does not have an image enrichment job",
    ))
}

async fn lock_asset(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<Transaction<'static, Postgres>, Error> {
    principal.require_write()?;
    let mut transaction = pool.begin().await?;
    let visible: Option<AssetId> = sqlx::query_scalar(
        "SELECT id FROM assets
         WHERE (workspace_id, id) = ($1, $2) AND trashed_at IS NULL FOR UPDATE",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .fetch_optional(&mut *transaction)
    .await?;
    visible.ok_or(Error::AssetNotFound)?;
    Ok(transaction)
}

pub(crate) async fn review(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
    suggestions: Suggestions,
) -> Result<Enrichment, Error> {
    let mut transaction = lock_asset(pool, principal, asset).await?;
    let row = sqlx::query_as(
        "UPDATE asset_image_enrichment
         SET suggestions = $3, reviewed = true
         WHERE (workspace_id, asset_id) = ($1, $2) AND status = 'ready'
         RETURNING asset_id, status, failure, model, model_digest, reviewed, suggestions",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .bind(Json(suggestions.normalize()?))
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Error::Conflict(
        "image enrichment suggestions are not ready",
    ))?;
    transaction.commit().await?;
    Ok(row)
}

pub(crate) async fn remove(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<(), Error> {
    let mut transaction = lock_asset(pool, principal, asset).await?;
    let removed = sqlx::query(
        "UPDATE asset_image_enrichment SET status = 'removed', suggestions = NULL, reviewed = false
         WHERE (workspace_id, asset_id) = ($1, $2) AND status IN ('ready', 'removed')",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .execute(&mut *transaction)
    .await?;
    if removed.rows_affected() == 0 {
        return Err(Error::Conflict(
            "image enrichment suggestions are not ready",
        ));
    }
    transaction.commit().await?;
    Ok(())
}

pub(crate) async fn retry(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<Enrichment, Error> {
    let mut transaction = lock_asset(pool, principal, asset).await?;
    let row = sqlx::query_as(
        "UPDATE asset_image_enrichment e
         SET status = 'pending', failure = NULL, attempts = 0, available_at = now()
         FROM assets a
         WHERE (e.workspace_id, e.asset_id) = ($1, $2) AND e.status = 'failed'
           AND (a.workspace_id, a.id) = (e.workspace_id, e.asset_id) AND a.is_current
         RETURNING e.asset_id, e.status, e.failure, e.model, e.model_digest, e.reviewed, e.suggestions",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Error::Conflict("only failed jobs for current asset revisions can be retried"))?;
    transaction.commit().await?;
    Ok(row)
}
