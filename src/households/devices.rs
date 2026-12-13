use super::{Access, Edit, Household, Planner, describe, label, scoped, shared_planner};
use crate::{
    credentials::Principal,
    error::Error,
    personal::{Session, digest, secret},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const ACCESS_PREFIX: &str = "stowpot_device_";
pub(crate) const REFRESH_PREFIX: &str = "stowpot_device_refresh_";
const INVALID: Error = Error::Forbidden("invalid or expired pairing");

#[derive(Serialize)]
pub(crate) struct Challenge {
    code: String,
    device_secret: String,
    expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
pub(crate) struct Approval {
    id: Uuid,
    household_name: String,
    child_name: String,
}

pub(crate) async fn start(pool: &PgPool, client: &str) -> Result<Challenge, Error> {
    let mut random = [0; 6];
    getrandom::fill(&mut random).map_err(|_| Error::Entropy)?;
    let code = hex::encode(random);
    let device_secret = secret("")?;
    let mut tx = pool.begin().await?;
    // Bound anonymous requests even when multiple API instances are issuing codes.
    sqlx::query("LOCK TABLE household_pairings IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM household_pairings WHERE expires_at <= now()")
        .execute(&mut *tx)
        .await?;
    let expires_at = sqlx::query_scalar(
        "INSERT INTO household_pairings (id,client_id,code_digest,device_digest,expires_at)
         SELECT $1,$2,$3,$4,now() + interval '10 minutes'
         WHERE (SELECT count(*) FROM household_pairings) < 4096
         ON CONFLICT DO NOTHING RETURNING expires_at",
    )
    .bind(Uuid::now_v7())
    .bind(client)
    .bind(digest(&code))
    .bind(digest(&device_secret))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::PairingBusy)?;
    tx.commit().await?;
    Ok(Challenge {
        code,
        device_secret,
        expires_at,
    })
}

pub(crate) async fn approve(
    pool: &PgPool,
    actor: Principal,
    membership: Uuid,
    client: &str,
    code: &str,
    name: &str,
) -> Result<(), Error> {
    let (mut tx, access) = scoped(pool, actor, membership).await?;
    access.adult()?;
    let changed = sqlx::query(
        "UPDATE household_pairings SET issuer_id = $1, child_name = $2
         WHERE client_id = $3 AND code_digest = $4 AND issuer_id IS NULL AND expires_at > clock_timestamp()",
    )
    .bind(membership).bind(label(name)?).bind(client).bind(digest(code))
    .execute(&mut *tx).await?;
    if changed.rows_affected() == 0 {
        return Err(Error::Conflict(
            "invalid, expired or already approved pairing code",
        ));
    }
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn preview(
    pool: &PgPool,
    client: &str,
    proof: &str,
) -> Result<Option<Approval>, Error> {
    let approval: Option<(Uuid, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT p.id,h.name,p.child_name FROM household_pairings p
         LEFT JOIN household_members m ON m.id = p.issuer_id
         LEFT JOIN households h ON h.id = m.household_id
         WHERE p.client_id = $1 AND p.device_digest = $2 AND p.expires_at > clock_timestamp()",
    )
    .bind(client)
    .bind(digest(proof))
    .fetch_optional(pool)
    .await?;
    match approval.ok_or(INVALID)? {
        (id, Some(household_name), Some(child_name)) => Ok(Some(Approval {
            id,
            household_name,
            child_name,
        })),
        _ => Ok(None),
    }
}

pub(crate) async fn claim(
    pool: &PgPool,
    client: &str,
    proof: &str,
    approval: Uuid,
) -> Result<Session, Error> {
    let mut tx = pool.begin().await?;
    let household: Uuid = sqlx::query_scalar(
        "SELECT h.id FROM household_pairings p JOIN household_members m ON m.id = p.issuer_id
         JOIN households h ON h.id = m.household_id
         WHERE p.id = $1 AND p.client_id = $2 AND p.device_digest = $3 FOR UPDATE OF h",
    )
    .bind(approval)
    .bind(client)
    .bind(digest(proof))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(INVALID)?;
    let name: String = sqlx::query_scalar(
        "DELETE FROM household_pairings p USING household_members m
         WHERE p.id = $1 AND p.issuer_id = m.id AND m.household_id = $2 AND m.role = 'adult'
         AND p.expires_at > clock_timestamp() RETURNING p.child_name",
    )
    .bind(approval)
    .bind(household)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(INVALID)?;
    let id = Uuid::now_v7();
    let access_token = secret(ACCESS_PREFIX)?;
    let refresh_token = secret(REFRESH_PREFIX)?;
    let (expires_at, refresh_until) = sqlx::query_as(
        "INSERT INTO household_members (id, household_id, name, role, device_client,
         access_digest, refresh_digest, expires_at, refresh_until)
         VALUES ($1,$2,$3,'child',$4,$5,$6,now()+interval '15 minutes',now()+interval '30 days')
         RETURNING expires_at, refresh_until",
    )
    .bind(id)
    .bind(household)
    .bind(name)
    .bind(client)
    .bind(digest(&access_token))
    .bind(digest(&refresh_token))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Session {
        user_id: id.into(),
        access_token,
        refresh_token,
        expires_at,
        refresh_until,
    })
}

