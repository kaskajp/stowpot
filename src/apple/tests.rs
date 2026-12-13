#[path = "../../tests/fixtures/identity.rs"]
mod identity;

use super::*;
use crate::{connect_database, lifecycle, router_with_sign_in, storage::Storage};
use identity::{TestIssuer, isolated_database};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const CLIENT_ID: &str = "com.example.mobile";

fn random_nonce() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).unwrap();
    hex::encode(bytes)
}

async fn proof(issuer: &TestIssuer, subject: &str, audience: &str) -> anyhow::Result<Value> {
    let raw_nonce = random_nonce();
    let now = Utc::now().timestamp();
    let token = issuer
        .sign(json!({
            "iss":ISSUER,"aud":audience,"sub":subject,"iat":now,"exp":now+300,
            "nonce":hex::encode(Sha256::digest(raw_nonce.as_bytes())),
            "email":"same@example.org"
        }))
        .await?;
    Ok(json!({"identity_token":token,"raw_nonce":raw_nonce}))
}

struct App {
    issuer: TestIssuer,
    base: String,
    client: Client,
    pool: PgPool,
    storage: Storage,
    root: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for App {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl App {
    async fn start() -> anyhow::Result<Self> {
        let issuer = TestIssuer::start().await?;
        let endpoints = apple_endpoints(&issuer).await?;
        let apple = AppleSignIn(Arc::new(Provider {
            client_secret: "test-client-secret".into(),
            auth_url: endpoints,
            accounts: PersonalAccounts {
                issuer: ISSUER,
                client_id: CLIENT_ID.into(),
                quota_bytes: Some(10),
            },
            verifier: JwtVerifier::new(issuer.jwks_url.parse()?)?,
        }));
        let url = isolated_database().await?;
        let pool = connect_database(Some(url.as_str())).await?;
        let root = tempfile::tempdir()?;
        let storage = Storage::new(
            [("default".to_owned(), root.path().to_owned())].into(),
            1024,
        )?;
        let app = router_with_sign_in(
            pool.clone(),
            storage.clone(),
            false,
            None,
            None,
            Some(apple),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}/v1", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::new();

        Ok(Self {
            issuer,
            base,
            client,
            pool,
            storage,
            root,
            server,
        })
    }

    async fn login(&self, proof: &Value) -> reqwest::Result<reqwest::Response> {
        self.client
            .post(format!("{}/auth/apple", self.base))
            .json(proof)
            .send()
            .await
    }

    async fn session(&self, subject: &str) -> anyhow::Result<Value> {
        Ok(self
            .login(&proof(&self.issuer, subject, CLIENT_ID).await?)
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn items(&self, session: &Value) -> reqwest::Result<reqwest::Response> {
        self.client
            .get(format!("{}/items", self.base))
            .bearer_auth(access(session))
            .send()
            .await
    }

    async fn note(&self, session: &Value) -> reqwest::Result<Value> {
        self.client
            .post(format!("{}/items", self.base))
            .bearer_auth(access(session))
            .json(&json!({"title":"Private","content":{"format":"markdown","value":"Mine"}}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }
}

fn access(session: &Value) -> &str {
    session["access_token"].as_str().unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn sign_in_rejects_tampering_wrong_audience_nonce_and_replay() -> anyhow::Result<()> {
    let app = App::start().await?;
    let mut tampered = proof(&app.issuer, "alice", CLIENT_ID).await?;
    let token = tampered["identity_token"].as_str().unwrap();
    let (payload, signature) = token.rsplit_once('.').unwrap();
    let changed = if signature.starts_with('a') { 'b' } else { 'a' };
    tampered["identity_token"] = json!(format!("{payload}.{changed}{}", &signature[1..]));
    assert_eq!(
        app.login(&tampered).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    let wrong = proof(&app.issuer, "alice", "com.example.another").await?;
    assert_eq!(app.login(&wrong).await?.status(), StatusCode::UNAUTHORIZED);
    let first = proof(&app.issuer, "alice", CLIENT_ID).await?;
    let mut invalid = first.clone();
    invalid["raw_nonce"] = json!(random_nonce());
    assert_eq!(
        app.login(&invalid).await?.status(),
        StatusCode::UNAUTHORIZED
    );

    app.login(&first).await?.error_for_status()?;
    assert_eq!(app.login(&first).await?.status(), StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn simultaneous_first_sign_ins_share_only_the_same_subjects_workspace() -> anyhow::Result<()>
{
    let app = App::start().await?;

    let first = proof(&app.issuer, "alice", CLIENT_ID).await?;
    let second = proof(&app.issuer, "alice", CLIENT_ID).await?;
    let (a, b) = tokio::try_join!(app.login(&first), app.login(&second))?;
    assert_eq!(a.headers()["cache-control"], "no-store");
    let alice: Value = a.error_for_status()?.json().await?;
    let other_device: Value = b.error_for_status()?.json().await?;
    assert_eq!(alice["user_id"], other_device["user_id"]);

    let bob = app.session("bob").await?;
    assert_ne!(alice["user_id"], bob["user_id"]);
    let item = app.note(&alice).await?;
    assert_eq!(
        app.items(&other_device).await?.json::<Value>().await?["items"][0]["id"],
        item["id"]
    );
    assert_eq!(
        app.items(&bob).await?.json::<Value>().await?["items"],
        json!([])
    );
    assert_eq!(
        app.client
            .get(format!("{}/users", app.base))
            .bearer_auth(access(&alice))
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn concurrent_uploads_reserve_once_and_release_quota_after_purge() -> anyhow::Result<()> {
    let app = App::start().await?;

    let alice = app.session("alice").await?;
    let item = app.note(&alice).await?;
    let base = &app.base;
    let client = &app.client;
    let files = format!("{base}/items/{}/assets", item["id"].as_str().unwrap());
    let reserve = |key: &str| {
        client
            .post(&files)
            .bearer_auth(access(&alice))
            .header("Idempotency-Key", key)
            .json(&json!({"filename":"photo","size_bytes":7}))
            .send()
    };
    let (left, right) = tokio::try_join!(reserve("a"), reserve("b"))?;
    let (ok, denied, key) = if left.status() == StatusCode::CREATED {
        (left, right, "a")
    } else {
        (right, left, "b")
    };
    assert_eq!(denied.status(), StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(
        denied.json::<Value>().await?["error"]["code"],
        "quota_exceeded"
    );
    let asset: Value = ok.error_for_status()?.json().await?;
    assert_eq!(
        reserve(key)
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["id"],
        asset["id"]
    );

    let file = format!("{base}/assets/{}", asset["id"].as_str().unwrap());
    client
        .delete(&file)
        .bearer_auth(access(&alice))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        reserve("after").await?.status(),
        StatusCode::INSUFFICIENT_STORAGE
    );
    sqlx::query("UPDATE assets SET purge_at = now() WHERE trashed_at IS NOT NULL")
        .execute(&app.pool)
        .await?;
    assert!(lifecycle::purge_one(&app.pool, &app.storage).await?);
    assert_eq!(reserve("after").await?.status(), StatusCode::CREATED);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn refresh_rotates_expired_access_and_logout_ends_the_session() -> anyhow::Result<()> {
    let app = App::start().await?;

    let alice = app.session("alice").await?;
    let base = &app.base;
    let client = &app.client;
    let renew = |session: &Value| {
        client
            .post(format!("{base}/auth/refresh"))
            .json(&json!({"refresh_token":session["refresh_token"]}))
            .send()
    };
    sqlx::query("UPDATE personal_sessions SET expires_at = now() WHERE access_digest = $1")
        .bind(Sha256::digest(access(&alice).as_bytes()).to_vec())
        .execute(&app.pool)
        .await?;
    assert_eq!(app.items(&alice).await?.status(), StatusCode::UNAUTHORIZED);
    let rotated: Value = renew(&alice).await?.error_for_status()?.json().await?;
    assert_eq!(renew(&alice).await?.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(app.items(&alice).await?.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(app.items(&rotated).await?.status(), StatusCode::OK);
    let logout = client
        .post(format!("{base}/auth/logout"))
        .json(&json!({"refresh_token":rotated["refresh_token"]}))
        .send()
        .await?;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        app.items(&rotated).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(renew(&rotated).await?.status(), StatusCode::UNAUTHORIZED);

    let expired = app.session("alice").await?;
    sqlx::query("UPDATE personal_sessions SET expires_at = now(), refresh_until = now()")
        .execute(&app.pool)
        .await?;
    assert_eq!(renew(&expired).await?.status(), StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn deletion_requires_matching_revocation_before_purging_only_that_workspace()
-> anyhow::Result<()> {
    let app = App::start().await?;

    let alice = app.session("alice").await?;
    let other_device = app.session("alice").await?;
    let bob = app.session("bob").await?;
    let item = app.note(&alice).await?;
    let client = &app.client;
    let base = &app.base;
    let asset: Value = client
        .post(format!(
            "{base}/items/{}/assets",
            item["id"].as_str().unwrap()
        ))
        .bearer_auth(access(&alice))
        .json(&json!({"filename":"photo","size_bytes":7}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    client
        .patch(format!("{base}/assets/{}", asset["id"].as_str().unwrap()))
        .bearer_auth(access(&alice))
        .header("Content-Type", "application/octet-stream")
        .header("Upload-Offset", 0)
        .body("private")
        .send()
        .await?
        .error_for_status()?;
    let delete = |code: &str| {
        client
            .delete(format!("{base}/account"))
            .bearer_auth(access(&other_device))
            .json(&json!({"authorization_code":code}))
            .send()
    };
    assert_eq!(delete("bob").await?.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        delete("unavailable").await?.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(app.items(&other_device).await?.status(), StatusCode::OK);
    assert_eq!(delete("alice").await?.status(), StatusCode::ACCEPTED);
    assert_eq!(app.items(&alice).await?.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        app.items(&other_device).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.login(&proof(&app.issuer, "alice", CLIENT_ID).await?)
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(lifecycle::purge_one(&app.pool, &app.storage).await?);
    assert!(lifecycle::purge_one(&app.pool, &app.storage).await?);
    assert!(!lifecycle::purge_one(&app.pool, &app.storage).await?);
    assert!(std::fs::read_dir(app.root.path())?.next().is_none());
    let new_account: Value = app
        .login(&proof(&app.issuer, "alice", CLIENT_ID).await?)
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_ne!(new_account["user_id"], alice["user_id"]);
    assert_eq!(app.items(&bob).await?.status(), StatusCode::OK);
    Ok(())
}

async fn apple_endpoints(issuer: &TestIssuer) -> anyhow::Result<reqwest::Url> {
    use axum::{Form, Json, Router, routing::post};
    type Fields = std::collections::HashMap<String, String>;
    let alice = proof(issuer, "alice", CLIENT_ID).await?;
    let bob = proof(issuer, "bob", CLIENT_ID).await?;
    let app = Router::new()
        .route("/token", post(move |Form(fields): Form<Fields>| async move {
            assert_eq!(fields["client_id"], CLIENT_ID);
            assert_eq!(fields["client_secret"], "test-client-secret");
            assert_eq!(fields["grant_type"],"authorization_code");
            let id = if fields["code"] == "bob" {bob} else {alice};
            Json(json!({"id_token":id["identity_token"], "refresh_token":format!("grant-{}",fields["code"])}))
        }))
        .route("/revoke", post(|Form(fields): Form<Fields>| async move {
            assert_eq!(fields["token_type_hint"], "refresh_token");
            match fields["token"].as_str() {
                "grant-alice" => StatusCode::OK,
                "grant-unavailable" => StatusCode::SERVICE_UNAVAILABLE,
                _ => panic!("unexpected grant"),
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/", listener.local_addr()?).parse()?;
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Ok(url)
}

mod households;
