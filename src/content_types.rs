use crate::{
    credentials::Principal,
    error::Error,
    ids::{CmsId, ContentTypeId, ItemId},
    lifecycle,
    pagination::{Page, PageQuery, page_limit},
};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::{FromRow, PgPool, Postgres, Transaction, types::Json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const MAX_FIELDS: usize = 64;
const MAX_CHOICES: usize = 100;

#[derive(Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case")]
enum FieldType {
    Text,
    Number,
    Boolean,
    Choice,
    Reference,
}

#[derive(Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Field {
    key: String,
    #[serde(rename = "type")]
    kind: FieldType,
    #[serde(default)]
    required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    choices: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TypeInput {
    name: String,
    fields: Vec<Field>,
}

#[derive(Clone, Copy, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TypeVersion {
    pub(crate) id: ContentTypeId,
    pub(crate) version: i32,
}

pub(crate) struct ItemReference {
    pub(crate) field_key: String,
    pub(crate) target_id: ItemId,
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct ContentType {
    pub(crate) id: ContentTypeId,
    name: String,
    version: i32,
    #[sqlx(json)]
    fields: Vec<Field>,
    created_at: DateTime<Utc>,
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct TypeSummary {
    id: ContentTypeId,
    name: String,
    version: i32,
    created_at: DateTime<Utc>,
}

pub(crate) async fn create(
    pool: &PgPool,
    principal: Principal,
    input: TypeInput,
) -> Result<ContentType, Error> {
    principal.require_manage_types()?;
    let input = input.validate()?;
    let id = ContentTypeId::generate();
    let mut transaction = pool.begin().await?;
    let created_at = sqlx::query_scalar(
        "INSERT INTO content_types (workspace_id, id, name)
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING
         RETURNING created_at",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .bind(&input.name)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Error::Conflict(
        "a content type with that name already exists",
    ))?;
    let version = TypeVersion { id, version: 1 };
    let content_type = insert_version(
        &mut transaction,
        principal.workspace_id,
        version,
        created_at,
        input,
    )
    .await?;
    lifecycle::audit(
        &mut transaction,
        principal.workspace_id,
        Some(principal.user_id),
        "content_type_created",
        id.into(),
    )
    .await?;
    transaction.commit().await?;
    tracing::info!(
        actor_id = %principal.user_id,
        content_type_id = %content_type.id,
        "content type created"
    );
    Ok(content_type)
}

pub(crate) async fn get(
    pool: &PgPool,
    principal: Principal,
    id: ContentTypeId,
    version: Option<i32>,
) -> Result<ContentType, Error> {
    validate_version(version)?;
    sqlx::query_as(
        "SELECT t.id, v.name, v.version, v.fields, t.created_at
         FROM content_types t
         JOIN content_type_versions v
           ON (v.workspace_id, v.content_type_id, v.version) =
              (t.workspace_id, t.id, COALESCE($3, t.version))
         WHERE t.workspace_id = $1 AND t.id = $2",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .bind(version)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::TypeNotFound)
}

pub(crate) async fn revise(
    pool: &PgPool,
    principal: Principal,
    id: ContentTypeId,
    expected_version: i32,
    input: TypeInput,
) -> Result<ContentType, Error> {
    principal.require_manage_types()?;
    let input = input.validate()?;
    validate_version(Some(expected_version))?;
    let next = expected_version
        .checked_add(1)
        .ok_or(Error::Invalid("expected_version is out of range"))?;
    let mut transaction = pool.begin().await?;
    let created_at = sqlx::query_scalar(
        "UPDATE content_types SET version = $4, name = $5
         WHERE workspace_id = $1 AND id = $2 AND version = $3
         RETURNING created_at",
    )
    .bind(principal.workspace_id)
    .bind(id)
    .bind(expected_version)
    .bind(next)
    .bind(&input.name)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| {
        if error
            .as_database_error()
            .is_some_and(|error| error.is_unique_violation())
        {
            return Error::Conflict("a content type with that name already exists");
        }
        error.into()
    })?;
    let Some(created_at) = created_at else {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM content_types WHERE workspace_id = $1 AND id = $2)",
        )
        .bind(principal.workspace_id)
        .bind(id)
        .fetch_one(&mut *transaction)
        .await?;
        return Err(if exists {
            Error::Conflict("content type was changed since the requested version")
        } else {
            Error::TypeNotFound
        });
    };
    let version = TypeVersion { id, version: next };
    let content_type = insert_version(
        &mut transaction,
        principal.workspace_id,
        version,
        created_at,
        input,
    )
    .await?;
    lifecycle::audit(
        &mut transaction,
        principal.workspace_id,
        Some(principal.user_id),
        "content_type_revised",
        id.into(),
    )
    .await?;
    transaction.commit().await?;
    tracing::info!(
        actor_id = %principal.user_id,
        content_type_id = %id,
        version = next,
        "content type revised"
    );
    Ok(content_type)
}

