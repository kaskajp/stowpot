use crate::{
    credentials::Principal,
    error::Error,
    ids::{AssetId, MediaGrantId},
    lifecycle,
};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};

const SECRET_BYTES: usize = 32;
const DEFAULT_TTL: u16 = 300;
const MAX_TTL: u16 = 900;

#[derive(Clone, Copy, Deserialize, Eq, JsonSchema, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_media_grant_kind", rename_all = "snake_case")]
pub(crate) enum Kind {
    Thumbnail,
    Audio,
    Video,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub(crate) kind: Kind,
    pub(crate) ttl_seconds: Option<u16>,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct IssuedGrant {
    id: MediaGrantId,
    kind: Kind,
    expires_at: DateTime<Utc>,
    href: String,
}

#[derive(FromRow)]
pub(crate) struct Access {
    pub(crate) asset_id: AssetId,
    pub(crate) kind: Kind,
    #[sqlx(flatten)]
    pub(crate) principal: Principal,
}

pub(crate) async fn issue(
    pool: &PgPool,
    enabled: bool,
    principal: Principal,
    asset: AssetId,
    input: Input,
) -> Result<IssuedGrant, Error> {
    if !enabled {
        return Err(Error::Forbidden("media grants are disabled"));
    }
    principal.require_admin()?;
    let seconds = input.ttl_seconds.unwrap_or(DEFAULT_TTL);
    if !(1..=MAX_TTL).contains(&seconds) {
        return Err(Error::Invalid(
            "grant lifetime must be between 1 and 900 seconds",
        ));
    }
    let mut secret = [0; SECRET_BYTES];
    getrandom::fill(&mut secret).map_err(|_| Error::Entropy)?;
    let token = hex::encode(secret);
    let id = MediaGrantId::generate();
    let mut transaction = pool.begin().await?;
    let expires_at = sqlx::query_scalar(
        "INSERT INTO media_grants (workspace_id, id, asset_id, token_id, digest, kind, expires_at)
         SELECT a.workspace_id, $3, a.id, $4, $5, $6, now() + make_interval(secs => $7)
         FROM assets a
         WHERE (a.workspace_id, a.id) = ($1, $2) AND a.status = 'ready' AND a.trashed_at IS NULL AND a.is_current
           AND CASE $6
             WHEN 'thumbnail' THEN EXISTS (SELECT 1 FROM asset_thumbnails t WHERE (t.workspace_id, t.asset_id) = (a.workspace_id, a.id) AND t.status = 'ready')
             WHEN 'audio' THEN EXISTS (SELECT 1 FROM asset_audio s WHERE (s.workspace_id, s.asset_id) = (a.workspace_id, a.id) AND s.status = 'ready')
             WHEN 'video' THEN EXISTS (SELECT 1 FROM asset_video_variants v WHERE (v.workspace_id, v.asset_id) = (a.workspace_id, a.id))
           END
         FOR UPDATE OF a
         RETURNING expires_at",
    )
    .bind(principal.workspace_id).bind(asset).bind(id)
    .bind(principal.token_id.ok_or(Error::Forbidden("media grants require a local administrator credential"))?)
    .bind(Sha256::digest(token.as_bytes()).to_vec()).bind(input.kind).bind(f64::from(seconds))
    .fetch_optional(&mut *transaction).await?.ok_or(Error::Conflict("the requested media is not ready"))?;
    lifecycle::audit(
        &mut transaction,
        principal.workspace_id,
        Some(principal.user_id),
        "media_grant_issued",
        asset.into(),
    )
    .await?;
    transaction.commit().await?;
    let suffix = if input.kind == Kind::Video {
        "video/master.m3u8"
    } else {
        "content"
    };
    Ok(IssuedGrant {
        id,
        kind: input.kind,
        expires_at,
        href: format!("/v1/media-grants/{token}/{suffix}"),
    })
}

pub(crate) async fn revoke(
    pool: &PgPool,
    principal: Principal,
    id: MediaGrantId,
) -> Result<(), Error> {
    principal.require_admin()?;
    let mut transaction = pool.begin().await?;
    let asset: Option<AssetId> = sqlx::query_scalar(
        "UPDATE media_grants SET revoked_at = now()
         WHERE (workspace_id, id) = ($1, $2) AND revoked_at IS NULL RETURNING asset_id",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .fetch_optional(&mut *transaction)
    .await?;
    if let Some(asset) = asset {
        lifecycle::audit(
            &mut transaction,
            principal.workspace_id,
            Some(principal.user_id),
            "media_grant_revoked",
            asset.into(),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}

pub(crate) async fn resolve(pool: &PgPool, token: &str) -> Result<Access, Error> {
    if token.len() != SECRET_BYTES * 2 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::Unauthenticated);
    }
    sqlx::query_as(
        "SELECT g.asset_id, g.kind, g.workspace_id, t.user_id, t.id AS token_id,
                false AS can_write, false AS can_manage_types, false AS can_administer
         FROM media_grants g
         JOIN api_tokens t ON (t.workspace_id, t.id) = (g.workspace_id, g.token_id)
         JOIN users u ON (u.workspace_id, u.id) = (t.workspace_id, t.user_id)
         JOIN assets a ON (a.workspace_id, a.id) = (g.workspace_id, g.asset_id)
         WHERE g.digest = $1 AND g.revoked_at IS NULL AND g.expires_at > now()
           AND t.revoked_at IS NULL AND t.can_administer AND u.active AND u.role = 'admin'
           AND a.status = 'ready' AND a.trashed_at IS NULL AND a.is_current",
    )
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Unauthenticated)
}
