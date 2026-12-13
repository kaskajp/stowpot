use crate::{
    error::Error,
    ids::{CmsId, TokenId, UserId},
    users::{self, Role},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, Postgres, Transaction};

const TOKEN_PREFIX: &str = "stowpot_";
const TOKEN_BYTES: usize = 32;

#[derive(Clone, Copy, FromRow)]
pub(crate) struct Principal {
    pub(crate) workspace_id: CmsId,
    pub(crate) user_id: UserId,
    pub(crate) token_id: Option<TokenId>,
    pub(crate) can_write: bool,
    pub(crate) can_manage_types: bool,
    pub(crate) can_administer: bool,
}

impl Principal {
    pub(crate) fn require_write(self) -> Result<(), Error> {
        if self.can_write {
            return Ok(());
        }
        Err(Error::Forbidden("item editing is not allowed"))
    }

    pub(crate) fn require_manage_types(self) -> Result<(), Error> {
        if self.can_manage_types {
            return Ok(());
        }
        Err(Error::Forbidden("content type management is not allowed"))
    }

    pub(crate) fn require_admin(self) -> Result<(), Error> {
        if self.can_administer {
            return Ok(());
        }
        Err(Error::Forbidden("administrator credentials are required"))
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Read,
    Write,
    ManageTypes,
    WriteAndManageTypes,
    Admin,
}

#[derive(Serialize)]
pub struct IssuedToken {
    pub user_id: UserId,
    pub token_id: TokenId,
    pub token: String,
}

pub async fn bootstrap(pool: &PgPool, name: &str) -> anyhow::Result<IssuedToken> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 120 || name.contains('\0') {
        return Err(
            Error::Invalid("CMS name must contain 1 to 120 characters and no NUL bytes").into(),
        );
    }

    let mut transaction = pool.begin().await?;
    sqlx::query("INSERT INTO workspaces (id, name) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(CmsId::generate())
        .bind(name)
        .execute(&mut *transaction)
        .await?;
    let workspace_id: CmsId =
        sqlx::query_scalar("SELECT id FROM workspaces WHERE is_default FOR UPDATE")
            .fetch_one(&mut *transaction)
            .await?;
    let has_admin: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM users WHERE workspace_id = $1 AND role = 'admin')",
    )
    .bind(workspace_id)
    .fetch_one(&mut *transaction)
    .await?;
    if has_admin {
        return Err(Error::Conflict("this CMS already has an administrator").into());
    }
    let admin = users::bootstrap_admin(&mut transaction, workspace_id).await?;
    let issued = insert_token(&mut transaction, workspace_id, admin.id, Scope::Admin).await?;
    transaction.commit().await?;
    tracing::info!(user_id = %admin.id, token_id = %issued.token_id, "CMS administrator bootstrapped");
    Ok(issued)
}

pub async fn issue_token(
    pool: &PgPool,
    user_id: UserId,
    scope: Scope,
) -> anyhow::Result<IssuedToken> {
    let issued = issue(pool, user_id, scope, None).await?;
    tracing::info!(%user_id, token_id = %issued.token_id, "credential issued from host");
    Ok(issued)
}

pub(crate) async fn issue_for_user(
    pool: &PgPool,
    principal: Principal,
    user_id: UserId,
    scope: Scope,
) -> Result<IssuedToken, Error> {
    principal.require_admin()?;
    let issued = issue(pool, user_id, scope, Some(principal)).await?;
    tracing::info!(actor_id = %principal.user_id, %user_id, token_id = %issued.token_id, "credential issued");
    Ok(issued)
}

async fn issue(
    pool: &PgPool,
    user_id: UserId,
    scope: Scope,
    actor: Option<Principal>,
) -> Result<IssuedToken, Error> {
    let mut transaction = pool.begin().await?;
    let (workspace_id, role, active): (CmsId, Role, bool) = sqlx::query_as(
        "SELECT workspace_id, role, active FROM users
             WHERE id = $1 AND ($2::uuid IS NULL OR workspace_id = $2) FOR UPDATE",
    )
    .bind(user_id)
    .bind(actor.map(|p| p.workspace_id))
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Error::UserNotFound)?;
    if !active {
        return Err(Error::Conflict(
            "cannot issue a credential for a disabled user",
        ));
    }
    if scope == Scope::Admin && role != Role::Admin {
        return Err(Error::Invalid(
            "only administrators can receive an admin credential",
        ));
    }
    let issued = insert_token(&mut transaction, workspace_id, user_id, scope).await?;
    crate::lifecycle::audit(
        &mut transaction,
        workspace_id,
        actor.map(|p| p.user_id),
        "credential_issued",
        issued.token_id.into(),
    )
    .await?;
    transaction.commit().await?;
    Ok(issued)
}

