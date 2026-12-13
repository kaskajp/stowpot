use crate::{
    credentials::Principal,
    error::Error,
    ids::{CmsId, UserId},
    users,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

pub(crate) const ACCESS_PREFIX: &str = "stowpot_session_";
const REFRESH_PREFIX: &str = "stowpot_refresh_";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Refresh {
    pub(crate) refresh_token: String,
}

#[derive(Serialize)]
pub(crate) struct Session {
    pub(crate) user_id: UserId,
    pub(crate) access_token: String,
    pub(crate) refresh_token: String,
    pub(crate) expires_at: DateTime<Utc>,
    pub(crate) refresh_until: DateTime<Utc>,
}

pub(crate) struct PersonalAccounts {
    pub(crate) issuer: &'static str,
    pub(crate) client_id: String,
    pub(crate) quota_bytes: Option<i64>,
}

impl PersonalAccounts {
    pub(crate) async fn sign_in(
        &self,
        pool: &PgPool,
        subject: &str,
        nonce: &str,
    ) -> Result<Session, Error> {
        let mut tx = pool.begin().await?;
        consume_nonce(&mut tx, nonce).await?;
        let user_id = self.account(&mut tx, subject).await?;
        sqlx::query(
            "DELETE FROM personal_sessions WHERE id IN (
                SELECT id FROM personal_sessions WHERE refresh_until <= now()
                ORDER BY refresh_until LIMIT 100 FOR UPDATE SKIP LOCKED
            )",
        )
        .execute(&mut *tx)
        .await?;
        let access_token = secret(ACCESS_PREFIX)?;
        let refresh_token = secret(REFRESH_PREFIX)?;
        let (expires_at, refresh_until) = sqlx::query_as(
            "INSERT INTO personal_sessions (id, user_id, access_digest, refresh_digest, expires_at, refresh_until)
             VALUES ($1, $2, $3, $4, now() + interval '15 minutes', now() + interval '30 days')
             RETURNING expires_at, refresh_until",
        )
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(digest(&access_token))
        .bind(digest(&refresh_token))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Session {
            user_id,
            access_token,
            refresh_token,
            expires_at,
            refresh_until,
        })
    }

    async fn account(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        subject: &str,
    ) -> Result<UserId, Error> {
        // Serialize first sign-ins before there is an account row to lock.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 1))")
            .bind(subject)
            .execute(&mut **tx)
            .await?;
        let existing: Option<(UserId, bool)> = sqlx::query_as(
            "SELECT a.user_id, u.active AND a.deletion_requested_at IS NULL
             FROM personal_accounts a JOIN users u ON (u.workspace_id,u.id) = (a.workspace_id,a.user_id)
             WHERE (a.issuer,a.client_id,a.subject) = ($1,$2,$3) FOR UPDATE OF a",
        )
        .bind(self.issuer)
        .bind(&self.client_id)
        .bind(subject)
        .fetch_optional(&mut **tx)
        .await?;
        match existing {
            Some((id, true)) => return Ok(id),
            Some((_, false)) => return Err(Error::Unauthenticated),
            None => {}
        }
        let workspace = CmsId::generate();
        sqlx::query("INSERT INTO workspaces (id, name, is_default) VALUES ($1, 'Personal', false)")
            .bind(workspace)
            .execute(&mut **tx)
            .await?;
        let user = users::personal_user(tx, workspace).await?;
        sqlx::query(
            "INSERT INTO personal_accounts (issuer, client_id, subject, workspace_id, user_id, quota_bytes)
             VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(self.issuer)
        .bind(&self.client_id)
        .bind(subject)
        .bind(workspace)
        .bind(user.id)
        .bind(self.quota_bytes)
        .execute(&mut **tx)
        .await?;
        Ok(user.id)
    }

    pub(crate) async fn authenticate(
        &self,
        pool: &PgPool,
        token: &str,
    ) -> Result<Principal, Error> {
        sqlx::query_as(
            "SELECT a.workspace_id, a.user_id, NULL::uuid AS token_id,
                    u.edit_items AS can_write, u.manage_content_types AS can_manage_types, false AS can_administer
             FROM personal_sessions s JOIN personal_accounts a ON a.user_id = s.user_id
             JOIN users u ON (u.workspace_id,u.id) = (a.workspace_id,a.user_id)
             WHERE s.access_digest = $1 AND (a.issuer,a.client_id) = ($2,$3) AND u.active
               AND s.expires_at > now() AND a.deletion_requested_at IS NULL",
        )
        .bind(digest(token))
        .bind(self.issuer)
        .bind(&self.client_id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::Unauthenticated)
    }

    pub(crate) async fn refresh(&self, pool: &PgPool, input: Refresh) -> Result<Session, Error> {
        let access_token = secret(ACCESS_PREFIX)?;
        let refresh_token = secret(REFRESH_PREFIX)?;
        let (user_id, expires_at, refresh_until) = sqlx::query_as(
            "UPDATE personal_sessions s SET access_digest = $1, refresh_digest = $2,
                 expires_at = LEAST(now() + interval '15 minutes', s.refresh_until)
             FROM personal_accounts a JOIN users u ON (u.workspace_id,u.id) = (a.workspace_id,a.user_id)
             WHERE s.user_id = a.user_id AND s.refresh_digest = $3 AND s.refresh_until > now()
               AND u.active AND a.deletion_requested_at IS NULL AND (a.issuer,a.client_id) = ($4,$5)
             RETURNING s.user_id, s.expires_at, s.refresh_until",
        )
        .bind(digest(&access_token))
        .bind(digest(&refresh_token))
        .bind(digest(&input.refresh_token))
        .bind(self.issuer)
        .bind(&self.client_id)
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

    pub(crate) async fn sign_out(&self, pool: &PgPool, input: Refresh) -> Result<(), Error> {
        sqlx::query(
            "DELETE FROM personal_sessions s USING personal_accounts a
             WHERE s.user_id = a.user_id AND s.refresh_digest = $1 AND (a.issuer,a.client_id) = ($2,$3)",
        )
        .bind(digest(&input.refresh_token))
        .bind(self.issuer)
        .bind(&self.client_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn subject(
        &self,
        pool: &PgPool,
        principal: Principal,
    ) -> Result<String, Error> {
        if principal.token_id.is_some() {
            return Err(Error::Forbidden("a personal session is required"));
        }
        let subject: String = sqlx::query_scalar(
            "SELECT subject FROM personal_accounts
             WHERE (workspace_id, user_id, issuer, client_id) = ($1,$2,$3,$4) AND deletion_requested_at IS NULL",
        )
        .bind(principal.workspace_id)
        .bind(principal.user_id)
        .bind(self.issuer)
        .bind(&self.client_id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::Forbidden("a personal session is required"))?;
        Ok(subject)
    }

    pub(crate) async fn request_deletion(
        &self,
        pool: &PgPool,
        principal: Principal,
        subject: &str,
    ) -> Result<(), Error> {
        let mut tx = pool.begin().await?;
        let requested = sqlx::query(
            "UPDATE personal_accounts SET deletion_requested_at = now()
             WHERE (workspace_id, user_id, issuer, client_id, subject) = ($1,$2,$3,$4,$5)
               AND deletion_requested_at IS NULL",
        )
        .bind(principal.workspace_id)
        .bind(principal.user_id)
        .bind(self.issuer)
        .bind(&self.client_id)
        .bind(subject)
        .execute(&mut *tx)
        .await?;
        if requested.rows_affected() != 1 {
            return Err(Error::Forbidden(
                "sign in again with the same personal account",
            ));
        }
        crate::households::depart(&mut tx, principal.user_id).await?;
        sqlx::query("UPDATE users SET active = false WHERE workspace_id = $1")
            .bind(principal.workspace_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM personal_sessions WHERE user_id = $1")
            .bind(principal.user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE assets SET public_id = NULL, trashed_at = now(), purge_at = now()
             WHERE workspace_id = $1",
        )
        .bind(principal.workspace_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn consume_nonce(tx: &mut Transaction<'_, Postgres>, nonce: &str) -> Result<(), Error> {
    sqlx::query(
        "DELETE FROM sign_in_nonces WHERE digest IN (
            SELECT digest FROM sign_in_nonces WHERE expires_at <= now()
            ORDER BY expires_at LIMIT 100 FOR UPDATE SKIP LOCKED
        )",
    )
    .execute(&mut **tx)
    .await?;
    let inserted = sqlx::query(
        "INSERT INTO sign_in_nonces (digest, expires_at) VALUES ($1, now() + interval '10 minutes')
         ON CONFLICT DO NOTHING",
    )
    .bind(digest(nonce))
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(Error::Unauthenticated);
    }
    Ok(())
}

pub(crate) fn digest(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

pub(crate) fn secret(prefix: &str) -> Result<String, Error> {
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|_| Error::Entropy)?;
    Ok(format!("{prefix}{}", hex::encode(random)))
}
