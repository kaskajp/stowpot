pub(crate) mod assistants;
pub(crate) mod calendars;
pub(crate) mod cars;
pub(crate) mod devices;
pub(crate) mod emergency;
pub(crate) mod files;
pub(crate) mod inventory;
pub(crate) mod notifications;
pub(crate) mod people;

use crate::{credentials::Principal, error::Error, ids::UserId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::time::Duration;
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "household_role", rename_all = "snake_case")]
pub(crate) enum Role {
    Adult,
    Child,
}

#[derive(Serialize, FromRow)]
struct Member {
    id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    device: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    person_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    person_name: Option<String>,
    name: String,
    role: Role,
}

#[derive(Serialize, FromRow)]
struct Pending {
    id: Uuid,
    role: Role,
    expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
pub(crate) struct Household {
    id: Uuid,
    name: String,
    membership_id: Uuid,
    members: Vec<Member>,
    invitations: Vec<Pending>,
}

#[derive(Serialize)]
pub(crate) struct Invitation {
    id: Uuid,
    code: String,
    expires_at: DateTime<Utc>,
}

#[derive(FromRow, Serialize)]
pub(crate) struct Planner {
    revision: i64,
    planner: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Edit {
    expected_revision: i64,
    planner: Value,
}

#[derive(FromRow)]
struct Access {
    id: Uuid,
    membership_id: Uuid,
    role: Role,
}

impl Access {
    fn adult(&self) -> Result<(), Error> {
        if self.role != Role::Adult {
            return Err(Error::Forbidden("an adult household member is required"));
        }
        Ok(())
    }
}

fn label(name: &str) -> Result<&str, Error> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "provide a name of 1 to 100 printable characters",
        ));
    }
    Ok(name)
}

async fn personal(pool: &PgPool, actor: Principal) -> Result<Transaction<'_, Postgres>, Error> {
    if actor.token_id.is_some() {
        return Err(Error::Forbidden("a personal session is required"));
    }
    let mut tx = pool.begin().await?;
    sqlx::query(
        "SELECT 1 FROM personal_accounts WHERE user_id = $1 AND workspace_id = $2
                 AND deletion_requested_at IS NULL FOR UPDATE",
    )
    .bind(actor.user_id)
    .bind(actor.workspace_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Forbidden("a personal session is required"))?;
    Ok(tx)
}

// Lock the household first, then read membership again after any concurrent removal commits.
async fn current(
    tx: &mut Transaction<'_, Postgres>,
    user: UserId,
) -> Result<Option<Access>, Error> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT h.id FROM households h JOIN household_members m ON m.household_id = h.id
         WHERE m.user_id = $1 FOR UPDATE OF h",
    )
    .bind(user)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(id) = id else { return Ok(None) };
    Ok(sqlx::query_as(
        "SELECT household_id AS id, id AS membership_id, role FROM household_members
         WHERE user_id = $1 AND household_id = $2",
    )
    .bind(user)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?)
}

async fn scoped(
    pool: &PgPool,
    actor: Principal,
    membership: Uuid,
) -> Result<(Transaction<'_, Postgres>, Access), Error> {
    let mut tx = personal(pool, actor).await?;
    let access = current(&mut tx, actor.user_id)
        .await?
        .filter(|a| a.membership_id == membership)
        .ok_or(Error::Forbidden("current household membership is required"))?;
    Ok((tx, access))
}

pub(crate) enum Actor {
    Account(Principal),
    Device { client: String, token: String },
}

impl Actor {
    async fn access<'a>(
        &self,
        pool: &'a PgPool,
        membership: Uuid,
    ) -> Result<(Transaction<'a, Postgres>, Access), Error> {
        let (tx, access) = match self {
            Self::Account(actor) => scoped(pool, *actor, membership).await?,
            Self::Device { client, token } => devices::authorized(pool, client, token).await?,
        };
        if access.membership_id != membership {
            return Err(Error::Forbidden("current household membership is required"));
        }
        Ok((tx, access))
    }

    async fn adult(
        self,
        pool: &PgPool,
        membership: Uuid,
    ) -> Result<(Transaction<'_, Postgres>, Access), Error> {
        let (tx, access) = self.access(pool, membership).await?;
        access.adult()?;
        Ok((tx, access))
    }
}

