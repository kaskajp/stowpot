use super::{Actor, Edit, Error, PgPool, Planner, PlannerEvents, Role, Uuid, save_planner};
use crate::personal::{digest, secret};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    client: String,
    subject: Option<Uuid>,
}

#[derive(Serialize, FromRow)]
pub(crate) struct Connection {
    id: Uuid,
    subject: Uuid,
    client: String,
    pending: bool,
    expires_at: DateTime<Utc>,
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
}

pub(crate) async fn list(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
) -> Result<Vec<Connection>, Error> {
    let (mut tx, access) = actor.adult(pool, membership).await?;
    let result = sqlx::query_as(
        "SELECT g.id, subject, client, code_digest IS NOT NULL AS pending, g.expires_at
         FROM household_assistants g JOIN household_members s ON s.id=g.subject
         WHERE s.household_id=$1 AND (s.role='child' OR g.issuer=$2)
         AND g.expires_at>now() ORDER BY g.id",
    )
    .bind(access.id)
    .bind(membership)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(result)
}

pub(crate) async fn issue(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    input: Request,
) -> Result<Connection, Error> {
    let (mut tx, access) = actor.adult(pool, membership).await?;
    let subject = input.subject.unwrap_or(membership);
    if !matches!(input.client.as_str(), "chatgpt" | "claude" | "t3") {
        return Err(Error::Invalid("unknown assistant"));
    }
    if subject != membership {
        sqlx::query(
            "SELECT 1 FROM household_members WHERE id=$1 AND household_id=$2 AND role='child'",
        )
        .bind(subject)
        .bind(access.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    }
    sqlx::query("DELETE FROM household_assistants WHERE issuer=$1 AND expires_at<=now()")
        .bind(membership)
        .execute(&mut *tx)
        .await?;
    let code = secret("hpc_")?;
    let mut link: Connection = sqlx::query_as(
        "INSERT INTO household_assistants (id,issuer,subject,client,code_digest,expires_at)
         VALUES ($1,$2,$3,$4,$5,now()+interval '10 minutes') ON CONFLICT DO NOTHING
         RETURNING id,subject,client,true AS pending,expires_at",
    )
    .bind(Uuid::now_v7())
    .bind(membership)
    .bind(subject)
    .bind(input.client)
    .bind(digest(&code))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Conflict("disconnect the existing assistant first"))?;
    tx.commit().await?;
    link.code = Some(code);
    Ok(link)
}

