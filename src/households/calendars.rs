use super::Actor;
use crate::{
    error::Error,
    personal::{digest, secret},
};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

mod ical;

#[derive(sqlx::FromRow, Serialize)]
pub(crate) struct Link {
    id: Uuid,
    issuer: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[sqlx(default)]
    token: Option<String>,
}

pub(crate) async fn list(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
) -> Result<Vec<Link>, Error> {
    let (mut tx, access) = actor.adult(pool, membership).await?;
    let links = sqlx::query_as(
        "SELECT l.id, l.issuer FROM calendar_links l JOIN household_members m ON l.issuer=m.id
         WHERE m.household_id=$1 ORDER BY l.id",
    )
    .bind(access.id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(links)
}

pub(crate) async fn issue(pool: &PgPool, actor: Actor, membership: Uuid) -> Result<Link, Error> {
    let (mut tx, _) = actor.adult(pool, membership).await?;
    let token = secret("hp_")?;
    let id = Uuid::now_v7();
    let result = sqlx::query(
        "INSERT INTO calendar_links (id,issuer,digest) VALUES ($1,$2,$3) ON CONFLICT (issuer) DO NOTHING"
    ).bind(id).bind(membership).bind(digest(&token)).execute(&mut *tx).await?;
    if result.rows_affected() == 0 {
        return Err(Error::Conflict(
            "revoke the existing link before creating another",
        ));
    }
    tx.commit().await?;
    Ok(Link {
        id,
        issuer: membership,
        token: Some(token),
    })
}

pub(crate) async fn revoke(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    id: Uuid,
) -> Result<(), Error> {
    let (mut tx, access) = actor.adult(pool, membership).await?;
    let result = sqlx::query(
        "DELETE FROM calendar_links l USING household_members m
         WHERE l.id=$1 AND l.issuer=m.id AND m.household_id=$2",
    )
    .bind(id)
    .bind(access.id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn read(pool: &PgPool, file: &str) -> Result<String, Error> {
    let token = file
        .strip_suffix(".ics")
        .filter(|s| s.starts_with("hp_") && s.len() == 67)
        .ok_or(Error::NotFound)?;
    let (activities, revision): (serde_json::Value, i64) = sqlx::query_as(
        "SELECT COALESCE(h.planner->'activities','[]'::jsonb), h.revision
         FROM calendar_links l JOIN household_members m ON l.issuer=m.id
         JOIN households h ON h.id=m.household_id
         LEFT JOIN personal_accounts a ON m.user_id=a.user_id
         WHERE l.digest=$1 AND m.role='adult' AND a.deletion_requested_at IS NULL
           AND (m.user_id IS NOT NULL OR m.refresh_until > now())",
    )
    .bind(digest(token))
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)?;
    ical::render(activities, revision)
}
