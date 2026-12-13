use base64::Engine;
use serde_json::{Value, json};
use tokio::{io::AsyncWriteExt, net::TcpListener};

pub struct TestIssuer {
    _temp: tempfile::TempDir,
    key: std::path::PathBuf,
    pub jwks_url: String,
    task: tokio::task::JoinHandle<()>,
}

impl TestIssuer {
    pub async fn start() -> anyhow::Result<Self> {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let temp = tempfile::tempdir()?;
        let key = temp.path().join("test.pem");
        let generated = tokio::process::Command::new("openssl")
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
                "-out",
            ])
            .arg(&key)
            .output()
            .await?;
        anyhow::ensure!(
            generated.status.success(),
            "OpenSSL could not create the disposable issuer key"
        );
        let modulus = tokio::process::Command::new("openssl")
            .args(["rsa", "-noout", "-modulus", "-in"])
            .arg(&key)
            .output()
            .await?;
        anyhow::ensure!(
            modulus.status.success(),
            "OpenSSL could not read the public modulus"
        );
        let modulus = std::str::from_utf8(&modulus.stdout)?
            .trim()
            .strip_prefix("Modulus=")
            .unwrap();
        let jwks = json!({"keys":[{
            "kty":"RSA","use":"sig","alg":"RS256","kid":"fixture",
            "n":URL_SAFE_NO_PAD.encode(hex::decode(modulus)?),"e":"AQAB"
        }]});
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let jwks_url = format!("http://{}/jwks", listener.local_addr()?);
        let app = axum::Router::new().route(
            "/jwks",
            axum::routing::get(move || {
                let jwks = jwks.clone();
                async move { axum::Json(jwks) }
            }),
        );
        let issuer = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        Ok(Self {
            _temp: temp,
            key,
            jwks_url,
            task: issuer,
        })
    }

    pub async fn sign(&self, claims: Value) -> anyhow::Result<String> {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use std::process::Stdio;
        let header = json!({"alg":"RS256","kid":"fixture"});
        let head = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?);
        let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
        let payload = format!("{head}.{claims}");
        let mut openssl = tokio::process::Command::new("openssl")
            .args(["dgst", "-sha256", "-sign"])
            .arg(&self.key)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        openssl
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .await?;
        let signature = openssl.wait_with_output().await?;
        anyhow::ensure!(signature.status.success(), "test token signature failed");
        Ok(format!(
            "{payload}.{}",
            URL_SAFE_NO_PAD.encode(signature.stdout)
        ))
    }
}

impl Drop for TestIssuer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub async fn isolated_database() -> anyhow::Result<reqwest::Url> {
    let url = std::env::var("STOWPOT_TEST_DATABASE_URL")?;
    let pool = sqlx::PgPool::connect(&url).await?;
    let schema = format!("test_{}", uuid::Uuid::new_v4().simple());
    sqlx::QueryBuilder::<sqlx::Postgres>::new("CREATE SCHEMA ")
        .push(&schema)
        .build()
        .execute(&pool)
        .await?;
    pool.close().await;
    let mut url = reqwest::Url::parse(&url)?;
    url.query_pairs_mut()
        .append_pair("options[search_path]", &schema);
    Ok(url)
}
