use super::{TestClamd, TestServer, clamd, image_fixture, isolated_database, vips_executable};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;
use stowpot::{credentials, image_enrichment::ImageEnrichmentWorker, thumbnails::Thumbnailer};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

struct ModelRequest {
    body: Value,
    reply: tokio::sync::oneshot::Sender<Value>,
}

struct TestOllama {
    model: ImageEnrichmentWorker,
    requests: tokio::sync::mpsc::Receiver<ModelRequest>,
    local_only: std::sync::Arc<std::sync::atomic::AtomicBool>,
    task: JoinHandle<()>,
}

impl TestOllama {
    async fn start() -> anyhow::Result<Self> {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let model = ImageEnrichmentWorker::new(
            "fixture:latest".to_owned(),
            listener.local_addr()?.port(),
            Duration::from_secs(10),
        )?;
        let local_only = Arc::new(AtomicBool::new(true));
        let status = local_only.clone();
        let (sender, requests) = tokio::sync::mpsc::channel(2);
        let app = axum::Router::new()
            .route(
                "/api/status",
                axum::routing::get(move || async move {
                    axum::Json(json!({"cloud": {"disabled": status.load(Ordering::SeqCst)}}))
                }),
            )
            .route(
                "/api/tags",
                axum::routing::get(|| async {
                    axum::Json(
                        json!({"models": [{"name": "fixture:latest", "digest": "a".repeat(64)}]}),
                    )
                }),
            )
            .route(
                "/api/chat",
                axum::routing::post(move |axum::Json(body): axum::Json<Value>| async move {
                    let (reply, result) = tokio::sync::oneshot::channel();
                    sender.send(ModelRequest { body, reply }).await.unwrap();
                    axum::Json(json!({
                        "model": "fixture:latest", "done": true, "done_reason": "stop",
                        "message": {"content": result.await.unwrap().to_string()}
                    }))
                }),
            );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Ok(Self {
            model,
            requests,
            local_only,
            task,
        })
    }
}