pub async fn revoke_token(pool: &PgPool, token_id: TokenId) -> anyhow::Result<bool> {
    let revoked = revoke(pool, token_id, None).await?;
    if revoked {
        tracing::info!(%token_id, "credential revoked from host");
    }
    Ok(revoked)
}

pub(crate) async fn revoke_as_admin(
    pool: &PgPool,
    principal: Principal,
    token_id: TokenId,
) -> Result<(), Error> {
    principal.require_admin()?;
    if !revoke(pool, token_id, Some(principal)).await? {
        return Err(Error::TokenNotFound);
    }
    tracing::info!(actor_id = %principal.user_id, %token_id, "credential revoked");
    Ok(())
}

async fn revoke(pool: &PgPool, token_id: TokenId, actor: Option<Principal>) -> Result<bool, Error> {
    let mut transaction = pool.begin().await?;
    let workspace: Option<CmsId> = sqlx::query_scalar(
        "UPDATE api_tokens SET revoked_at = now()
         WHERE id = $1 AND revoked_at IS NULL AND ($2::uuid IS NULL OR workspace_id = $2)
         RETURNING workspace_id",
    )
    .bind(token_id)
    .bind(actor.map(|p| p.workspace_id))
    .fetch_optional(&mut *transaction)
    .await?;
    if let Some(workspace) = workspace {
        crate::lifecycle::audit(
            &mut transaction,
            workspace,
            actor.map(|p| p.user_id),
            "credential_revoked",
            token_id.into(),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(workspace.is_some())
}

async fn insert_token(
    transaction: &mut Transaction<'_, Postgres>,
    workspace_id: CmsId,
    user_id: UserId,
    scope: Scope,
) -> Result<IssuedToken, Error> {
    let mut entropy = [0; TOKEN_BYTES];
    getrandom::fill(&mut entropy).map_err(|_| Error::Entropy)?;
    let token = format!("{TOKEN_PREFIX}{}", hex::encode(entropy));
    let token_id = TokenId::generate();
    sqlx::query(
        "INSERT INTO api_tokens
            (id, workspace_id, user_id, digest, can_write, can_manage_types, can_administer)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(token_id)
    .bind(workspace_id)
    .bind(user_id)
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .bind(matches!(
        scope,
        Scope::Write | Scope::WriteAndManageTypes | Scope::Admin
    ))
    .bind(matches!(
        scope,
        Scope::ManageTypes | Scope::WriteAndManageTypes | Scope::Admin
    ))
    .bind(scope == Scope::Admin)
    .execute(&mut **transaction)
    .await?;
    Ok(IssuedToken {
        user_id,
        token_id,
        token,
    })
}

pub(crate) async fn authenticate(pool: &PgPool, header: Option<&str>) -> Result<Principal, Error> {
    let (scheme, token) = header
        .and_then(|header| header.split_once(' '))
        .ok_or(Error::Unauthenticated)?;
    let secret = token
        .strip_prefix(TOKEN_PREFIX)
        .ok_or(Error::Unauthenticated)?;
    if !scheme.eq_ignore_ascii_case("bearer")
        || secret.len() != TOKEN_BYTES * 2
        || !secret.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(Error::Unauthenticated);
    }

    sqlx::query_as(
        "SELECT t.workspace_id, u.id AS user_id, t.id AS token_id,
                (t.can_write AND u.edit_items) AS can_write,
                (t.can_manage_types AND u.manage_content_types) AS can_manage_types,
                (t.can_administer AND u.role = 'admin') AS can_administer
         FROM api_tokens t
         JOIN users u ON (u.workspace_id, u.id) = (t.workspace_id, t.user_id)
         WHERE t.digest = $1 AND t.revoked_at IS NULL AND u.active",
    )
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Unauthenticated)
}