pub(crate) async fn revoke(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    id: Uuid,
) -> Result<(), Error> {
    let (mut tx, access) = actor.adult(pool, membership).await?;
    sqlx::query("DELETE FROM household_assistants g USING household_members s
        WHERE g.id=$1 AND g.subject=s.id AND s.household_id=$2 AND (s.role='child' OR g.issuer=$3) RETURNING g.id")
        .bind(id).bind(access.id).bind(membership).fetch_optional(&mut *tx).await?.ok_or(Error::NotFound)?;
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Redemption {
    code: String,
    client: String,
}

pub(crate) async fn redeem(pool: &PgPool, input: Redemption) -> Result<Uuid, Error> {
    sqlx::query_scalar(
        "UPDATE household_assistants SET code_digest=NULL,expires_at=now()+interval '30 days'
        WHERE code_digest=$1 AND client=$2 AND expires_at>now() RETURNING id",
    )
    .bind(digest(&input.code))
    .bind(input.client)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Unauthenticated)
}

#[derive(Serialize, FromRow)]
struct Person {
    id: Uuid,
    name: String,
}

#[derive(Serialize)]
pub(crate) struct Context {
    #[serde(flatten)]
    plan: Planner,
    role: Role,
    person: Uuid,
    people: Vec<Person>,
    household: String,
}

pub(crate) async fn planner(
    pool: &PgPool,
    grant: Uuid,
    edit: Option<(Edit, &PlannerEvents)>,
) -> Result<Context, Error> {
    let Authorized {
        mut tx,
        id,
        household,
        role,
        person,
    } = authorize(pool, grant).await?;
    let people = sqlx::query_as(
        "SELECT DISTINCT coalesce(person_id,id) AS id,coalesce(person_name,name) AS name
        FROM household_members WHERE household_id=$1 ORDER BY 1",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let plan: Planner = sqlx::query_as("SELECT revision, planner FROM households WHERE id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let plan = if let Some((change, events)) = edit {
        let current = plan.planner.as_ref().unwrap_or(&serde_json::Value::Null);
        let protected = match role {
            Role::Adult => &["calendarFeed"][..],
            Role::Child => &[
                "calendarFeed",
                "weatherCity",
                "taskGroups",
                "importReceipts",
                "defaultShoppingListID",
                "recentlyDeleted",
            ][..],
        };
        if protected
            .iter()
            .any(|key| current.get(*key) != change.planner.get(*key))
        {
            return Err(Error::Forbidden("protected household content"));
        }
        save_planner(tx, id, change, events).await?
    } else {
        tx.commit().await?;
        plan
    };
    Ok(Context {
        plan,
        role,
        person,
        people,
        household,
    })
}

struct Authorized<'a> {
    tx: sqlx::Transaction<'a, sqlx::Postgres>,
    id: Uuid,
    household: String,
    role: Role,
    person: Uuid,
}

async fn authorize(pool: &PgPool, grant: Uuid) -> Result<Authorized<'_>, Error> {
    let mut tx = pool.begin().await?;
    let (id, household): (Uuid, String) = sqlx::query_as(
        "SELECT h.id,h.name FROM households h JOIN household_members m ON m.household_id=h.id
         JOIN household_assistants g ON g.issuer=m.id WHERE g.id=$1 FOR UPDATE OF h",
    )
    .bind(grant)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Unauthenticated)?;
    let (role,person): (Role,Uuid) = sqlx::query_as(
        "SELECT s.role,coalesce(s.person_id,s.id) FROM household_assistants g
         JOIN household_members m ON g.issuer=m.id JOIN household_members s ON g.subject=s.id
         LEFT JOIN personal_accounts a ON m.user_id=a.user_id LEFT JOIN personal_accounts b ON s.user_id=b.user_id
         WHERE g.id=$1 AND g.code_digest IS NULL AND g.expires_at>clock_timestamp()
         AND m.household_id=$2 AND s.household_id=$2 AND m.role='adult' AND (s.id=m.id OR s.role='child')
         AND a.deletion_requested_at IS NULL AND b.deletion_requested_at IS NULL
         AND (m.user_id IS NOT NULL OR m.refresh_until>clock_timestamp())
         AND (s.user_id IS NOT NULL OR s.refresh_until>clock_timestamp()) FOR SHARE OF g,m,s")
        .bind(grant).bind(id).fetch_optional(&mut *tx).await?.ok_or(Error::Unauthenticated)?;
    Ok(Authorized {
        tx,
        id,
        household,
        role,
        person,
    })
}

pub(crate) async fn emergency(
    pool: &PgPool,
    grant: Uuid,
    command: super::emergency::Command,
) -> Result<serde_json::Value, Error> {
    let access = authorize(pool, grant).await?;
    super::emergency::run(access.tx, access.id, access.role, command).await
}

pub(crate) async fn cars(
    pool: &PgPool,
    grant: Uuid,
    command: super::cars::Command,
    events: &PlannerEvents,
) -> Result<serde_json::Value, Error> {
    let access = authorize(pool, grant).await?;
    if access.role != Role::Adult {
        return Err(Error::Forbidden("adult cars only"));
    }
    super::cars::run(access.tx, access.id, command, events).await
}

pub(crate) async fn inventory(
    pool: &PgPool,
    grant: Uuid,
    command: super::inventory::Command,
) -> Result<serde_json::Value, Error> {
    let access = authorize(pool, grant).await?;
    if access.role != Role::Adult {
        return Err(Error::Forbidden("adult inventory only"));
    }
    super::inventory::run(access.tx, access.id, command).await
}

pub(crate) async fn files(
    pool: &PgPool,
    grant: Uuid,
    command: super::files::Command,
) -> Result<serde_json::Value, Error> {
    let access = authorize(pool, grant).await?;
    super::files::run(access.tx, access.id, access.role, command).await
}
