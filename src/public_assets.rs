use crate::{
    assets::{Asset, Status},
    credentials::Principal,
    error::Error,
    ids::AssetId,
    lifecycle,
};
use schemars::JsonSchema;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(JsonSchema, Serialize)]
pub(crate) struct PublicLink {
    href: String,
}

pub(crate) async fn publish(
    pool: &PgPool,
    principal: Principal,
    id: AssetId,
) -> Result<PublicLink, Error> {
    principal.require_admin()?;
    let mut transaction = pool.begin().await?;
    let (status, current, public_id): (Status, bool, Option<Uuid>) = sqlx::query_as(
        "SELECT status, is_current, public_id FROM assets
         WHERE (workspace_id, id) = ($1, $2) AND trashed_at IS NULL FOR UPDATE",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Error::AssetNotFound)?;
    if status != Status::Ready || !current {
        return Err(Error::Conflict(
            "only the current scanned file can be published",
        ));
    }
    let public_id = match public_id {
        Some(public_id) => public_id,
        None => {
            let public_id = sqlx::query_scalar(
                "UPDATE assets SET public_id = gen_random_uuid()
                 WHERE (workspace_id, id) = ($1, $2) RETURNING public_id",
            )
            .bind(principal.workspace_id)
            .bind(id)
            .fetch_one(&mut *transaction)
            .await?;
            lifecycle::audit(
                &mut transaction,
                principal.workspace_id,
                Some(principal.user_id),
                "asset_published",
                id.into(),
            )
            .await?;
            public_id
        }
    };
    transaction.commit().await?;
    Ok(PublicLink {
        href: format!("/v1/public/assets/{public_id}"),
    })
}

pub(crate) async fn unpublish(
    pool: &PgPool,
    principal: Principal,
    id: AssetId,
) -> Result<(), Error> {
    principal.require_admin()?;
    let mut transaction = pool.begin().await?;
    let changed = sqlx::query(
        "UPDATE assets SET public_id = NULL
         WHERE (workspace_id, id) = ($1, $2) AND public_id IS NOT NULL",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() != 0 {
        lifecycle::audit(
            &mut transaction,
            principal.workspace_id,
            Some(principal.user_id),
            "asset_unpublished",
            id.into(),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}

pub(crate) async fn resolve(pool: &PgPool, public_id: Uuid) -> Result<Asset, Error> {
    sqlx::query_as(
        "SELECT id, item_id, series_id, version, is_current, storage_location, filename,
                size_bytes, uploaded_bytes, status, scan_failure, encode(sha256, 'hex') AS sha256, created_at
         FROM assets WHERE public_id = $1 AND status = 'ready' AND trashed_at IS NULL AND is_current",
    )
    .bind(public_id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::AssetNotFound)
}
