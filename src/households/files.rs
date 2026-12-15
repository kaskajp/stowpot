use super::{Actor, Error, PgPool, Postgres, Role, Transaction, Uuid};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub(crate) struct Command {
    scope: String,
    owner: Uuid,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    List,
    Attach { name: String, data: String },
    Download { digest: String },
    Remove { digest: String },
}

pub(crate) async fn execute(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    command: Command,
) -> Result<Value, Error> {
    let (tx, access) = actor.access(pool, membership).await?;
    run(tx, access.id, access.role, command).await
}

pub(super) async fn run(
    mut tx: Transaction<'_, Postgres>,
    home: Uuid,
    role: Role,
    command: Command,
) -> Result<Value, Error> {
    let Command {
        scope,
        owner,
        action,
    } = command;
    if role != Role::Adult
        && (scope != "project" || !matches!(action, Action::List | Action::Download { .. }))
    {
        return Err(Error::Forbidden("adult access required"));
    }
    let exists: bool = match scope.as_str() {
        "project" => {
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM households h CROSS JOIN LATERAL
        jsonb_array_elements(h.planner->'taskGroups') g
        WHERE h.id=$1 AND lower(g->>'id')=$2 AND g->>'color' IS NULL)",
            )
            .bind(home)
            .bind(owner.to_string())
            .fetch_one(&mut *tx)
            .await?
        }
        "car" => {
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM household_cars WHERE household_id=$1 AND id=$2)",
            )
            .bind(home)
            .bind(owner)
            .fetch_one(&mut *tx)
            .await?
        }
        _ => return Err(Error::Invalid("invalid attachment type")),
    };
    if !exists {
        return Err(Error::Invalid("unknown car or project"));
    }
    match action {
        Action::List => {}
        Action::Attach { name, data } => {
            let (bytes, digest) = super::inventory::decode_attachment(&name, data)?;
            let inserted=sqlx::query("INSERT INTO household_files (household_id,scope,owner_id,digest,name,content)
                SELECT $1,$2,$3,$4,$5,$6 WHERE
                (SELECT count(*) FROM household_files WHERE household_id=$1 AND scope=$2 AND owner_id=$3)<32
                ON CONFLICT DO NOTHING")
                .bind(home).bind(&scope).bind(owner).bind(digest).bind(name).bind(bytes).execute(&mut *tx).await?;
            if inserted.rows_affected() != 1 {
                return Err(Error::Conflict("duplicate or file limit reached"));
            }
        }
        Action::Download { digest } => {
            let bytes: Vec<u8> = sqlx::query_scalar(
                "SELECT content FROM household_files
                WHERE household_id=$1 AND scope=$2 AND owner_id=$3 AND digest=$4",
            )
            .bind(home)
            .bind(scope)
            .bind(owner)
            .bind(digest)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Invalid("unknown file"))?;
            return Ok(json!({"data":STANDARD.encode(bytes)}));
        }
        Action::Remove { digest } => {
            let deleted=sqlx::query("DELETE FROM household_files WHERE household_id=$1 AND scope=$2 AND owner_id=$3 AND digest=$4")
                .bind(home).bind(&scope).bind(owner).bind(digest).execute(&mut *tx).await?;
            if deleted.rows_affected() != 1 {
                return Err(Error::Conflict("file no longer present"));
            }
        }
    }
    let files: Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('name',name,'digest',digest)
            FROM household_files WHERE household_id=$1 AND scope=$2 AND owner_id=$3 ORDER BY name,digest")
            .bind(home).bind(scope).bind(owner).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"files":files}))
}
