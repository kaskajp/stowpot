use crate::{
    content_types::{self, ItemReference, TypeVersion},
    credentials::Principal,
    error::Error,
    idempotency::validate_idempotency_key,
    ids::{CmsId, ItemId},
};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder, Transaction, types::Json};
use std::time::Instant;
use uuid::Uuid;

const MAX_CONTENT_BYTES: usize = 32 * 1024;
const MAX_PAGE_SIZE: u16 = 100;
const DEFAULT_PAGE_SIZE: u16 = 50;
const MAX_TITLE_CHARS: usize = 200;
const MAX_TAGS: usize = 32;
const MAX_TAG_CHARS: usize = 80;
const MAX_SEARCH_CHARS: usize = 512;
const INITIAL_REVISION: i32 = 1;

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "format", content = "value", rename_all = "snake_case")]
pub(crate) enum Content {
    Markdown(String),
    Json(Value),
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemInput {
    title: String,
    content: Content,
    #[serde(default)]
    #[schemars(with = "Option<TypeVersion>")]
    content_type: TypeSelection,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Clone, Copy, Default)]
enum TypeSelection {
    #[default]
    Keep,
    Set(Option<TypeVersion>),
}

impl<'de> Deserialize<'de> for TypeSelection {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<TypeVersion>::deserialize(deserializer).map(Self::Set)
    }
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListInput {
    pub(crate) cursor: Option<ItemId>,
    pub(crate) limit: Option<u16>,
    pub(crate) q: Option<String>,
    #[serde(default)]
    pub(crate) archived: bool,
    pub(crate) content_type_id: Option<crate::ids::ContentTypeId>,
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct Item {
    pub(crate) id: ItemId,
    revision: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archived_at: Option<DateTime<Utc>>,
    title: String,
    #[sqlx(json)]
    content: Content,
    #[sqlx(json(nullable))]
    content_type: Option<TypeVersion>,
    tags: Vec<String>,
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct ItemSummary {
    id: ItemId,
    revision: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archived_at: Option<DateTime<Utc>>,
    title: String,
    tags: Vec<String>,
    #[sqlx(json(nullable))]
    content_type: Option<TypeVersion>,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct ItemPage {
    items: Vec<ItemSummary>,
    next_cursor: Option<ItemId>,
}

pub(crate) enum CreateOutcome {
    Created(Item),
    Replayed(Item),
}

impl CreateOutcome {
    pub(crate) fn into_item(self) -> Item {
        match self {
            Self::Created(item) | Self::Replayed(item) => item,
        }
    }
}

pub(crate) async fn create(
    pool: &PgPool,
    principal: Principal,
    input: ItemInput,
    key: Option<&str>,
) -> Result<CreateOutcome, Error> {
    principal.require_write()?;
    let input = input.validate()?;
    let content_type = match input.content_type {
        TypeSelection::Keep => None,
        TypeSelection::Set(version) => version,
    };
    let key = validate_idempotency_key(key)?;
    let id = ItemId::generate();
    let mut transaction = pool.begin().await?;

    let timestamps = sqlx::query_as(
        "INSERT INTO items (workspace_id, id, current_revision, creation_key)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (workspace_id, creation_key) DO NOTHING
         RETURNING created_at, archived_at",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .bind(INITIAL_REVISION)
    .bind(key)
    .fetch_optional(&mut *transaction)
    .await?;

    let Some(timestamps) = timestamps else {
        let item: Item = sqlx::query_as(
            "SELECT i.id, r.revision, i.created_at, r.created_at AS updated_at,
                    r.title, r.content, r.tags, i.archived_at,
                    CASE WHEN r.content_type_id IS NOT NULL THEN
                      jsonb_build_object('id', r.content_type_id, 'version', r.content_type_version)
                    END AS content_type
             FROM items i
             JOIN item_revisions r ON r.workspace_id = i.workspace_id AND r.item_id = i.id
             WHERE i.workspace_id = $1 AND i.creation_key = $2 AND r.revision = $3",
        )
        .bind(principal.workspace_id)
        .bind(key)
        .bind(INITIAL_REVISION)
        .fetch_one(&mut *transaction)
        .await?;
        if item.title != input.title
            || item.content != input.content
            || item.tags != input.tags
            || item.content_type != content_type
        {
            return Err(Error::Conflict(
                "idempotency key already used for different content",
            ));
        }
        transaction.commit().await?;
        return Ok(CreateOutcome::Replayed(item));
    };

    let item = insert_revision(
        &mut transaction,
        principal.workspace_id,
        id,
        INITIAL_REVISION,
        timestamps,
        input,
        content_type,
    )
    .await?;
    transaction.commit().await?;
    Ok(CreateOutcome::Created(item))
}

pub(crate) async fn get(
    pool: &PgPool,
    principal: Principal,
    id: ItemId,
    revision: Option<i32>,
) -> Result<Item, Error> {
    if revision.is_some_and(|revision| revision <= 0) {
        return Err(Error::Invalid("item revision must be positive"));
    }
    sqlx::query_as(
        "SELECT i.id, r.revision, i.created_at, r.created_at AS updated_at,
                r.title, r.content, r.tags, i.archived_at,
                CASE WHEN r.content_type_id IS NOT NULL THEN
                  jsonb_build_object('id', r.content_type_id, 'version', r.content_type_version)
                END AS content_type
         FROM items i
         JOIN item_revisions r ON (r.workspace_id, r.item_id, r.revision) =
                                  (i.workspace_id, i.id, COALESCE($3, i.current_revision))
         WHERE i.workspace_id = $1 AND i.id = $2",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .bind(revision)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::NotFound)
}

pub(crate) async fn list(
    pool: &PgPool,
    principal: Principal,
    input: ListInput,
) -> Result<ItemPage, Error> {
    let limit = input.limit.unwrap_or(DEFAULT_PAGE_SIZE);
    if limit == 0 || limit > MAX_PAGE_SIZE {
        return Err(Error::Invalid("limit must be between 1 and 100"));
    }
    let search = input.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    if search.is_some_and(|q| q.chars().count() > MAX_SEARCH_CHARS || q.contains('\0')) {
        return Err(Error::Invalid(
            "search must contain at most 512 characters and no NUL bytes",
        ));
    }

    let before = input.cursor.unwrap_or(Uuid::max().into());
    let fetch_limit = i64::from(limit) + 1;
    let mut items = if let Some(search) = search {
        let acquire_started = Instant::now();
        let mut connection = pool.acquire().await?;
        let pool_wait_ms = acquire_started.elapsed().as_secs_f64() * 1_000.0;
        let query_started = Instant::now();
        let result = sqlx::query_as::<_, ItemSummary>(include_str!("item_search.sql"))
            // PostgreSQL uses term frequency to choose between GIN and an ordered scan.
            .persistent(false)
            .bind(principal.workspace_id)
            .bind(before)
            .bind(search)
            .bind(input.content_type_id)
            .bind(fetch_limit)
            .bind(input.archived)
            .fetch_all(&mut *connection)
            .await;
        tracing::debug!(
            pool_wait_ms,
            query_ms = query_started.elapsed().as_secs_f64() * 1_000.0,
            "item search database timing"
        );
        result?
    } else {
        let mut query = QueryBuilder::<Postgres>::new(
            "SELECT i.id, r.revision, i.created_at, r.created_at AS updated_at, r.title, r.tags, i.archived_at,
                    CASE WHEN r.content_type_id IS NOT NULL THEN
                      jsonb_build_object('id', r.content_type_id, 'version', r.content_type_version)
                    END AS content_type
             FROM items i
             JOIN item_revisions r ON (r.workspace_id, r.item_id, r.revision) =
                                      (i.workspace_id, i.id, i.current_revision)
             WHERE i.workspace_id = ",
        );
        query
            .push_bind(principal.workspace_id)
            .push(" AND i.id < ")
            .push_bind(before)
            .push(" AND (i.archived_at IS NOT NULL) = ")
            .push_bind(input.archived);
        if let Some(content_type_id) = input.content_type_id {
            query
                .push(" AND r.content_type_id = ")
                .push_bind(content_type_id);
        }
        query
            .push(" ORDER BY i.id DESC LIMIT ")
            .push_bind(fetch_limit)
            .build_query_as::<ItemSummary>()
            .fetch_all(pool)
            .await?
    };

    let has_more = items.len() > usize::from(limit);
    items.truncate(usize::from(limit));
    let next_cursor = if has_more {
        items.last().map(|item| item.id)
    } else {
        None
    };
    Ok(ItemPage { items, next_cursor })
}

pub(crate) async fn revise(
    pool: &PgPool,
    principal: Principal,
    id: ItemId,
    expected_revision: i32,
    input: ItemInput,
) -> Result<Item, Error> {
    principal.require_write()?;
    let input = input.validate()?;
    let revision = expected_revision
        .checked_add(1)
        .filter(|_| expected_revision >= INITIAL_REVISION)
        .ok_or(Error::Invalid("expected_revision is out of range"))?;
    let mut transaction = pool.begin().await?;
    let timestamps = sqlx::query_as(
        "UPDATE items SET current_revision = $4
         WHERE workspace_id = $1 AND id = $2 AND current_revision = $3
         RETURNING created_at, archived_at",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .bind(expected_revision)
    .bind(revision)
    .fetch_optional(&mut *transaction)
    .await?;

    let Some(timestamps) = timestamps else {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM items WHERE workspace_id = $1 AND id = $2)",
        )
        .bind(principal.workspace_id)
        .bind(id)
        .fetch_one(&mut *transaction)
        .await?;
        return Err(if exists {
            Error::Conflict("item was changed since the requested revision")
        } else {
            Error::NotFound
        });
    };

    let content_type = match input.content_type {
        TypeSelection::Set(version) => version,
        TypeSelection::Keep => {
            let previous: Option<Json<TypeVersion>> = sqlx::query_scalar(
                "SELECT CASE WHEN content_type_id IS NOT NULL THEN
                          jsonb_build_object('id', content_type_id, 'version', content_type_version)
                        END
                 FROM item_revisions WHERE workspace_id = $1 AND item_id = $2 AND revision = $3",
            )
            .bind(principal.workspace_id)
            .bind(id)
            .bind(expected_revision)
            .fetch_one(&mut *transaction)
            .await?;
            previous.map(|version| version.0)
        }
    };
    let item = insert_revision(
        &mut transaction,
        principal.workspace_id,
        id,
        revision,
        timestamps,
        input,
        content_type,
    )
    .await?;
    transaction.commit().await?;
    Ok(item)
}

#[derive(FromRow)]
struct ItemTimestamps {
    created_at: DateTime<Utc>,
    archived_at: Option<DateTime<Utc>>,
}

async fn insert_revision(
    transaction: &mut Transaction<'_, Postgres>,
    workspace_id: CmsId,
    id: ItemId,
    revision: i32,
    timestamps: ItemTimestamps,
    input: ItemInput,
    content_type: Option<TypeVersion>,
) -> Result<Item, Error> {
    let references = match content_type {
        Some(version) => {
            let Content::Json(Value::Object(ref fields)) = input.content else {
                return Err(Error::Invalid("typed items require a JSON object"));
            };
            content_types::validate_values(transaction, workspace_id, version, fields).await?
        }
        None => Vec::new(),
    };
    let updated_at = sqlx::query_scalar(
        "INSERT INTO item_revisions (workspace_id, item_id, revision, title, tags, content,
                                     search_document, content_type_id, content_type_version)
         VALUES ($1, $2, $3, $4, $5, $6,
                 to_tsvector('simple', $4 || ' ' || array_to_string($5, ' ')) ||
                 jsonb_to_tsvector('simple', $6::jsonb -> 'value', '[\"string\",\"key\",\"numeric\",\"boolean\"]'::jsonb),
                 $7, $8)
         RETURNING created_at",
    )
    .bind(workspace_id)
    .bind(id)
    .bind(revision)
    .bind(&input.title)
    .bind(&input.tags)
    .bind(Json(&input.content))
    .bind(content_type.map(|version| version.id))
    .bind(content_type.map(|version| version.version))
    .fetch_one(&mut **transaction)
    .await?;
    insert_references(transaction, workspace_id, id, revision, &references).await?;
    Ok(Item {
        id,
        revision,
        created_at: timestamps.created_at,
        updated_at,
        archived_at: timestamps.archived_at,
        title: input.title,
        content: input.content,
        content_type,
        tags: input.tags,
    })
}

async fn insert_references(
    transaction: &mut Transaction<'_, Postgres>,
    workspace_id: CmsId,
    id: ItemId,
    revision: i32,
    references: &[ItemReference],
) -> Result<(), Error> {
    if references.is_empty() {
        return Ok(());
    }
    let keys: Vec<_> = references
        .iter()
        .map(|reference| reference.field_key.as_str())
        .collect();
    let targets: Vec<_> = references
        .iter()
        .map(|reference| reference.target_id)
        .collect();
    sqlx::query(
        "INSERT INTO item_revision_references (workspace_id, item_id, revision, field_key, target_item_id)
         SELECT $1, $2, $3, field_key, target_item_id
         FROM unnest($4::text[], $5::uuid[]) AS reference(field_key, target_item_id)",
    )
    .bind(workspace_id)
    .bind(id)
    .bind(revision)
    .bind(&keys)
    .bind(&targets)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

impl ItemInput {
    fn validate(mut self) -> Result<Self, Error> {
        self.title = self.title.trim().to_owned();
        if !valid_label(&self.title, MAX_TITLE_CHARS) {
            return Err(Error::Invalid(
                "title must contain 1 to 200 characters and no NUL bytes",
            ));
        }
        if self.tags.len() > MAX_TAGS
            || self
                .tags
                .iter()
                .any(|tag| !valid_label(tag.trim(), MAX_TAG_CHARS))
        {
            return Err(Error::Invalid(
                "provide up to 32 tags of 1 to 80 characters without NUL bytes",
            ));
        }
        self.tags = self
            .tags
            .into_iter()
            .map(|tag| tag.trim().to_owned())
            .collect();
        let contains_nul = match &self.content {
            Content::Markdown(text) => text.contains('\0'),
            Content::Json(value) => json_contains_nul(value),
        };
        if contains_nul {
            return Err(Error::Invalid("item content cannot contain NUL bytes"));
        }
        if serde_json::to_vec(&self.content)?.len() > MAX_CONTENT_BYTES {
            return Err(Error::TooLarge);
        }
        Ok(self)
    }
}

fn valid_label(text: &str, max_chars: usize) -> bool {
    !text.is_empty() && text.chars().count() <= max_chars && !text.contains('\0')
}

fn json_contains_nul(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains('\0'),
        Value::Array(values) => values.iter().any(json_contains_nul),
        Value::Object(entries) => entries
            .iter()
            .any(|(key, value)| key.contains('\0') || json_contains_nul(value)),
        _ => false,
    }
}
