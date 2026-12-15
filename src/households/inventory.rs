use super::{Actor, Error, PgPool, Postgres, Transaction, Uuid};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

mod preview;

const MAX_FILE: usize = 8 * 1024 * 1024;
const FIELDS: &[&str] = &[
    "name",
    "kind",
    "code",
    "room",
    "room_id",
    "container_id",
    "links",
    "container",
    "category",
    "brand",
    "model",
    "serial",
    "bought",
    "cost",
    "warranty",
    "sale",
    "related",
    "tags",
    "receipt",
    "notes",
    "source",
];

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    List {
        after: Option<Uuid>,
    },
    Save {
        id: Uuid,
        revision: i64,
        archived: bool,
        fields: BTreeMap<String, String>,
    },
    Attach {
        id: Uuid,
        revision: i64,
        name: String,
        data: String,
    },
    Preview {
        id: Uuid,
        digest: String,
        size: preview::Size,
    },
    Download {
        id: Uuid,
        digest: String,
    },
}

pub(crate) async fn execute(
    pool: &PgPool,
    actor: Actor,
    membership: Uuid,
    command: Command,
) -> Result<Value, Error> {
    let (tx, access) = actor.adult(pool, membership).await?;
    run(tx, access.id, command).await
}

pub(super) async fn run(
    mut tx: Transaction<'_, Postgres>,
    home: Uuid,
    command: Command,
) -> Result<Value, Error> {
    let id = match command {
        Command::List { after } => {
            let rows: Vec<Value> = sqlx::query_scalar("SELECT item FROM household_inventory_records i WHERE i.household_id=$1 AND ($2::uuid IS NULL OR i.id>$2) ORDER BY i.id LIMIT 51")
            .bind(home)
            .bind(after)
            .fetch_all(&mut *tx)
            .await?;
            let mut size = 0;
            let mut items = Vec::new();
            for row in rows {
                size += row.to_string().len();
                if size > 110 * 1024 || items.len() == 50 {
                    let last: &Value = items
                        .last()
                        .ok_or(Error::Invalid("inventory item too large"))?;
                    return Ok(json!({"items":items,"next":last["id"]}));
                }
                items.push(row);
            }
            return Ok(json!({"items":items}));
        }
        Command::Save {
            id,
            revision,
            archived,
            fields,
        } => {
            for key in ["room_id", "container_id"] {
                if let Some(value) = fields.get(key) {
                    let linked = Uuid::parse_str(value)
                        .map_err(|_| Error::Invalid("invalid inventory link"))?;
                    if linked == id || linked.to_string() != *value {
                        return Err(Error::Invalid("invalid inventory link"));
                    }
                }
            }
            if fields.get("name").is_none_or(|v| v.trim().is_empty())
                || fields
                    .get("kind")
                    .is_some_and(|k| !matches!(k.as_str(), "item" | "room" | "container"))
                || fields.iter().any(|(k, v)| {
                    !FIELDS.contains(&k.as_str())
                        || v.contains('\0')
                        || v.trim().is_empty()
                        || (!matches!(k.as_str(), "notes" | "links")
                            && (v.len() > 1024 || v.trim() != v))
                })
                || json!(fields).to_string().len() > 32 * 1024
            {
                return Err(Error::Invalid("invalid inventory fields"));
            }
            let query = if revision == 0 {
                "INSERT INTO household_inventory(household_id,id,archived,fields,revision) VALUES($1,$2,$3,$4,$5::bigint+1)"
            } else {
                "UPDATE household_inventory SET archived=$3,fields=$4,revision=revision+1 WHERE household_id=$1 AND id=$2 AND revision=$5"
            };
            let result = sqlx::query(query)
                .bind(home)
                .bind(id)
                .bind(archived)
                .bind(json!(fields))
                .bind(revision)
                .execute(&mut *tx)
                .await;
            match result {
                Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
                    return Err(Error::Conflict("inventory ID already exists"));
                }
                Ok(r) if r.rows_affected() == 0 => {
                    return Err(Error::Conflict("inventory item changed"));
                }
                other => {
                    other?;
                }
            }
            id
        }
        Command::Attach {
            id,
            revision,
            name,
            data,
        } => {
            if name.trim().is_empty()
                || name.len() > 255
                || name.contains(['/', '\\'])
                || name.chars().any(char::is_control)
                || matches!(name.as_str(), "." | "..")
            {
                return Err(Error::Invalid("invalid filename"));
            }
            let bytes = STANDARD
                .decode(data)
                .map_err(|_| Error::Invalid("invalid attachment"))?;
            if bytes.is_empty() || bytes.len() > MAX_FILE {
                return Err(Error::Invalid("invalid attachment size"));
            }
            let digest = format!("{:x}", Sha256::digest(&bytes));
            let changed = sqlx::query(
                "UPDATE household_inventory SET revision=revision+1
                 WHERE household_id=$1 AND id=$2 AND revision=$3 AND
                (SELECT count(*) FROM household_inventory_files WHERE household_id=$1 AND item_id=$2)<32")
                .bind(home).bind(id).bind(revision).execute(&mut *tx).await?;
            if changed.rows_affected() == 0 {
                return Err(Error::Conflict("item changed or file limit reached"));
            }
            let inserted = sqlx::query(
                "INSERT INTO household_inventory_files (household_id,item_id,digest,name,content)
                 VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
            )
            .bind(home)
            .bind(id)
            .bind(digest)
            .bind(name)
            .bind(bytes)
            .execute(&mut *tx)
            .await?;
            if inserted.rows_affected() == 0 {
                return Err(Error::Conflict("already attached"));
            }
            id
        }
        Command::Preview { id, digest, size } => {
            // Bound queued originals as well as running decoders.
            static QUEUE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(12);
            let _slot = QUEUE.try_acquire().map_err(|_| Error::UploadBusy)?;
            let bytes = attachment(&mut tx, home, id, digest).await?;
            tx.commit().await?;
            let jpeg = preview::render(&bytes, size).await?;
            return Ok(json!({"data": STANDARD.encode(jpeg)}));
        }
        Command::Download { id, digest } => {
            let bytes = attachment(&mut tx, home, id, digest).await?;
            return Ok(json!({"data":STANDARD.encode(bytes)}));
        }
    };

    let item: Value = sqlx::query_scalar(
        "SELECT item FROM household_inventory_records i WHERE i.household_id=$1 AND i.id=$2",
    )
    .bind(home)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(item)
}

async fn attachment(
    tx: &mut Transaction<'_, Postgres>,
    home: Uuid,
    id: Uuid,
    digest: String,
) -> Result<Vec<u8>, Error> {
    sqlx::query_scalar(
        "SELECT content FROM household_inventory_files
                 WHERE household_id=$1 AND item_id=$2 AND digest=$3",
    )
    .bind(home)
    .bind(id)
    .bind(digest)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::NotFound)
}