async fn describe(tx: &mut Transaction<'_, Postgres>, access: Access) -> Result<Household, Error> {
    let name = sqlx::query_scalar("SELECT name FROM households WHERE id = $1")
        .bind(access.id)
        .fetch_one(&mut **tx)
        .await?;
    let members = sqlx::query_as(
        "SELECT id, name, role, device_client IS NOT NULL AS device, person_id, person_name FROM household_members WHERE household_id = $1 ORDER BY id",
    )
    .bind(access.id)
    .fetch_all(&mut **tx)
    .await?;
    let invitations = if access.role == Role::Adult {
        sqlx::query_as(
            "SELECT i.id, i.role, i.expires_at FROM household_invitations i
                        JOIN household_members m ON m.id = i.issuer_id
                        WHERE m.household_id = $1 AND i.expires_at > now()
             UNION ALL
             SELECT p.id, p.role, p.expires_at FROM household_pairings p
                        JOIN household_members m ON m.id = p.issuer_id
                        WHERE m.household_id = $1 AND p.expires_at > now() ORDER BY id",
        )
        .bind(access.id)
        .fetch_all(&mut **tx)
        .await?
    } else {
        Vec::new()
    };
    Ok(Household {
        id: access.id,
        name,
        membership_id: access.membership_id,
        members,
        invitations,
    })
}

impl Household {
    pub(crate) fn legacy_roster(mut self) -> Self {
        for member in &mut self.members {
            member.device = None;
            member.person_id = None;
            member.person_name = None;
        }
        self
    }
}

pub(crate) async fn lookup(pool: &PgPool, actor: Principal) -> Result<Option<Household>, Error> {
    let mut tx = personal(pool, actor).await?;
    let result = match current(&mut tx, actor.user_id).await? {
        Some(access) => Some(describe(&mut tx, access).await?),
        None => None,
    };
    tx.commit().await?;
    Ok(result)
}

async fn enroll(
    mut tx: Transaction<'_, Postgres>,
    user: UserId,
    id: Uuid,
    name: &str,
    role: Role,
) -> Result<Household, Error> {
    let membership_id = Uuid::now_v7();
    let inserted = sqlx::query(
        "INSERT INTO household_members (id,household_id,user_id,name,role)
                 VALUES ($1,$2,$3,$4,$5) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(membership_id)
    .bind(id)
    .bind(user)
    .bind(label(name)?)
    .bind(role)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Conflict("already a household member"));
    }
    let household = describe(
        &mut tx,
        Access {
            id,
            membership_id,
            role,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(household)
}

pub(crate) async fn create(
    pool: &PgPool,
    actor: Principal,
    name: &str,
    member_name: &str,
) -> Result<Household, Error> {
    let mut tx = personal(pool, actor).await?;
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO households (id, name) VALUES ($1,$2)")
        .bind(id)
        .bind(label(name)?)
        .execute(&mut *tx)
        .await?;
    enroll(tx, actor.user_id, id, member_name, Role::Adult).await
}

pub(crate) async fn rename(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    expected_name: &str,
    name: &str,
) -> Result<Household, Error> {
    let (mut tx, access) = actor.adult(pool, membership).await?;
    let updated = sqlx::query("UPDATE households SET name = $1 WHERE id = $2 AND name IN ($3, $1)")
        .bind(label(name)?)
        .bind(access.id)
        .bind(expected_name)
        .execute(&mut *tx)
        .await?;
    if updated.rows_affected() == 0 {
        return Err(Error::Conflict("household name changed"));
    }
    let household = describe(&mut tx, access).await?;
    tx.commit().await?;
    Ok(household)
}

pub(crate) async fn invite(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    role: Role,
) -> Result<Invitation, Error> {
    let (mut tx, _) = actor.adult(pool, membership).await?;
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|_| Error::Entropy)?;
    let code = hex::encode(random);
    let id = Uuid::now_v7();
    sqlx::query("DELETE FROM household_invitations WHERE issuer_id = $1 AND expires_at <= now()")
        .bind(membership)
        .execute(&mut *tx)
        .await?;
    let expires_at = sqlx::query_scalar(
        "INSERT INTO household_invitations (id,issuer_id,digest,role,expires_at)
         VALUES ($1,$2,$3,$4,now() + interval '24 hours') RETURNING expires_at",
    )
    .bind(id)
    .bind(membership)
    .bind(Sha256::digest(code.as_bytes()).to_vec())
    .bind(role)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Invitation {
        id,
        code,
        expires_at,
    })
}