async fn insert_version(
    transaction: &mut Transaction<'_, Postgres>,
    cms_id: CmsId,
    version: TypeVersion,
    created_at: DateTime<Utc>,
    input: TypeInput,
) -> Result<ContentType, Error> {
    sqlx::query(
        "INSERT INTO content_type_versions (workspace_id, content_type_id, version, name, fields)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(cms_id)
    .bind(version.id)
    .bind(version.version)
    .bind(&input.name)
    .bind(Json(&input.fields))
    .execute(&mut **transaction)
    .await?;
    Ok(ContentType {
        id: version.id,
        name: input.name,
        version: version.version,
        fields: input.fields,
        created_at,
    })
}

pub(crate) async fn list(
    pool: &PgPool,
    principal: Principal,
    page: PageQuery<ContentTypeId>,
) -> Result<Page<TypeSummary, ContentTypeId>, Error> {
    let limit = page_limit(page.limit)?;
    let types = sqlx::query_as(
        "SELECT id, name, version, created_at FROM content_types
         WHERE workspace_id = $1 AND id < $2 ORDER BY id DESC LIMIT $3",
    )
    .bind(principal.workspace_id)
    .bind(page.cursor.unwrap_or(Uuid::max().into()))
    .bind(i64::from(limit) + 1)
    .fetch_all(pool)
    .await?;
    Ok(Page::from_rows(
        types,
        limit,
        |content_type: &TypeSummary| content_type.id,
    ))
}

fn validate_fields(fields: &[Field]) -> Result<(), Error> {
    if fields.len() > MAX_FIELDS {
        return Err(Error::Invalid("a content type may have up to 64 fields"));
    }
    let mut keys = HashSet::with_capacity(fields.len());
    for field in fields {
        let mut bytes = field.key.bytes();
        if field.key.len() > 64
            || !bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
            || !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(Error::Invalid(
                "field keys must be identifiers of 1 to 64 ASCII characters",
            ));
        }
        if !keys.insert(field.key.as_str()) {
            return Err(Error::Invalid("field keys must be unique"));
        }
        validate_choices(field)?;
    }
    Ok(())
}

fn validate_choices(field: &Field) -> Result<(), Error> {
    if !matches!(field.kind, FieldType::Choice) {
        return if field.choices.is_empty() {
            Ok(())
        } else {
            Err(Error::Invalid("only choice fields can define choices"))
        };
    }
    if field.choices.is_empty() || field.choices.len() > MAX_CHOICES {
        return Err(Error::Invalid(
            "choice fields must contain between 1 and 100 choices",
        ));
    }
    let mut seen = HashSet::with_capacity(field.choices.len());
    if field.choices.iter().any(|choice| {
        choice.trim().is_empty()
            || choice.chars().count() > 120
            || choice.contains('\0')
            || !seen.insert(choice.as_str())
    }) {
        return Err(Error::Invalid(
            "choices must be unique, non-empty, and at most 120 characters",
        ));
    }
    Ok(())
}