pub(crate) async fn refresh(pool: &PgPool, client: &str, token: &str) -> Result<Session, Error> {
    let access_token = secret(ACCESS_PREFIX)?;
    let refresh_token = secret(REFRESH_PREFIX)?;
    let (user_id, expires_at, refresh_until) = sqlx::query_as(
        "UPDATE household_members SET access_digest = $1, refresh_digest = $2,
         expires_at = LEAST(now()+interval '15 minutes',refresh_until)
         WHERE device_client = $3 AND refresh_digest = $4 AND refresh_until > clock_timestamp()
         RETURNING id,expires_at,refresh_until",
    )
    .bind(digest(&access_token))
    .bind(digest(&refresh_token))
    .bind(client)
    .bind(digest(token))
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Unauthenticated)?;
    Ok(Session {
        user_id,
        access_token,
        refresh_token,
        expires_at,
        refresh_until,
    })
}

pub(crate) async fn logout(pool: &PgPool, client: &str, token: &str) -> Result<(), Error> {
    sqlx::query("DELETE FROM household_members WHERE device_client = $1 AND refresh_digest = $2")
        .bind(client)
        .bind(digest(token))
        .execute(pool)
        .await?;
    Ok(())
}

async fn authorized<'a>(
    pool: &'a PgPool,
    client: &str,
    token: &str,
) -> Result<(Transaction<'a, Postgres>, Access), Error> {
    let mut tx = pool.begin().await?;
    let household: Uuid = sqlx::query_scalar(
        "SELECT h.id FROM households h JOIN household_members m ON m.household_id = h.id
         WHERE m.device_client = $1 AND m.access_digest = $2 FOR UPDATE OF h",
    )
    .bind(client)
    .bind(digest(token))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Unauthenticated)?;
    let access = sqlx::query_as(
        "SELECT household_id AS id,id AS membership_id,role FROM household_members
         WHERE household_id = $1 AND device_client = $2 AND access_digest = $3
           AND expires_at > clock_timestamp() AND role = 'child' FOR UPDATE",
    )
    .bind(household)
    .bind(client)
    .bind(digest(token))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Unauthenticated)?;
    Ok((tx, access))
}

pub(crate) async fn lookup(pool: &PgPool, client: &str, token: &str) -> Result<Household, Error> {
    let (mut tx, access) = authorized(pool, client, token).await?;
    let household = describe(&mut tx, access).await?;
    tx.commit().await?;
    Ok(household)
}

pub(crate) async fn planner(
    pool: &PgPool,
    client: &str,
    token: &str,
    membership: Uuid,
    edit: Option<Edit>,
) -> Result<Planner, Error> {
    let (tx, access) = authorized(pool, client, token).await?;
    if membership != access.membership_id {
        return Err(Error::Forbidden("current device membership is required"));
    }
    shared_planner(tx, access, edit).await
}