pub(crate) async fn join(
    pool: &PgPool,
    actor: Principal,
    code: &str,
    name: &str,
) -> Result<Household, Error> {
    let mut tx = personal(pool, actor).await?;
    let digest = Sha256::digest(code.as_bytes()).to_vec();
    let invalid = || Error::Forbidden("invalid or expired invitation");
    let id: Uuid = sqlx::query_scalar(
        "SELECT h.id FROM household_invitations i JOIN household_members m ON m.id = i.issuer_id
         JOIN households h ON h.id = m.household_id WHERE i.digest = $1 FOR UPDATE OF h",
    )
    .bind(&digest)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(invalid)?;
    let role: Role = sqlx::query_scalar(
        "DELETE FROM household_invitations i USING household_members m
         WHERE i.digest = $1 AND i.expires_at > clock_timestamp() AND i.issuer_id = m.id
         AND m.household_id = $2 AND m.role = 'adult'
         AND (m.user_id IS NOT NULL OR m.refresh_until > clock_timestamp()) RETURNING i.role",
    )
    .bind(digest)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(invalid)?;
    enroll(tx, actor.user_id, id, name, role).await
}

pub(crate) async fn cancel(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    invite: Uuid,
) -> Result<(), Error> {
    let (mut tx, access) = actor.adult(pool, membership).await?;
    let removed = sqlx::query(
        "DELETE FROM household_invitations i USING household_members m
         WHERE i.id = $1 AND i.issuer_id = m.id AND m.household_id = $2",
    )
    .bind(invite)
    .bind(access.id)
    .execute(&mut *tx)
    .await?;
    if removed.rows_affected() == 0 {
        let cancelled = sqlx::query(
            "DELETE FROM household_pairings p USING household_members m
             WHERE p.id = $1 AND p.issuer_id = m.id AND m.household_id = $2",
        )
        .bind(invite)
        .bind(access.id)
        .execute(&mut *tx)
        .await?;
        if cancelled.rows_affected() == 0 {
            return Err(Error::NotFound);
        }
    }
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn revoke(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    target: Uuid,
) -> Result<(), Error> {
    let (mut tx, access) = actor.adult(pool, membership).await?;
    if target == membership {
        return Err(Error::Conflict("cannot revoke your own membership"));
    }
    ensure_recovery(&mut tx, access.id, target).await?;
    let removed = sqlx::query("DELETE FROM household_members WHERE id = $1 AND household_id = $2")
        .bind(target)
        .bind(access.id)
        .execute(&mut *tx)
        .await?;
    if removed.rows_affected() != 1 {
        return Err(Error::NotFound);
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Clone)]
pub(crate) struct PlannerEvents(broadcast::Sender<Uuid>);

impl PlannerEvents {
    pub(crate) fn new() -> Self {
        Self(broadcast::Sender::new(256))
    }

    pub(crate) async fn wait(
        &self,
        pool: &PgPool,
        actor: Actor,
        membership: Uuid,
        revision: i64,
    ) -> Result<Option<i64>, Error> {
        if revision < 0 {
            return Err(Error::Invalid("expected a nonnegative revision"));
        }
        // Subscribe first so a commit between the revision check and recv cannot be missed.
        let mut events = self.0.subscribe();
        let (household, current) = revision_for(pool, &actor, membership).await?;
        if current != revision {
            return Ok(Some(current));
        }
        let wake = async {
            while let Ok(changed) = events.recv().await {
                if changed == household {
                    break;
                }
            }
        };
        if tokio::time::timeout(Duration::from_secs(9), wake)
            .await
            .is_err()
        {
            return Ok(None);
        }
        let (_, latest) = revision_for(pool, &actor, membership).await?;
        Ok((latest != revision).then_some(latest))
    }
}

async fn revision_for(
    pool: &PgPool,
    actor: &Actor,
    membership: Uuid,
) -> Result<(Uuid, i64), Error> {
    let (mut tx, access) = actor.access(pool, membership).await?;
    let revision = sqlx::query_scalar("SELECT revision FROM households WHERE id = $1")
        .bind(access.id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((access.id, revision))
}

pub(crate) async fn planner(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    edit: Option<(Edit, &PlannerEvents)>,
) -> Result<Planner, Error> {
    let (mut tx, access) = actor.access(pool, membership).await?;
    let Some((edit, events)) = edit else {
        let planner = sqlx::query_as("SELECT revision, planner FROM households WHERE id = $1")
            .bind(access.id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(planner);
    };
    save_planner(tx, access.id, edit, events).await
}

async fn save_planner(
    mut tx: Transaction<'_, Postgres>,
    household: Uuid,
    mut edit: Edit,
    events: &PlannerEvents,
) -> Result<Planner, Error> {
    if !edit.planner.is_object() || edit.expected_revision < 0 {
        return Err(Error::Invalid(
            "expected a planner object and nonnegative revision",
        ));
    }
    people::normalize(&mut tx, household, &mut edit.planner).await?;
    let planner = sqlx::query_as(
        "UPDATE households SET planner = $1, revision = revision + 1
        WHERE id = $2 AND revision = $3 RETURNING revision, planner",
    )
    .bind(edit.planner)
    .bind(household)
    .bind(edit.expected_revision)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Conflict("planner revision changed"))?;
    tx.commit().await?;
    // No receiver means there are no active readers. Reconnecting clients check the stored revision.
    let _ = events.0.send(household);
    Ok(planner)
}

// A paired adult session expires and cannot recover a household by signing in again.
async fn ensure_recovery(
    tx: &mut Transaction<'_, Postgres>,
    household: Uuid,
    leaving: Uuid,
) -> Result<(), Error> {
    let stranded: bool = sqlx::query_scalar(
        "SELECT count(*) > 0 AND NOT bool_or(role = 'adult' AND user_id IS NOT NULL)
         FROM household_members WHERE household_id = $1 AND id <> $2",
    )
    .bind(household)
    .bind(leaving)
    .fetch_one(&mut **tx)
    .await?;
    if stranded {
        return Err(Error::Conflict(
            "keep an adult with an Apple account in the household",
        ));
    }
    Ok(())
}

async fn departure(
    tx: &mut Transaction<'_, Postgres>,
    user: UserId,
) -> Result<Option<Access>, Error> {
    let Some(access) = current(tx, user).await? else {
        return Ok(None);
    };
    ensure_recovery(tx, access.id, access.membership_id).await?;
    Ok(Some(access))
}

pub(crate) async fn check_departure(pool: &PgPool, actor: Principal) -> Result<(), Error> {
    let mut tx = personal(pool, actor).await?;
    departure(&mut tx, actor.user_id).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn depart(tx: &mut Transaction<'_, Postgres>, user: UserId) -> Result<(), Error> {
    let Some(access) = departure(tx, user).await? else {
        return Ok(());
    };
    sqlx::query("DELETE FROM household_members WHERE id = $1")
        .bind(access.membership_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "DELETE FROM households WHERE id = $1 AND NOT EXISTS
                 (SELECT 1 FROM household_members WHERE household_id = $1)",
    )
    .bind(access.id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