pub(crate) async fn validate_values(
    transaction: &mut Transaction<'_, Postgres>,
    cms_id: CmsId,
    version: TypeVersion,
    values: &Map<String, Value>,
) -> Result<Vec<ItemReference>, Error> {
    validate_version(Some(version.version))?;
    let Json(fields): Json<Vec<Field>> = sqlx::query_scalar(
        "SELECT fields FROM content_type_versions
         WHERE workspace_id = $1 AND content_type_id = $2 AND version = $3",
    )
    .bind(cms_id)
    .bind(version.id)
    .bind(version.version)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(Error::TypeNotFound)?;
    let by_key: HashMap<_, _> = fields
        .iter()
        .map(|field| (field.key.as_str(), field))
        .collect();
    for field in &fields {
        if field.required && !values.contains_key(&field.key) {
            return Err(field_error(&field.key, "is required"));
        }
    }

    let mut references = Vec::new();
    for (key, value) in values {
        let field = by_key
            .get(key.as_str())
            .ok_or_else(|| field_error(key, "is not defined by this schema"))?;
        if let Some(target_id) = field.validate_value(value)? {
            references.push(ItemReference {
                field_key: key.clone(),
                target_id,
            });
        }
    }
    if references.is_empty() {
        return Ok(references);
    }

    let targets: Vec<_> = references
        .iter()
        .map(|reference| reference.target_id)
        .collect();
    let found: Vec<ItemId> =
        sqlx::query_scalar("SELECT id FROM items WHERE workspace_id = $1 AND id = ANY($2)")
            .bind(cms_id)
            .bind(&targets)
            .fetch_all(&mut **transaction)
            .await?;
    let found: HashSet<_> = found.into_iter().collect();
    if let Some(missing) = references
        .iter()
        .find(|reference| !found.contains(&reference.target_id))
    {
        return Err(field_error(
            &missing.field_key,
            "must reference an existing item",
        ));
    }
    Ok(references)
}

impl Field {
    fn validate_value(&self, value: &Value) -> Result<Option<ItemId>, Error> {
        match self.kind {
            FieldType::Text if value.is_string() => Ok(None),
            FieldType::Number if value.is_number() => Ok(None),
            FieldType::Boolean if value.is_boolean() => Ok(None),
            FieldType::Choice
                if value
                    .as_str()
                    .is_some_and(|value| self.choices.iter().any(|choice| choice == value)) =>
            {
                Ok(None)
            }
            FieldType::Reference => value
                .as_str()
                .and_then(|value| value.parse::<ItemId>().ok())
                .map(Some)
                .ok_or_else(|| field_error(&self.key, "must be an item UUID")),
            FieldType::Text => Err(field_error(&self.key, "must be text")),
            FieldType::Number => Err(field_error(&self.key, "must be a number")),
            FieldType::Boolean => Err(field_error(&self.key, "must be a boolean")),
            FieldType::Choice => Err(field_error(&self.key, "must be one of the allowed choices")),
        }
    }
}

fn field_error(field: &str, reason: &'static str) -> Error {
    Error::InvalidField {
        field: field.to_owned(),
        reason,
    }
}

fn validate_version(version: Option<i32>) -> Result<(), Error> {
    if version.is_some_and(|version| version <= 0) {
        return Err(Error::Invalid("schema version must be positive"));
    }
    Ok(())
}

impl TypeInput {
    fn validate(mut self) -> Result<Self, Error> {
        self.name = self.name.trim().to_owned();
        if self.name.is_empty() || self.name.chars().count() > 120 || self.name.contains('\0') {
            return Err(Error::Invalid(
                "type name must contain 1 to 120 characters and no NUL bytes",
            ));
        }
        validate_fields(&self.fields)?;
        Ok(self)
    }
}
