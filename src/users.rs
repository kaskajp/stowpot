use crate::{
    credentials::Principal,
    error::Error,
    ids::{CmsId, UserId},
    lifecycle,
    pagination::{Page, PageQuery, page_limit},
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_user_role", rename_all = "snake_case")]
pub(crate) enum Role {
    Admin,
    User,
}

#[derive(Clone, Copy, Deserialize, FromRow, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Permissions {
    pub(crate) edit_items: bool,
    pub(crate) manage_content_types: bool,
}

impl Permissions {
    const READ_ONLY: Self = Self {
        edit_items: false,
        manage_content_types: false,
    };
    const ALL: Self = Self {
        edit_items: true,
        manage_content_types: true,
    };
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewUser {
    name: String,
    role: Role,
    permissions: Option<Permissions>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UserAccess {
    active: bool,
    permissions: Permissions,
}

#[derive(FromRow, Serialize)]
pub(crate) struct User {
    pub(crate) id: UserId,
    name: String,
    pub(crate) role: Role,
    pub(crate) active: bool,
    #[sqlx(flatten)]
    permissions: Permissions,
}

pub(crate) async fn bootstrap_admin(
    transaction: &mut Transaction<'_, Postgres>,
    workspace_id: CmsId,
) -> Result<User, Error> {
    insert(
        &mut **transaction,
        workspace_id,
        "Administrator",
        Role::Admin,
        Permissions::ALL,
    )
    .await
}

pub(crate) async fn personal_user(
    transaction: &mut Transaction<'_, Postgres>,
    workspace_id: CmsId,
) -> Result<User, Error> {
    insert(
        &mut **transaction,
        workspace_id,
        "Owner",
        Role::User,
        Permissions::ALL,
    )
    .await
}

pub(crate) async fn create(
    pool: &PgPool,
    principal: Principal,
    input: NewUser,
) -> Result<User, Error> {
    principal.require_admin()?;
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 120 || name.contains('\0') {
        return Err(Error::Invalid(
            "user name must contain 1 to 120 characters and no NUL bytes",
        ));
    }
    let permissions = match (input.role, input.permissions) {
        (Role::Admin, None) => Permissions::ALL,
        (Role::Admin, Some(_)) => {
            return Err(Error::Invalid("administrator permissions are fixed"));
        }
        (Role::User, permissions) => permissions.unwrap_or(Permissions::READ_ONLY),
    };
    let mut transaction = pool.begin().await?;
    let user = insert(
        &mut *transaction,
        principal.workspace_id,
        name,
        input.role,
        permissions,
    )
    .await?;
    lifecycle::audit(
        &mut transaction,
        principal.workspace_id,
        Some(principal.user_id),
        "user_created",
        user.id.into(),
    )
    .await?;
    transaction.commit().await?;
    tracing::info!(actor_id = %principal.user_id, user_id = %user.id, "user created");
    Ok(user)
}

async fn insert<'e>(
    executor: impl sqlx::Executor<'e, Database = Postgres>,
    workspace_id: CmsId,
    name: &str,
    role: Role,
    permissions: Permissions,
) -> Result<User, Error> {
    Ok(sqlx::query_as(
        "INSERT INTO users (id, workspace_id, name, role, edit_items, manage_content_types)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id, name, role, active, edit_items, manage_content_types",
    )
    .bind(UserId::generate())
    .bind(workspace_id)
    .bind(name)
    .bind(role)
    .bind(permissions.edit_items)
    .bind(permissions.manage_content_types)
    .fetch_one(executor)
    .await?)
}

pub(crate) async fn get(
    pool: &PgPool,
    principal: Principal,
    user_id: UserId,
) -> Result<User, Error> {
    principal.require_admin()?;
    sqlx::query_as(
        "SELECT id, name, role, active, edit_items, manage_content_types
         FROM users WHERE workspace_id = $1 AND id = $2",
    )
    .bind(principal.workspace_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::UserNotFound)
}

pub(crate) async fn list(
    pool: &PgPool,
    principal: Principal,
    page: PageQuery<UserId>,
) -> Result<Page<User, UserId>, Error> {
    principal.require_admin()?;
    let limit = page_limit(page.limit)?;
    let users = sqlx::query_as(
        "SELECT id, name, role, active, edit_items, manage_content_types
         FROM users WHERE workspace_id = $1 AND id < $2 ORDER BY id DESC LIMIT $3",
    )
    .bind(principal.workspace_id)
    .bind(page.cursor.unwrap_or(Uuid::max().into()))
    .bind(i64::from(limit) + 1)
    .fetch_all(pool)
    .await?;
    Ok(Page::from_rows(users, limit, |user: &User| user.id))
}

pub(crate) async fn update_access(
    pool: &PgPool,
    principal: Principal,
    user_id: UserId,
    access: UserAccess,
) -> Result<User, Error> {
    principal.require_admin()?;
    let mut transaction = pool.begin().await?;
    let user: Option<User> = sqlx::query_as(
        "UPDATE users SET active = $3, edit_items = $4, manage_content_types = $5
         WHERE workspace_id = $1 AND id = $2 AND role = 'user'
         RETURNING id, name, role, active, edit_items, manage_content_types",
    )
    .bind(principal.workspace_id)
    .bind(user_id)
    .bind(access.active)
    .bind(access.permissions.edit_items)
    .bind(access.permissions.manage_content_types)
    .fetch_optional(&mut *transaction)
    .await?;
    if let Some(user) = user {
        lifecycle::audit(
            &mut transaction,
            principal.workspace_id,
            Some(principal.user_id),
            "user_access_updated",
            user_id.into(),
        )
        .await?;
        transaction.commit().await?;
        tracing::info!(
            actor_id = %principal.user_id,
            %user_id,
            active = access.active,
            edit_items = access.permissions.edit_items,
            manage_content_types = access.permissions.manage_content_types,
            "user access updated"
        );
        return Ok(user);
    }
    transaction.rollback().await?;
    get(pool, principal, user_id).await?;
    Err(Error::Conflict("administrator permissions are fixed"))
}
