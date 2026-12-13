use crate::{
    credentials::Principal,
    error::Error,
    ids::{CmsId, OAuthInvitationId, UserId},
    lifecycle,
};
use anyhow::{Context, ensure};
use axum::http::HeaderValue;
use chrono::{DateTime, Utc};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{JwkSet, KeyAlgorithm, KeyOperations, PublicKeyUse},
};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const READ: &str = "stowpot.read";
const WRITE: &str = "stowpot.write";
const MANAGE_TYPES: &str = "stowpot.manage_types";
const JWKS_REFRESH: Duration = Duration::from_secs(300);
const KEY_RETRY: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct OAuth(Arc<Provider>);

struct Provider {
    issuer: String,
    resource: String,
    challenge: HeaderValue,
    verifier: JwtVerifier,
}

pub(crate) struct JwtVerifier {
    jwks_url: Url,
    client: Client,
    keys: Mutex<Option<CachedKeys>>,
}

struct CachedKeys {
    set: JwkSet,
    fetched_at: Instant,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    scope: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Metadata<'a> {
    resource: &'a str,
    authorization_servers: [&'a str; 1],
    scopes_supported: [&'static str; 3],
    bearer_methods_supported: [&'static str; 1],
}

impl OAuth {
    pub fn from_env(public_url: Option<&Url>) -> anyhow::Result<Option<Self>> {
        let issuer = match std::env::var("STOWPOT_OAUTH_ISSUER") {
            Ok(issuer) if !issuer.is_empty() => issuer,
            Ok(_) | Err(std::env::VarError::NotPresent) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let public_url = public_url.context("OAuth requires STOWPOT_PUBLIC_URL")?;
        let jwks_url = std::env::var("STOWPOT_OAUTH_JWKS_URL")
            .context("OAuth requires STOWPOT_OAUTH_JWKS_URL")?;
        Self::new(issuer, public_url.as_str(), &jwks_url).map(Some)
    }

    pub fn new(issuer: String, public_url: &str, jwks_url: &str) -> anyhow::Result<Self> {
        checked_url(&issuer, false)?;
        let base = checked_url(public_url, false)?;
        let jwks_url = checked_url(jwks_url, true)?;
        let base = base.as_str().trim_end_matches('/');
        let resource = format!("{base}/mcp");
        let challenge = HeaderValue::from_str(&format!(
            "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\""
        ))?;
        Ok(Self(Arc::new(Provider {
            issuer,
            resource,
            verifier: JwtVerifier::new(jwks_url)?,
            challenge,
        })))
    }

    pub(crate) fn issuer(&self) -> &str {
        &self.0.issuer
    }

    pub(crate) fn challenge(&self) -> HeaderValue {
        self.0.challenge.clone()
    }

    pub(crate) fn metadata(&self) -> Metadata<'_> {
        Metadata {
            resource: &self.0.resource,
            authorization_servers: [&self.0.issuer],
            scopes_supported: [READ, WRITE, MANAGE_TYPES],
            bearer_methods_supported: ["header"],
        }
    }

    async fn claims(&self, authorization: Option<&str>) -> Result<Claims, Error> {
        let (scheme, token) = authorization
            .and_then(|value| value.split_once(' '))
            .ok_or(Error::Unauthenticated)?;
        if !scheme.eq_ignore_ascii_case("bearer") || token.len() > 16 * 1024 {
            return Err(Error::Unauthenticated);
        }
        let claims: Claims = self
            .0
            .verifier
            .verify(token, &self.0.issuer, &self.0.resource)
            .await?;
        if !valid_subject(&claims.sub) || !claims.has_scope(READ) {
            return Err(Error::Unauthenticated);
        }
        Ok(claims)
    }

    pub(crate) async fn authenticate(
        &self,
        pool: &PgPool,
        header: Option<&str>,
    ) -> Result<Principal, Error> {
        let claims = self.claims(header).await?;
        let (workspace_id, user_id, edit, manage): (CmsId, UserId, bool, bool) = sqlx::query_as(
            "SELECT workspace_id, id, edit_items, manage_content_types FROM users WHERE oauth_issuer = $1 AND oauth_subject = $2 AND active",
        ).bind(self.issuer()).bind(&claims.sub).fetch_optional(pool).await?.ok_or(Error::Unauthenticated)?;
        Ok(Principal {
            workspace_id,
            user_id,
            token_id: None,
            can_write: edit && claims.has_scope(WRITE),
            can_manage_types: manage && claims.has_scope(MANAGE_TYPES),
            can_administer: false,
        })
    }

    pub(crate) async fn redeem(
        &self,
        pool: &PgPool,
        header: Option<&str>,
        code: &str,
    ) -> Result<(), Error> {
        let claims = self.claims(header).await?;
        if code.len() != 64 || !code.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::Invalid("invalid invitation code"));
        }
        let mut transaction = pool.begin().await?;
        let (workspace_id, user_id): (CmsId, UserId) = sqlx::query_as(
            "UPDATE oauth_invitations SET redeemed_at = now()
             WHERE digest = $1 AND subject = $2 AND issuer = $3 AND expires_at > now() AND redeemed_at IS NULL
             RETURNING workspace_id, user_id",
        )
        .bind(Sha256::digest(code.as_bytes()).to_vec())
        .bind(&claims.sub)
        .bind(self.issuer())
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(Error::Conflict(
            "invitation is expired, used, or belongs to a different identity",
        ))?;
        let result = sqlx::query(
            "UPDATE users SET oauth_subject = $3, oauth_issuer = $4 WHERE (workspace_id, id) = ($1, $2)
             AND active AND (oauth_subject IS NULL OR (oauth_subject, oauth_issuer) = ($3, $4))",
        )
        .bind(workspace_id)
        .bind(user_id)
        .bind(&claims.sub)
        .bind(self.issuer())
        .execute(&mut *transaction)
        .await
        .map_err(|error| {
            if error
                .as_database_error()
                .is_some_and(|error| error.is_unique_violation())
            {
                Error::Conflict("that identity is already linked")
            } else {
                Error::Database(error)
            }
        })?;
        if result.rows_affected() != 1 {
            return Err(Error::Conflict(
                "the account is disabled or linked to another identity",
            ));
        }
        lifecycle::audit(
            &mut transaction,
            workspace_id,
            Some(user_id),
            "oauth_identity_linked",
            user_id.into(),
        )
        .await?;
        transaction.commit().await?;
        Ok(())
    }
}

impl Claims {
    fn has_scope(&self, expected: &str) -> bool {
        self.scope
            .as_deref()
            .unwrap_or_default()
            .split_ascii_whitespace()
            .any(|scope| scope == expected)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InvitationInput {
    pub(crate) subject: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RedeemInput {
    pub(crate) code: String,
}

#[derive(Serialize)]
pub(crate) struct Invitation {
    id: OAuthInvitationId,
    code: String,
    expires_at: DateTime<Utc>,
}

pub(crate) async fn invite(
    pool: &PgPool,
    principal: Principal,
    user: UserId,
    subject: &str,
    issuer: &str,
) -> Result<Invitation, Error> {
    principal.require_admin()?;
    if !valid_subject(subject) {
        return Err(Error::Invalid(
            "issuer subject must be 1 to 255 printable bytes",
        ));
    }
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|_| Error::Entropy)?;
    let code = hex::encode(random);
    let id = OAuthInvitationId::generate();
    let mut transaction = pool.begin().await?;
    let expires_at = sqlx::query_scalar(
        "INSERT INTO oauth_invitations (workspace_id, id, user_id, subject, digest, issuer, expires_at)
         SELECT workspace_id, $3, id, $4, $5, $6, now() + interval '30 minutes'
         FROM users WHERE (workspace_id, id) = ($1,$2) AND active AND oauth_subject IS NULL
         RETURNING expires_at",
    )
    .bind(principal.workspace_id)
    .bind(user)
    .bind(id)
    .bind(subject)
    .bind(Sha256::digest(code.as_bytes()).to_vec())
    .bind(issuer)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Error::Conflict("an active, unlinked user is required"))?;
    lifecycle::audit(
        &mut transaction,
        principal.workspace_id,
        Some(principal.user_id),
        "oauth_invitation_issued",
        user.into(),
    )
    .await?;
    transaction.commit().await?;
    Ok(Invitation {
        id,
        code,
        expires_at,
    })
}

pub(crate) fn valid_subject(subject: &str) -> bool {
    !subject.is_empty()
        && subject.len() <= 255
        && subject.bytes().all(|byte| byte.is_ascii_graphic())
}

fn checked_url(value: &str, allow_loopback_http: bool) -> anyhow::Result<Url> {
    let url = Url::parse(value)?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    ensure!(
        url.has_host()
            && (url.scheme() == "https"
                || (allow_loopback_http && loopback && url.scheme() == "http"))
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "OAuth URLs require HTTPS and must omit credentials, queries and fragments"
    );
    Ok(url)
}

impl JwtVerifier {
    pub(crate) fn new(jwks_url: Url) -> anyhow::Result<Self> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            client,
            jwks_url,
            keys: Mutex::new(None),
        })
    }

    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    pub(crate) async fn verify<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        issuer: &str,
        audience: &str,
    ) -> Result<T, Error> {
        let header = decode_header(token).map_err(|_| Error::Unauthenticated)?;
        let kid = header
            .kid
            .as_deref()
            .filter(|kid| !kid.is_empty() && kid.len() <= 255)
            .ok_or(Error::Unauthenticated)?;
        if header.alg != Algorithm::RS256 {
            return Err(Error::Unauthenticated);
        }
        let key = self.key(kid).await?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.leeway = 5;
        validation.validate_nbf = true;
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.set_issuer(&[issuer]);
        validation.set_audience(&[audience]);
        let claims = decode::<T>(token, &key, &validation)
            .map_err(|_| Error::Unauthenticated)?
            .claims;
        Ok(claims)
    }

    async fn key(&self, kid: &str) -> Result<DecodingKey, Error> {
        let mut keys = self.keys.lock().await;
        let refresh = keys.as_ref().is_none_or(|keys| {
            let age = keys.fetched_at.elapsed();
            age >= JWKS_REFRESH || (age >= KEY_RETRY && keys.set.find(kid).is_none())
        });
        if refresh {
            let response = self
                .client
                .get(self.jwks_url.clone())
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|_| Error::IdentityProviderUnavailable)?;
            let set: JwkSet = response
                .json()
                .await
                .map_err(|_| Error::IdentityProviderUnavailable)?;
            *keys = Some(CachedKeys {
                set,
                fetched_at: Instant::now(),
            });
        }
        let jwk = keys
            .as_ref()
            .and_then(|keys| keys.set.find(kid))
            .ok_or(Error::Unauthenticated)?;
        if jwk
            .common
            .public_key_use
            .as_ref()
            .is_some_and(|usage| *usage != PublicKeyUse::Signature)
            || jwk
                .common
                .key_algorithm
                .is_some_and(|algorithm| algorithm != KeyAlgorithm::RS256)
            || jwk
                .common
                .key_operations
                .as_ref()
                .is_some_and(|operations| !operations.contains(&KeyOperations::Verify))
            || !matches!(
                jwk.algorithm,
                jsonwebtoken::jwk::AlgorithmParameters::RSA(_)
            )
        {
            return Err(Error::Unauthenticated);
        }
        DecodingKey::from_jwk(jwk).map_err(|_| Error::Unauthenticated)
    }
}