impl Drop for TestOllama {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn prepare_image_for_enrichment(server: &TestServer) -> anyhow::Result<()> {
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    received.await??;
    let thumbnailer = Thumbnailer::new(vips_executable(), Duration::from_secs(10))?;
    assert!(thumbnailer.run_one(&server.pool, &server.storage).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and libvips"]
async fn image_enrichment_is_reviewable_searchable_and_bound_to_asset_revisions()
-> anyhow::Result<()> {
    let url = isolated_database().await?;
    let pool = sqlx::PgPool::connect(url.as_str()).await?;
    sqlx::migrate!().run_to(21, &pool).await?;
    let server = TestServer::with_pool(pool).await?;
    let admin = server.bootstrap().await?;
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let bytes = tokio::fs::read(image_fixture(&server, 1024, 600, "png").await?).await?;
    let asset = server.quarantine(&admin.token, &bytes).await?;
    let id = asset["id"].as_str().unwrap();
    let item_id = asset["item_id"].as_str().unwrap();
    let path = format!("/v1/assets/{id}/image-enrichment");
    let item_path = format!("/v1/items/{item_id}");
    let original_item = server.get_json(&reader.token, &item_path).await?;
    prepare_image_for_enrichment(&server).await?;
    sqlx::migrate!().run(&server.pool).await?;
    let preview = server
        .request(
            Method::GET,
            &format!("/v1/assets/{id}/thumbnail/content"),
            &reader.token,
        )
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    assert_eq!(
        server.get_json(&reader.token, &path).await?["status"],
        "pending"
    );
    let mut ollama = TestOllama::start().await?;
    let TestOllama {
        model, requests, ..
    } = &mut ollama;
    let suggestions = json!({"tags": ["agate"], "categories": ["geology"], "description": "A striped mineral sample"});
    let reply = async {
        let request = tokio::time::timeout(Duration::from_secs(3), requests.recv())
            .await?
            .unwrap();
        let images = &request.body["messages"][0]["images"];
        assert_eq!(*images, json!([STANDARD.encode(&preview)]));
        request.reply.send(suggestions.clone()).unwrap();
        Ok::<(), anyhow::Error>(())
    };
    let (worked, replied) = tokio::join!(model.run_one(&server.pool, &server.storage), reply);
    replied?;
    assert!(worked?);

    let initial = server.get_json(&reader.token, &path).await?;
    assert_eq!(initial["asset_id"], id);
    assert_eq!(
        initial["model_digest"],
        format!("sha256:{}", "a".repeat(64))
    );
    assert_eq!(initial["suggestions"], suggestions);
    assert_eq!(
        server
            .tool(&reader.token, "get_image_enrichment", json!({"id": id}))
            .await?["result"]["structuredContent"],
        initial
    );
    assert_eq!(
        server
            .get_json(&reader.token, "/v1/items?q=agate+geology+mineral")
            .await?["items"][0]["id"],
        item_id
    );
    let denied = server
        .request(Method::DELETE, &path, &reader.token)
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let corrected = json!({"tags": ["jasper"], "categories": [], "description": "A reddish stone"});
    let reviewed = server
        .tool(
            &admin.token,
            "review_image_enrichment",
            json!({"id":id,"suggestions":corrected}),
        )
        .await?;
    assert_eq!(reviewed["result"]["structuredContent"]["reviewed"], true);
    assert_eq!(
        reviewed["result"]["structuredContent"]["suggestions"],
        corrected
    );
    let search = server
        .tool(&reader.token, "list_items", json!({"q": "jasper"}))
        .await?;
    assert_eq!(
        search["result"]["structuredContent"]["items"][0]["id"],
        item_id
    );
    assert_eq!(
        server.get_json(&reader.token, "/v1/items?q=agate").await?["items"],
        json!([])
    );
    assert_eq!(
        server.get_json(&reader.token, &item_path).await?,
        original_item
    );

    let replacement: Value = server
        .request(
            Method::POST,
            &format!("/v1/assets/{id}/revisions"),
            &admin.token,
        )
        .header("Idempotency-Key", "image-enrichment-replacement")
        .json(&json!({"filename": "other.png", "size_bytes": bytes.len()}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let replacement_id = replacement["id"].as_str().unwrap();
    let replacement_path = format!("/v1/assets/{replacement_id}");
    server
        .chunk(&admin.token, &replacement_path, 0, bytes)
        .send()
        .await?
        .error_for_status()?;
    prepare_image_for_enrichment(&server).await?;
    assert_eq!(
        server.get_json(&reader.token, "/v1/items?q=jasper").await?["items"],
        json!([])
    );
    assert_eq!(
        server.get_json(&reader.token, &path).await?["suggestions"],
        corrected
    );
    let replacement_job = format!("{replacement_path}/image-enrichment");
    assert_eq!(
        server.get_json(&reader.token, &replacement_job).await?["status"],
        "pending"
    );
    let reply = async {
        let request = tokio::time::timeout(Duration::from_secs(3), requests.recv())
            .await?
            .unwrap();
        request.reply.send(suggestions.clone()).unwrap();
        Ok::<(), anyhow::Error>(())
    };
    let (worked, replied) = tokio::join!(model.run_one(&server.pool, &server.storage), reply);
    replied?;
    assert!(worked?);
    assert_eq!(
        server.get_json(&reader.token, "/v1/items?q=agate").await?["items"][0]["id"],
        item_id
    );
    let removed = server
        .request(Method::DELETE, &replacement_job, &admin.token)
        .send()
        .await?;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        server.get_json(&reader.token, &replacement_job).await?["status"],
        "removed"
    );
    assert_eq!(
        server.get_json(&reader.token, "/v1/items?q=agate").await?["items"],
        json!([])
    );
    assert!(!model.run_one(&server.pool, &server.storage).await?);

    server
        .request(Method::PUT, "/v1/settings/trash-retention", &admin.token)
        .json(&json!({"days": 0}))
        .send()
        .await?
        .error_for_status()?;
    server
        .request(Method::DELETE, &replacement_path, &admin.token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        server
            .request(Method::GET, &path, &reader.token)
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    assert!(stowpot::lifecycle::purge_one(&server.pool, &server.storage).await?);
    assert!(stowpot::lifecycle::purge_one(&server.pool, &server.storage).await?);
    let records: i64 = sqlx::query_scalar("SELECT count(*) FROM asset_image_enrichment")
        .fetch_one(&server.pool)
        .await?;
    assert_eq!(records, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and libvips"]
async fn image_worker_refuses_cloud_inference_and_safely_recovers_a_claim() -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let bytes = tokio::fs::read(image_fixture(&server, 32, 24, "png").await?).await?;
    let asset = server.quarantine(&admin.token, &bytes).await?;
    let id = asset["id"].as_str().unwrap();
    let path = format!("/v1/assets/{id}/image-enrichment");
    prepare_image_for_enrichment(&server).await?;
    let other = server
        .upload(&admin.token, &asset["item_id"], "second.png", &bytes)
        .await?;
    prepare_image_for_enrichment(&server).await?;
    let mut ollama = TestOllama::start().await?;
    ollama.local_only.store(false, Ordering::SeqCst);
    assert!(ollama.model.run_one(&server.pool, &server.storage).await?);
    assert!(matches!(
        ollama.requests.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(
        server.get_json(&admin.token, &path).await?["failure"],
        "model_not_local"
    );

    let retried = server
        .tool(&admin.token, "retry_image_enrichment", json!({"id":id}))
        .await?;
    assert_eq!(retried["result"]["structuredContent"]["status"], "pending");
    assert!(retried["result"]["structuredContent"]["failure"].is_null());
    ollama.local_only.store(true, Ordering::SeqCst);
    let TestOllama {
        model, requests, ..
    } = &mut ollama;
    let verify_lease = async {
        let request = tokio::time::timeout(Duration::from_secs(3), requests.recv())
            .await?
            .unwrap();
        assert!(!model.run_one(&server.pool, &server.storage).await?);
        request
            .reply
            .send(json!({"tags": [], "categories": [], "description": "Black square"}))
            .unwrap();
        Ok::<(), anyhow::Error>(())
    };
    let (worked, leased) = tokio::join!(model.run_one(&server.pool, &server.storage), verify_lease);
    leased?;
    assert!(worked?);

    sqlx::query("UPDATE asset_image_enrichment SET claim_id = $2, lease_until = now() - interval '1 minute', attempts = 3 WHERE asset_id = $1")
        .bind(Uuid::parse_str(id)?)
        .bind(Uuid::new_v4())
        .execute(&server.pool).await?;
    assert!(!ollama.model.run_one(&server.pool, &server.storage).await?);
    assert_eq!(
        server.get_json(&admin.token, &path).await?["status"],
        "failed"
    );
    assert_eq!(
        server.get_json(&admin.token, &path).await?["failure"],
        "interrupted"
    );
    assert_eq!(
        server
            .get_json(
                &admin.token,
                &format!(
                    "/v1/assets/{}/image-enrichment",
                    other["id"].as_str().unwrap()
                )
            )
            .await?["status"],
        "ready"
    );
    Ok(())
}
