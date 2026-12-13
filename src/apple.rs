use crate::{
    credentials::Principal,
    error::Error,
    oauth::{JwtVerifier, valid_subject},
    personal::{PersonalAccounts, Session},
};
use anyhow::{Context, ensure};
use chrono::Utc;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::sync::Arc;

const ISSUER: &str = "https://appleid.apple.com";
const JWKS: &str = "https://appleid.apple.com/auth/keys";

#[derive(Clone)]
pub struct AppleSignIn(Arc<Provider>);

struct Provider {
    accounts: PersonalAccounts,
    verifier: JwtVerifier,
    client_secret: String,
    auth_url: reqwest::Url,
}

#[derive(Deserialize)]
struct Identity {
    sub: String,
    nonce: String,
    iat: i64,
    exp: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignIn {
    identity_token: String,
    raw_nonce: String,
}

impl AppleSignIn {
    pub fn from_env(public_url: Option<&reqwest::Url>) -> anyhow::Result<Option<Self>> {
        let client_id = match std::env::var("STOWPOT_APPLE_CLIENT_ID") {
            Ok(id) if !id.is_empty() => id,
            Ok(_) | Err(std::env::VarError::NotPresent) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            public_url.is_some_and(|url| url.scheme() == "https"),
            "Apple sign-in requires an HTTPS STOWPOT_PUBLIC_URL"
        );
        ensure!(valid_subject(&client_id), "invalid STOWPOT_APPLE_CLIENT_ID");
        let quota_bytes = match std::env::var("STOWPOT_PERSONAL_QUOTA_BYTES") {
            Ok(limit) if !limit.is_empty() => {
                Some(limit.parse::<i64>().context("invalid personal quota")?)
            }
            Ok(_) | Err(std::env::VarError::NotPresent) => None,
            Err(error) => return Err(error.into()),
        };
        ensure!(
            quota_bytes.is_none_or(|n| n > 0),
            "personal quota must be positive"
        );
        let client_secret = std::env::var("STOWPOT_APPLE_CLIENT_SECRET")
            .context("Apple account deletion requires STOWPOT_APPLE_CLIENT_SECRET")?;
        ensure!(
            !client_secret.trim().is_empty(),
            "Apple account deletion requires STOWPOT_APPLE_CLIENT_SECRET"
        );
        Ok(Some(Self(Arc::new(Provider {
            client_secret,
            auth_url: "https://appleid.apple.com/auth/".parse()?,
            accounts: PersonalAccounts {
                issuer: ISSUER,
                client_id,
                quota_bytes,
            },
            verifier: JwtVerifier::new(JWKS.parse()?)?,
        }))))
    }

    async fn identity(&self, input: SignIn) -> Result<Identity, Error> {
        if input.raw_nonce.len() != 64 || !input.raw_nonce.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::Unauthenticated);
        }
        let identity: Identity = self
            .0
            .verifier
            .verify(&input.identity_token, ISSUER, &self.accounts().client_id)
            .await?;
        let now = Utc::now().timestamp();
        if !valid_subject(&identity.sub)
            || identity.nonce != hex::encode(Sha256::digest(input.raw_nonce.as_bytes()))
            || identity.exp <= now
            || !(now - 300..=now + 5).contains(&identity.iat)
        {
            return Err(Error::Unauthenticated);
        }
        Ok(identity)
    }

    pub(crate) fn accounts(&self) -> &PersonalAccounts {
        &self.0.accounts
    }

    pub(crate) async fn sign_in(&self, pool: &PgPool, input: SignIn) -> Result<Session, Error> {
        let identity = self.identity(input).await?;
        self.accounts()
            .sign_in(pool, &identity.sub, &identity.nonce)
            .await
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteAccount {
    authorization_code: String,
}

#[derive(Deserialize)]
struct AppleTokens {
    refresh_token: String,
    id_token: String,
}

#[derive(Deserialize)]
struct Subject {
    sub: String,
}

impl AppleSignIn {
    async fn apple_request(
        &self,
        path: &str,
        fields: &[(&str, &str)],
    ) -> Result<reqwest::Response, Error> {
        let url = self
            .0
            .auth_url
            .join(path)
            .map_err(|_| Error::IdentityProviderUnavailable)?;
        let mut form = vec![
            ("client_id", self.accounts().client_id.as_str()),
            ("client_secret", self.0.client_secret.as_str()),
        ];
        form.extend_from_slice(fields);
        self.0
            .verifier
            .client()
            .post(url)
            .form(&form)
            .send()
            .await
            .map_err(|_| Error::IdentityProviderUnavailable)
    }

    async fn revoke_grant(&self, code: &str, expected_subject: &str) -> Result<(), Error> {
        let response = self
            .apple_request(
                "token",
                &[("grant_type", "authorization_code"), ("code", code)],
            )
            .await?;
        if response.status() == reqwest::StatusCode::BAD_REQUEST {
            let body = response
                .json::<serde_json::Value>()
                .await
                .map_err(|_| Error::IdentityProviderUnavailable)?;
            return match body["error"].as_str() {
                Some("invalid_grant") => Err(Error::Unauthenticated),
                _ => Err(Error::IdentityProviderUnavailable),
            };
        }
        if response.status() != reqwest::StatusCode::OK {
            return Err(Error::IdentityProviderUnavailable);
        }
        let tokens: AppleTokens = response
            .json()
            .await
            .map_err(|_| Error::IdentityProviderUnavailable)?;
        let subject: Subject = self
            .0
            .verifier
            .verify(&tokens.id_token, ISSUER, &self.accounts().client_id)
            .await?;
        if subject.sub != expected_subject {
            return Err(Error::Forbidden(
                "sign in again with the same personal account",
            ));
        }
        let response = self
            .apple_request(
                "revoke",
                &[
                    ("token_type_hint", "refresh_token"),
                    ("token", &tokens.refresh_token),
                ],
            )
            .await?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(Error::IdentityProviderUnavailable);
        }
        Ok(())
    }

    pub(crate) async fn delete_account(
        &self,
        pool: &PgPool,
        principal: Principal,
        input: DeleteAccount,
    ) -> Result<(), Error> {
        let subject = self.accounts().subject(pool, principal).await?;
        crate::households::check_departure(pool, principal).await?;
        self.revoke_grant(&input.authorization_code, &subject)
            .await?;
        self.accounts()
            .request_deletion(pool, principal, &subject)
            .await
    }
}

#[cfg(test)]
mod tests;
