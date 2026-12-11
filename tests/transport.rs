#[path = "transport/image_enrichment.rs"]
mod image_enrichment;

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, Method, Response, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Write, path::PathBuf, time::Duration};
use stowpot::{
    audio::AudioTranscoder,
    connect_database, credentials,
    extraction::Extractor,
    oauth::OAuth,
    ocr::{OcrConfig, OcrWorker},
    router, router_with_options,
    scan::Scanner,
    storage::Storage,
    thumbnails::Thumbnailer,
    video::VideoTranscoder,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use uuid::Uuid;

struct TestServer {
    client: Client,
    url: String,
    pool: sqlx::PgPool,
    task: JoinHandle<()>,
    storage_root: tempfile::TempDir,
    storage: Storage,
}

impl TestServer {
    async fn start() -> anyhow::Result<Self> {
        let url = isolated_database().await?;
        Self::with_pool(connect_database(Some(url.as_str())).await?).await
    }

    async fn with_pool(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        Self::with_grants(pool, false).await
    }

    async fn with_grants(pool: sqlx::PgPool, enabled: bool) -> anyhow::Result<Self> {
        Self::with_options(pool, enabled, None, None).await
    }

    async fn with_options(
        pool: sqlx::PgPool,
        grants: bool,
        oauth: Option<OAuth>,
        public_url: Option<&reqwest::Url>,
    ) -> anyhow::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let storage_root = tempfile::tempdir()?;
        let default = storage_root.path().join("default");
        let archive = storage_root.path().join("archive");
        std::fs::create_dir(&default)?;
        std::fs::create_dir(&archive)?;
        let storage = Storage::new(
            BTreeMap::from([
                ("default".to_owned(), default),
                ("archive".to_owned(), archive),
                ("offline".to_owned(), storage_root.path().join("offline")),
            ]),
            32 * 1024 * 1024,
        )?;
        let app = router_with_options(pool.clone(), storage.clone(), grants, oauth, public_url);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Ok(Self {
            client: Client::new(),
            url,
            pool,
            task,
            storage_root,
            storage,
        })
    }

    fn request(&self, method: Method, path: &str, token: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(token)
    }

    async fn bootstrap(&self) -> anyhow::Result<credentials::IssuedToken> {
        credentials::bootstrap(&self.pool, "Transport test").await
    }

    async fn create_user(&self, admin: &str) -> anyhow::Result<Value> {
        Ok(self
            .request(Method::POST, "/v1/users", admin)
            .json(&json!({"name":"Alex","role":"user"}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn issue(&self, admin: &str, user: &Value, scope: &str) -> anyhow::Result<Value> {
        let path = format!("/v1/users/{}/tokens", user["id"].as_str().unwrap());
        Ok(self
            .request(Method::POST, &path, admin)
            .json(&json!({"scope": scope}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn create(&self, token: &str, key: &str, body: &Value) -> anyhow::Result<Response> {
        Ok(self
            .request(Method::POST, "/v1/items", token)
            .header("Idempotency-Key", key)
            .json(body)
            .send()
            .await?)
    }

    async fn create_type(&self, token: &str, body: &Value) -> anyhow::Result<Value> {
        Ok(self
            .request(Method::POST, "/v1/content-types", token)
            .json(body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn get_json(&self, token: &str, path: &str) -> anyhow::Result<Value> {
        Ok(self
            .request(Method::GET, path, token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn mcp(&self, token: &str, method: &str, params: Value) -> anyhow::Result<Value> {
        Ok(self
            .request(Method::POST, "/mcp", token)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn tool(&self, token: &str, name: &str, arguments: Value) -> anyhow::Result<Value> {
        self.mcp(
            token,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        )
        .await
    }

    fn chunk(
        &self,
        token: &str,
        path: &str,
        offset: usize,
        bytes: Vec<u8>,
    ) -> reqwest::RequestBuilder {
        self.request(Method::PATCH, path, token)
            .header("Content-Type", "application/octet-stream")
            .header("Upload-Offset", offset)
            .body(bytes)
    }
    async fn quarantine(&self, token: &str, bytes: &[u8]) -> anyhow::Result<Value> {
        let item: Value = self
            .create(token, "scan-item", &note("Scan test", "Files"))
            .await?
            .error_for_status()?
            .json()
            .await?;
        self.upload(token, &item["id"], "photo evidence.jpg", bytes)
            .await
    }

    async fn upload(
        &self,
        token: &str,
        item: &Value,
        filename: &str,
        bytes: &[u8],
    ) -> anyhow::Result<Value> {
        let created: Value = self
            .request(
                Method::POST,
                &format!("/v1/items/{}/assets", item.as_str().unwrap()),
                token,
            )
            .json(&json!({"filename":filename,"size_bytes":bytes.len()}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let path = format!("/v1/assets/{}", created["id"].as_str().unwrap());
        Ok(self
            .chunk(token, &path, 0, bytes.to_vec())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn asset_upload_resumes_at_the_durable_offset_and_quarantines_the_exact_bytes()
-> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let item: Value = server
        .create(&admin.token, "attach", &note("Drill", "Garage"))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let item_id = item["id"].as_str().unwrap();
    let bytes = vec![37; 128 * 1024];
    let file =
        json!({"filename":"photo.jpg","size_bytes":bytes.len()+3,"storage_location":"archive"});
    let registration = server
        .tool(
            &admin.token,
            "create_asset_upload",
            json!({
                "item_id":item_id, "file":file, "idempotency_key":"photo"
            }),
        )
        .await?;
    let registered = &registration["result"]["structuredContent"];
    let asset_id = registered["id"].as_str().unwrap();
    assert_eq!(Uuid::parse_str(asset_id)?.get_version_num(), 7);
    assert_eq!(registered["status"], "uploading");
    let path = format!("/v1/assets/{asset_id}");
    let assets_path = format!("/v1/items/{item_id}/assets");

    let first = server
        .chunk(&admin.token, &path, 0, bytes.clone())
        .header("Upload-SHA256", hex::encode(Sha256::digest(&bytes)))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(first.headers()["upload-offset"], bytes.len().to_string());
    let placed = server
        .storage_root
        .path()
        .join("archive")
        .join(format!("{asset_id}.staged"));
    assert_eq!(std::fs::read(&placed)?, bytes);
    assert!(
        !server
            .storage_root
            .path()
            .join("default")
            .join(format!("{asset_id}.staged"))
            .exists()
    );

    let replay: Value = server
        .request(Method::POST, &assets_path, &admin.token)
        .header("Idempotency-Key", "photo")
        .json(&file)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(replay["id"], asset_id);
    assert_eq!(replay["uploaded_bytes"], bytes.len());
    let stale = server
        .chunk(&admin.token, &path, 0, b"old".to_vec())
        .send()
        .await?;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        stale.json::<Value>().await?["error"]["uploaded_bytes"],
        bytes.len()
    );
    let wrong = server
        .chunk(&admin.token, &path, bytes.len(), b"bye".to_vec())
        .header("Upload-SHA256", hex::encode([0; 32]))
        .send()
        .await?;
    assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
    let oversized = server
        .chunk(&admin.token, &path, bytes.len(), b"too much".to_vec())
        .send()
        .await?;
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let address = server.url.strip_prefix("http://").unwrap();
    let mut broken = TcpStream::connect(address).await?;
    let incomplete = format!(
        "PATCH {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {}\r\nContent-Type: application/octet-stream\r\nUpload-Offset: {}\r\nContent-Length: 3\r\nConnection: close\r\n\r\nx",
        admin.token,
        bytes.len()
    );
    broken.write_all(incomplete.as_bytes()).await?;
    broken.shutdown().await?;
    let mut discarded = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        broken.read_to_end(&mut discarded),
    )
    .await??;
    assert_eq!(
        server.get_json(&admin.token, &path).await?["uploaded_bytes"],
        bytes.len()
    );

    let mut uncommitted = bytes.clone();
    uncommitted.extend_from_slice(b"uncommitted tail");
    std::fs::write(&placed, uncommitted)?;
    let finished: Value = server
        .chunk(&admin.token, &path, bytes.len(), b"end".to_vec())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(finished["status"], "quarantined");
    let mut expected = bytes;
    expected.extend_from_slice(b"end");
    assert_eq!(std::fs::read(&placed)?, expected);
    let list = server
        .tool(&admin.token, "list_item_assets", json!({"item_id":item_id}))
        .await?;
    assert_eq!(list["result"]["structuredContent"]["items"][0], finished);
    assert_eq!(
        server
            .request(Method::GET, &format!("{path}/content"), &admin.token)
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn concurrent_chunks_advance_only_once_and_read_only_tokens_cannot_upload()
-> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let item: Value = server
        .create(&admin.token, "attachment", &note("Drill", "Garage"))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let assets_path = format!("/v1/items/{}/assets", item["id"].as_str().unwrap());
    let registered: Value = server
        .request(Method::POST, &assets_path, &admin.token)
        .json(&json!({"filename":"photo.jpg", "size_bytes":6}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let asset_id = registered["id"].as_str().unwrap();
    let path = format!("/v1/assets/{asset_id}");
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    assert_eq!(
        server
            .chunk(&reader.token, &path, 0, b"dont".to_vec())
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server.get_json(&reader.token, &path).await?["uploaded_bytes"],
        0
    );
    assert_eq!(
        server
            .client
            .get(format!("{}{path}", server.url))
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let (a, b) = tokio::try_join!(
        server.chunk(&admin.token, &path, 0, b"abc".to_vec()).send(),
        server.chunk(&admin.token, &path, 0, b"xyz".to_vec()).send(),
    )?;
    let statuses = [a.status(), b.status()];
    assert!(statuses.contains(&StatusCode::OK));
    assert!(statuses.contains(&StatusCode::CONFLICT));
    assert_eq!(
        server.get_json(&admin.token, &path).await?["uploaded_bytes"],
        3
    );
    let bytes = std::fs::read(
        server
            .storage_root
            .path()
            .join("default")
            .join(format!("{asset_id}.staged")),
    )?;
    assert!(bytes == b"abc" || bytes == b"xyz");
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn unavailable_storage_keeps_its_placement_and_other_locations_work() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let item: Value = server
        .create(&admin.token, "attachment", &note("Drill", "Garage"))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let assets_path = format!("/v1/items/{}/assets", item["id"].as_str().unwrap());
    let offline: Value = server
        .request(Method::POST, &assets_path, &admin.token)
        .json(&json!({"filename":"former.jpg", "size_bytes":1,"storage_location":"offline"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let offline_id = offline["id"].as_str().unwrap();
    let offline_path = format!("/v1/assets/{offline_id}");
    let response = server
        .chunk(&admin.token, &offline_path, 0, b"x".to_vec())
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = response.json().await?;
    assert_eq!(body["error"]["code"], "storage_unavailable");
    let saved = server.get_json(&admin.token, &offline_path).await?;
    assert_eq!(saved["storage_location"], "offline");
    assert_eq!(saved["uploaded_bytes"], 0);
    assert!(
        !server
            .storage_root
            .path()
            .join("default")
            .join(format!("{offline_id}.staged"))
            .exists()
    );

    let available: Value = server
        .request(Method::POST, &assets_path, &admin.token)
        .json(&json!({"filename":"empty.txt", "size_bytes":0}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let path = format!("/v1/assets/{}", available["id"].as_str().unwrap());
    let completed: Value = server
        .chunk(&admin.token, &path, 0, Vec::new())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(completed["status"], "quarantined");

    let restored_directory = server.storage_root.path().join("offline");
    std::fs::create_dir(&restored_directory)?;
    let resumed: Value = server
        .chunk(&admin.token, &offline_path, 0, b"x".to_vec())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(resumed["status"], "quarantined");
    assert_eq!(
        std::fs::read(restored_directory.join(format!("{offline_id}.staged")))?,
        b"x"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn typed_capture_validates_fields_and_references_across_transports() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let room: Value = server
        .create(&admin.token, "room", &note("Garage", "Storage room"))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let inventory = server.create_type(&admin.token, &json!({
        "name": "Home Inventory",
        "fields": [
            {"key": "name", "type": "text", "required": true},
            {"key": "room", "type": "reference", "required": true},
            {"key": "condition", "type": "choice", "choices": ["new", "used"], "required": true},
            {"key": "cost", "type": "number"},
            {"key": "loaned", "type": "boolean"}
        ]
    })).await?;
    let mut input = json!({
        "title": "Power drill",
        "content_type": {"id": inventory["id"], "version": 1},
        "content": {"format": "json", "value": {
            "name": "Drill", "room": room["id"], "condition": "used", "cost": 55, "loaned": false
        }}
    });

    let mut invalid = input.clone();
    invalid["content"]["value"]["cost"] = json!("55");
    let response = server.create(&admin.token, "drill", &invalid).await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.json::<Value>().await?["error"]["field"], "cost");

    invalid = input.clone();
    invalid["content"]["value"]["condition"] = json!("broken");
    let rejected = server
        .tool(&admin.token, "capture_item", json!({"item": invalid}))
        .await?;
    assert_eq!(
        rejected["result"]["structuredContent"]["error"]["field"],
        "condition"
    );

    invalid = input.clone();
    invalid["content"]["value"]["room"] = json!(Uuid::now_v7());
    let response = server.create(&admin.token, "drill", &invalid).await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.json::<Value>().await?["error"]["field"], "room");

    let captured = server
        .tool(
            &admin.token,
            "capture_item",
            json!({"item": input, "idempotency_key": "drill"}),
        )
        .await?;
    let item = &captured["result"]["structuredContent"];
    assert_eq!(item["content_type"], input["content_type"]);
    assert_eq!(item["content"]["value"]["room"], room["id"]);
    let id = item["id"].as_str().unwrap();
    assert_eq!(
        server
            .get_json(&admin.token, &format!("/v1/items/{id}"))
            .await?,
        *item
    );

    input["content_type"] = Value::Null;
    let conflict = server.create(&admin.token, "drill", &input).await?;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let catalog = server
        .tool(
            &admin.token,
            "list_items",
            json!({"content_type_id": inventory["id"]}),
        )
        .await?;
    let matches = catalog["result"]["structuredContent"]["items"]
        .as_array()
        .unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["id"], id);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn classification_pins_schema_and_preserves_earlier_item_revisions() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let original: Value = server
        .create(
            &admin.token,
            "capture",
            &note("Rough note", "Meaningful original text"),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let room = server
        .create_type(
            &admin.token,
            &json!({
                "name": "Room",
                "fields": [{"key":"name", "type":"text", "required":true}]
            }),
        )
        .await?;
    let id = original["id"].as_str().unwrap();
    let type_id = room["id"].as_str().unwrap();
    let item_path = format!("/v1/items/{id}");
    let type_path = format!("/v1/content-types/{type_id}");

    let mut typed = json!({
        "title": "Garage",
        "content_type": {"id": type_id, "version": 1},
        "content": {"format": "json", "value": {"name": "Garage"}}
    });
    let mut incomplete = typed.clone();
    incomplete["content"]["value"] = json!({"extra": true});
    let response = server
        .request(Method::PUT, &item_path, &admin.token)
        .json(&json!({"expected_revision": 1, "item": incomplete}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.json::<Value>().await?["error"]["field"], "name");
    assert_eq!(server.get_json(&admin.token, &item_path).await?, original);

    let classified = server
        .tool(
            &admin.token,
            "revise_item",
            json!({"id": id, "expected_revision": 1, "item": typed}),
        )
        .await?;
    let classified = &classified["result"]["structuredContent"];
    assert_eq!(classified["id"], id);
    assert_eq!(classified["revision"], 2);
    assert_eq!(classified["content_type"]["version"], 1);

    let new_schema = json!({
        "name": "Room",
        "fields": [{"key":"label", "type":"text", "required":true}]
    });
    let revised_type: Value = server
        .request(Method::PUT, &type_path, &admin.token)
        .json(&json!({"expected_version": 1, "schema": new_schema}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(revised_type["version"], 2);
    let stale = server
        .tool(
            &admin.token,
            "revise_content_type",
            json!({"id":type_id, "expected_version":1, "schema":new_schema}),
        )
        .await?;
    assert_eq!(
        stale["result"]["structuredContent"]["error"]["code"],
        "conflict"
    );
    let old_type = server
        .tool(
            &admin.token,
            "get_content_type",
            json!({"id":type_id, "version":1}),
        )
        .await?;
    assert_eq!(old_type["result"]["structuredContent"], room);
    assert_eq!(
        server.get_json(&admin.token, &item_path).await?,
        *classified
    );

    typed.as_object_mut().unwrap().remove("content_type");
    typed["content"]["value"]["name"] = json!("Updated garage");
    let preserved: Value = server
        .request(Method::PUT, &item_path, &admin.token)
        .json(&json!({"expected_revision": 2, "item": typed}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(preserved["revision"], 3);
    assert_eq!(preserved["content_type"]["version"], 1);

    typed["content_type"] = json!({"id":type_id,"version":2});
    typed["content"]["value"] = json!({"label":"Garage"});
    let upgraded = server
        .tool(
            &admin.token,
            "revise_item",
            json!({"id":id,"expected_revision":3,"item":typed}),
        )
        .await?;
    assert_eq!(
        upgraded["result"]["structuredContent"]["content_type"]["version"],
        2
    );
    assert_eq!(
        server
            .get_json(&admin.token, &format!("{item_path}?revision=1"))
            .await?,
        original
    );
    let older = server
        .tool(&admin.token, "get_item", json!({"id":id,"revision":2}))
        .await?;
    assert_eq!(older["result"]["structuredContent"], *classified);
    let detached = server.tool(&admin.token, "revise_item", json!({
        "id":id, "expected_revision":4,
        "item":{"title":"Garage", "content_type":null, "content":{"format":"markdown","value":"Garage note"}}
    })).await?;
    assert_eq!(detached["result"]["structuredContent"]["revision"], 5);
    assert!(detached["result"]["structuredContent"]["content_type"].is_null());
    Ok(())
}

async fn isolated_database() -> anyhow::Result<reqwest::Url> {
    let url = std::env::var("STOWPOT_TEST_DATABASE_URL")?;
    let pool = sqlx::PgPool::connect(&url).await?;
    let schema = format!("test_{}", Uuid::new_v4().simple());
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

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn upgrading_one_cms_preserves_item_and_credential_access() -> anyhow::Result<()> {
    let url = isolated_database().await?;
    let old = sqlx::PgPool::connect(url.as_str()).await?;
    sqlx::migrate!().run_to(1, &old).await?;
    let cms_id = Uuid::new_v4();
    let token_id = Uuid::new_v4();
    let item_id = Uuid::now_v7();
    let legacy_token = format!(
        "stowpot_{}",
        hex::encode(Uuid::new_v4().as_bytes()).repeat(2)
    );
    let mut transaction = old.begin().await?;
    sqlx::query("INSERT INTO workspaces (id, name) VALUES ($1, 'Existing CMS')")
        .bind(cms_id)
        .execute(&mut *transaction)
        .await?;
    sqlx::query(
        "INSERT INTO api_tokens (id, workspace_id, digest, can_write) VALUES ($1, $2, $3, true)",
    )
    .bind(token_id)
    .bind(cms_id)
    .bind(Sha256::digest(legacy_token.as_bytes()).to_vec())
    .execute(&mut *transaction)
    .await?;
    sqlx::query("INSERT INTO items (workspace_id, id, current_revision) VALUES ($1, $2, 1)")
        .bind(cms_id)
        .bind(item_id)
        .execute(&mut *transaction)
        .await?;
    sqlx::query(
        "INSERT INTO item_revisions (workspace_id, item_id, revision, title, content, tags, search_document)
         VALUES ($1, $2, 1, 'Legacy item', $3, '{}', ''::tsvector)",
    )
    .bind(cms_id)
    .bind(item_id)
    .bind(json!({"format": "markdown", "value": "Preserve me"}))
    .execute(&mut *transaction).await?;
    transaction.commit().await?;
    old.close().await;

    let server = TestServer::with_pool(connect_database(Some(url.as_str())).await?).await?;
    let admin = server.bootstrap().await?;
    let path = format!("/v1/items/{item_id}");
    for token in [&legacy_token, &admin.token] {
        let item: Value = server
            .request(Method::GET, &path, token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(item["id"], item_id.to_string());
        assert_eq!(item["content"]["value"], "Preserve me");
    }
    assert_eq!(
        server
            .create(&legacy_token, "legacy", &note("Still", "Writable"))
            .await?
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        server
            .request(Method::GET, "/v1/users", &legacy_token)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn upgrading_multiple_legacy_workspaces_stops_without_merging_them() -> anyhow::Result<()> {
    let url = isolated_database().await?;
    let old = sqlx::PgPool::connect(url.as_str()).await?;
    sqlx::migrate!().run_to(1, &old).await?;
    sqlx::query("INSERT INTO workspaces (id, name) VALUES ($1, 'First'), ($2, 'Second')")
        .bind(Uuid::new_v4())
        .bind(Uuid::new_v4())
        .execute(&old)
        .await?;
    let upgrade = connect_database(Some(url.as_str())).await.unwrap_err();
    assert!(upgrade.to_string().contains("one CMS per database"));
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM workspaces ORDER BY name")
        .fetch_all(&old)
        .await?;
    assert_eq!(names, ["First", "Second"]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn upgrading_existing_catalog_preserves_its_first_schema() -> anyhow::Result<()> {
    let url = isolated_database().await?;
    let old = sqlx::PgPool::connect(url.as_str()).await?;
    sqlx::migrate!().run_to(3, &old).await?;
    let cms_id = Uuid::now_v7();
    let type_id = Uuid::now_v7();
    let fields = json!([{"key":"name", "type":"text", "required":true}]);
    sqlx::query("INSERT INTO workspaces (id, name) VALUES ($1, 'Existing CMS')")
        .bind(cms_id)
        .execute(&old)
        .await?;
    sqlx::query(
        "INSERT INTO content_types (workspace_id, id, name, fields) VALUES ($1, $2, 'Room', $3)",
    )
    .bind(cms_id)
    .bind(type_id)
    .bind(&fields)
    .execute(&old)
    .await?;
    old.close().await;

    let server = TestServer::with_pool(connect_database(Some(url.as_str())).await?).await?;
    let admin = server.bootstrap().await?;
    let current = server
        .get_json(&admin.token, &format!("/v1/content-types/{type_id}"))
        .await?;
    assert_eq!(current["id"], type_id.to_string());
    assert_eq!(current["version"], 1);
    assert_eq!(current["fields"], fields);
    let created = server
        .create(
            &admin.token,
            "room",
            &json!({
                "title":"Garage", "content_type":{"id":type_id,"version":1},
                "content":{"format":"json","value":{"name":"Garage"}}
            }),
        )
        .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    Ok(())
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn note(title: &str, text: &str) -> Value {
    json!({"title": title, "content": {"format": "markdown", "value": text}, "tags": ["inventory"]})
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn users_share_reads_but_credential_scopes_and_revocation_apply_to_both_transports()
-> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let user = server.create_user(&admin.token).await?;
    let reader = server.issue(&admin.token, &user, "read").await?;
    let reader_token = reader["token"].as_str().unwrap();
    let input = note("Shared drill", "Garage");

    for (method, path) in [(Method::GET, "/v1/items"), (Method::POST, "/mcp")] {
        let response = server
            .client
            .request(method, format!("{}{path}", server.url))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
    }
    let denied = server.create(reader_token, "forbidden", &input).await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let denied = server
        .tool(reader_token, "capture_item", json!({"item": input}))
        .await?;
    assert_eq!(denied["result"]["isError"], true);
    assert_eq!(
        denied["result"]["structuredContent"]["error"]["code"],
        "forbidden"
    );

    let created = server
        .create(&admin.token, "create", &input)
        .await?
        .error_for_status()?;
    let item: Value = created.json().await?;
    let path = format!("/v1/items/{}", item["id"].as_str().unwrap());
    assert_eq!(
        server
            .request(Method::GET, &path, reader_token)
            .send()
            .await?
            .status(),
        StatusCode::OK
    );
    let found = server
        .tool(reader_token, "get_item", json!({"id": item["id"]}))
        .await?;
    assert_eq!(found["result"]["structuredContent"], item);
    let page = server
        .tool(reader_token, "list_items", json!({"q": "garage"}))
        .await?;
    assert_eq!(
        page["result"]["structuredContent"]["items"][0]["id"],
        item["id"]
    );
    assert_eq!(
        server
            .request(Method::GET, "/v1/users", reader_token)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );

    let token_path = format!("/v1/tokens/{}", reader["token_id"].as_str().unwrap());
    assert_eq!(
        server
            .request(Method::DELETE, &token_path, &admin.token)
            .send()
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );
    for (method, path) in [(Method::GET, "/v1/items"), (Method::POST, "/mcp")] {
        assert_eq!(
            server
                .request(method, path, reader_token)
                .send()
                .await?
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn permission_changes_apply_to_existing_scoped_credentials() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let user = server.create_user(&admin.token).await?;
    let wide = server
        .issue(&admin.token, &user, "write_and_manage_types")
        .await?;
    let narrow = server.issue(&admin.token, &user, "write").await?;
    let wide_token = wide["token"].as_str().unwrap();
    let narrow_token = narrow["token"].as_str().unwrap();
    let access_path = format!("/v1/users/{}/access", user["id"].as_str().unwrap());
    let schema =
        json!({"name": "Room", "fields": [{"key":"name", "type":"text", "required":true}]});
    let note = note("Shared drill", "Garage");

    assert_eq!(
        server.create(wide_token, "initial", &note).await?.status(),
        StatusCode::FORBIDDEN
    );
    let edit_only =
        json!({"active": true, "permissions": {"edit_items": true, "manage_content_types": false}});
    assert_eq!(
        server
            .request(Method::PUT, &access_path, wide_token)
            .json(&edit_only)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    server
        .request(Method::PUT, &access_path, &admin.token)
        .json(&edit_only)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        server.create(wide_token, "item", &note).await?.status(),
        StatusCode::CREATED
    );
    assert_eq!(
        server
            .request(Method::POST, "/v1/content-types", wide_token)
            .json(&schema)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let denied = server
        .tool(wide_token, "create_content_type", schema.clone())
        .await?;
    assert_eq!(
        denied["result"]["structuredContent"]["error"]["code"],
        "forbidden"
    );

    let types_only =
        json!({"active": true, "permissions": {"edit_items": false, "manage_content_types": true}});
    server
        .request(Method::PUT, &access_path, &admin.token)
        .json(&types_only)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        server.create(wide_token, "removed", &note).await?.status(),
        StatusCode::FORBIDDEN
    );
    let denied = server
        .tool(narrow_token, "create_content_type", schema.clone())
        .await?;
    assert_eq!(
        denied["result"]["structuredContent"]["error"]["code"],
        "forbidden"
    );
    let created = server
        .tool(wide_token, "create_content_type", schema)
        .await?;
    let record = &created["result"]["structuredContent"];
    assert_eq!(record["fields"][0]["key"], "name");
    let type_id = record["id"].as_str().unwrap();
    assert_eq!(Uuid::parse_str(type_id)?.get_version_num(), 7);
    let found: Value = server
        .request(
            Method::GET,
            &format!("/v1/content-types/{type_id}"),
            narrow_token,
        )
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(&found, record);
    let catalog = server
        .tool(narrow_token, "list_content_types", json!({}))
        .await?;
    assert_eq!(
        catalog["result"]["structuredContent"]["items"][0]["id"],
        type_id
    );
    let disabled = json!({"active": false, "permissions": {"edit_items": false, "manage_content_types": true}});
    server
        .request(Method::PUT, &access_path, &admin.token)
        .json(&disabled)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        server
            .request(Method::GET, "/v1/items", wide_token)
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn concurrent_bootstrap_creates_one_cms_and_one_uuid_v7_admin() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let (a, b) = tokio::join!(server.bootstrap(), server.bootstrap());
    let admin = match (a, b) {
        (Ok(admin), Err(_)) | (Err(_), Ok(admin)) => admin,
        _ => anyhow::bail!("expected exactly one bootstrap to succeed"),
    };
    let cms: Uuid = sqlx::query_scalar("SELECT id FROM workspaces")
        .fetch_one(&server.pool)
        .await?;
    assert_eq!(cms.get_version_num(), 7);
    for id in [admin.user_id.to_string(), admin.token_id.to_string()] {
        assert_eq!(Uuid::parse_str(&id)?.get_version_num(), 7);
    }
    let users: Value = server
        .request(Method::GET, "/v1/users", &admin.token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(users["items"].as_array().unwrap().len(), 1);
    assert_eq!(users["items"][0]["role"], "admin");
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn mcp_and_rest_share_items_current_revisions_and_search() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let owner = server.bootstrap().await?;
    let initialized = server
        .mcp(
            &owner.token,
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "stowpot-test", "version": "1"}
            }),
        )
        .await?;
    assert_eq!(initialized["result"]["serverInfo"]["name"], "stowpot");
    let tools = server.mcp(&owner.token, "tools/list", json!({})).await?;
    let capture = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "capture_item")
        .unwrap();
    assert!(capture["outputSchema"].is_object());

    let original = json!({"title": "Kitchen tool", "content": {"format": "json", "value": {"finish": "zirconium"}}});
    let captured = server
        .tool(
            &owner.token,
            "capture_item",
            json!({"item": original, "idempotency_key": "item-1"}),
        )
        .await?;
    let id = captured["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap();
    assert_eq!(Uuid::parse_str(id)?.get_version_num(), 7);
    let item_path = format!("/v1/items/{id}");
    let item: Value = server
        .request(Method::GET, &item_path, &owner.token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(item["content"], original["content"]);
    assert_eq!(item["revision"], 1);
    let page: Value = server
        .request(Method::GET, "/v1/items?q=zirconium", &owner.token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page["items"][0]["id"], id);

    let replacement = json!({"expected_revision": 1, "item": note("Kitchen tool", "Porcelain")});
    let edited: Value = server
        .request(Method::PUT, &item_path, &owner.token)
        .json(&replacement)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(edited["id"], id);
    assert_eq!(edited["revision"], 2);
    let stale = server
        .request(Method::PUT, &item_path, &owner.token)
        .json(&replacement)
        .send()
        .await?;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let current = server
        .tool(&owner.token, "get_item", json!({"id": id}))
        .await?;
    assert_eq!(current["result"]["structuredContent"], edited);
    let old = server
        .tool(&owner.token, "list_items", json!({"q": "zirconium"}))
        .await?;
    assert_eq!(old["result"]["structuredContent"]["items"], json!([]));
    let new = server
        .tool(&owner.token, "list_items", json!({"q": "porcelain"}))
        .await?;
    assert_eq!(new["result"]["structuredContent"]["items"][0]["id"], id);
    let replay = server.create(&owner.token, "item-1", &original).await?;
    assert_eq!(replay.status(), StatusCode::OK);
    assert_eq!(replay.json::<Value>().await?, item);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn concurrent_retries_create_one_item_and_cursor_pages_do_not_repeat_it() -> anyhow::Result<()>
{
    let server = TestServer::start().await?;
    let owner = server.bootstrap().await?;
    let original = note("First", "An item");
    let (a, b) = tokio::try_join!(
        server.create(&owner.token, "same", &original),
        server.create(&owner.token, "same", &original)
    )?;
    let statuses = [a.status(), b.status()];
    assert!(statuses.contains(&StatusCode::CREATED));
    assert!(statuses.contains(&StatusCode::OK));
    assert_eq!(a.json::<Value>().await?, b.json::<Value>().await?);
    let different = server
        .create(&owner.token, "same", &note("Different", "New content"))
        .await?;
    assert_eq!(different.status(), StatusCode::CONFLICT);
    server
        .create(&owner.token, "new", &note("Second", "Another item"))
        .await?
        .error_for_status()?;

    let first: Value = server
        .request(Method::GET, "/v1/items?limit=1", &owner.token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let cursor = first["next_cursor"].as_str().unwrap();
    Uuid::parse_str(cursor)?;
    let second: Value = server
        .request(
            Method::GET,
            &format!("/v1/items?limit=1&cursor={cursor}"),
            &owner.token,
        )
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["items"][0]["title"], "Second");
    assert_eq!(second["items"][0]["title"], "First");
    assert!(second["next_cursor"].is_null());
    Ok(())
}

struct TestClamd {
    scanner: Scanner,
    received: JoinHandle<anyhow::Result<Vec<u8>>>,
}

async fn clamd(reply: &'static [u8]) -> anyhow::Result<TestClamd> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let scanner = Scanner::new(
        listener.local_addr()?.to_string(),
        1024 * 1024,
        std::time::Duration::from_secs(3),
    )?;
    let received = tokio::spawn(async move {
        let (mut socket, _) =
            tokio::time::timeout(std::time::Duration::from_secs(3), listener.accept()).await??;
        let mut command = [0; 10];
        socket.read_exact(&mut command).await?;
        assert_eq!(&command, b"zINSTREAM\0");
        let mut bytes = Vec::new();
        loop {
            let size = socket.read_u32().await? as usize;
            if size == 0 {
                break;
            }
            assert!(size <= 64 * 1024);
            let start = bytes.len();
            bytes.resize(start + size, 0);
            socket.read_exact(&mut bytes[start..]).await?;
        }
        socket.write_all(reply).await?;
        Ok(bytes)
    });
    Ok(TestClamd { scanner, received })
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn scan_clears_one_claim_and_allows_only_authenticated_downloads() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let asset = server.quarantine(&admin.token, b"abcdef").await?;
    let id = asset["id"].as_str().unwrap();
    let content = format!("/v1/assets/{id}/content");
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    assert_eq!(
        server
            .request(Method::GET, &content, &reader.token)
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );

    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    let (first, second) = tokio::try_join!(
        scanner.scan_one(&server.pool, &server.storage),
        scanner.scan_one(&server.pool, &server.storage),
    )?;
    assert_ne!(first, second);
    assert_eq!(received.await??, b"abcdef");
    let metadata = server
        .get_json(&reader.token, &format!("/v1/assets/{id}"))
        .await?;
    assert_eq!(metadata["status"], "ready");
    assert_eq!(metadata["sha256"], hex::encode(Sha256::digest(b"abcdef")));

    let anonymous = server
        .client
        .get(format!("{}{content}", server.url))
        .send()
        .await?;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let full = server
        .request(Method::GET, &content, &reader.token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(full.headers()["content-type"], "application/octet-stream");
    assert!(
        full.headers()["content-disposition"]
            .to_str()?
            .starts_with("attachment; filename*=")
    );
    assert_eq!(full.headers()["cache-control"], "no-store");
    assert_eq!(full.bytes().await?.as_ref(), b"abcdef");

    let slice = server
        .request(Method::GET, &content, &reader.token)
        .header("Range", "bytes=1-3")
        .send()
        .await?;
    assert_eq!(slice.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(slice.headers()["content-range"], "bytes 1-3/6");
    assert_eq!(slice.bytes().await?.as_ref(), b"bcd");
    let invalid = server
        .request(Method::GET, &content, &reader.token)
        .header("Range", "bytes=6-")
        .send()
        .await?;
    assert_eq!(invalid.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(invalid.headers()["content-range"], "bytes */6");
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn scanner_detections_keep_originals_private() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let asset = server
        .quarantine(&admin.token, b"benign test fixture")
        .await?;
    let id = asset["id"].as_str().unwrap();
    let TestClamd { scanner, received } = clamd(b"stream: Test.Fixture FOUND\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, b"benign test fixture");
    assert_eq!(
        server
            .get_json(&admin.token, &format!("/v1/assets/{id}"))
            .await?["status"],
        "rejected"
    );
    let content = server
        .request(
            Method::GET,
            &format!("/v1/assets/{id}/content"),
            &admin.token,
        )
        .send()
        .await?;
    assert_eq!(content.status(), StatusCode::CONFLICT);
    let retry = server
        .request(
            Method::POST,
            &format!("/v1/assets/{id}/scan-retry"),
            &admin.token,
        )
        .send()
        .await?;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    assert!(!scanner.scan_one(&server.pool, &server.storage).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn scan_errors_stay_quarantined_until_retry_and_large_files_report_a_limit()
-> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let asset = server.quarantine(&admin.token, b"abcdef").await?;
    let id = asset["id"].as_str().unwrap();
    let path = format!("/v1/assets/{id}");
    let TestClamd { scanner, received } = clamd(b"ambiguous scanner result\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, b"abcdef");
    let metadata = server.get_json(&admin.token, &path).await?;
    assert_eq!(metadata["status"], "quarantined");
    assert_eq!(metadata["scan_failure"], "invalid_response");
    assert!(!scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(
        server
            .request(Method::GET, &format!("{path}/content"), &admin.token)
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );

    sqlx::query("UPDATE assets SET scan_after = now() WHERE id = $1")
        .bind(Uuid::parse_str(id)?)
        .execute(&server.pool)
        .await?;
    let capped = Scanner::new(
        "127.0.0.1:1".to_owned(),
        3,
        std::time::Duration::from_secs(1),
    )?;
    assert!(capped.scan_one(&server.pool, &server.storage).await?);
    let metadata = server.get_json(&admin.token, &path).await?;
    assert_eq!(metadata["status"], "scan_failed");
    assert_eq!(metadata["scan_failure"], "scan_limit");

    let retry_path = format!("{path}/scan-retry");
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let denied = server
        .request(Method::POST, &retry_path, &reader.token)
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let requeued: Value = server
        .request(Method::POST, &retry_path, &admin.token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(requeued["status"], "quarantined");
    assert!(requeued.get("scan_failure").is_none());
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, b"abcdef");
    assert_eq!(
        server.get_json(&admin.token, &path).await?["status"],
        "ready"
    );
    Ok(())
}

fn vips_executable() -> std::path::PathBuf {
    std::env::var_os("STOWPOT_VIPS")
        .unwrap_or_else(|| "vips".into())
        .into()
}

async fn image_fixture(
    server: &TestServer,
    width: u32,
    height: u32,
    extension: &str,
) -> anyhow::Result<PathBuf> {
    let output = server
        .storage_root
        .path()
        .join(format!("fixture-{width}.{extension}"));
    let status = tokio::process::Command::new(vips_executable())
        .arg("black")
        .arg(&output)
        .arg(width.to_string())
        .arg(height.to_string())
        .arg("--bands=3")
        .status()
        .await?;
    anyhow::ensure!(
        status.success(),
        "libvips could not generate an image fixture"
    );
    Ok(output)
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and libvips"]
async fn thumbnails_resize_without_upscaling_and_stay_private_across_transports()
-> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let tools = server.mcp(&reader.token, "tools/list", json!({})).await?;
    let preview_tool = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "read_asset_thumbnail")
        .unwrap();
    let uri = preview_tool["_meta"]["ui"]["resourceUri"].as_str().unwrap();
    let resource = server
        .mcp(&reader.token, "resources/read", json!({"uri": uri}))
        .await?;
    assert_eq!(
        resource["result"]["contents"][0]["mimeType"],
        "text/html;profile=mcp-app"
    );
    let worker = Thumbnailer::new(vips_executable(), std::time::Duration::from_secs(10))?;
    for (width, height, output_width, output_height) in [(1024, 512, 512, 256), (24, 48, 24, 48)] {
        let png = tokio::fs::read(image_fixture(&server, width, height, "png").await?).await?;
        let asset = server.quarantine(&admin.token, &png).await?;
        let asset_id = asset["id"].as_str().unwrap();
        let metadata = format!("/v1/assets/{asset_id}/thumbnail");
        let preview = format!("{metadata}/content");
        assert_eq!(
            server
                .request(Method::GET, &preview, &reader.token)
                .send()
                .await?
                .status(),
            StatusCode::CONFLICT
        );
        assert!(!worker.run_one(&server.pool, &server.storage).await?);

        let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
        assert!(scanner.scan_one(&server.pool, &server.storage).await?);
        assert_eq!(received.await??, png);
        assert_eq!(
            server.get_json(&reader.token, &metadata).await?["status"],
            "pending"
        );

        let (first, second) = tokio::try_join!(
            worker.run_one(&server.pool, &server.storage),
            worker.run_one(&server.pool, &server.storage),
        )?;
        assert_ne!(first, second);
        let info = server.get_json(&reader.token, &metadata).await?;
        assert_eq!(info["status"], "ready");
        assert_eq!(info["href"], preview);
        assert_eq!(info["width"], output_width);
        assert_eq!(info["height"], output_height);
        assert_eq!(
            server
                .client
                .get(format!("{}{preview}", server.url))
                .send()
                .await?
                .status(),
            StatusCode::UNAUTHORIZED
        );

        let binary = server
            .request(Method::GET, &preview, &reader.token)
            .send()
            .await?
            .error_for_status()?;
        assert_eq!(binary.headers()["content-type"], "image/jpeg");
        assert_eq!(binary.headers()["cache-control"], "no-store");
        let binary = binary.bytes().await?;
        assert_eq!(
            imagesize::blob_size(&binary)?,
            imagesize::ImageSize {
                width: output_width,
                height: output_height
            }
        );

        let mcp_info = server
            .tool(&reader.token, "get_asset_thumbnail", json!({"id":asset_id}))
            .await?;
        assert_eq!(mcp_info["result"]["structuredContent"], info);
        let mcp_image = server
            .tool(
                &reader.token,
                "read_asset_thumbnail",
                json!({"id":asset_id}),
            )
            .await?;
        let image = &mcp_image["result"]["content"][0];
        assert_eq!(image["type"], "image");
        assert_eq!(image["mimeType"], "image/jpeg");
        assert_eq!(mcp_image["result"]["_meta"]["thumbnail"], image["data"]);
        assert_eq!(
            STANDARD.decode(image["data"].as_str().unwrap())?,
            binary.as_ref()
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn scanned_non_images_finish_without_retry_or_preview() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let text = b"a scanned text file without an image preview";
    let asset = server.quarantine(&admin.token, text).await?;
    let asset_id = asset["id"].as_str().unwrap();
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, text);
    let worker = Thumbnailer::new(
        server.storage_root.path().join("not-a-processor"),
        std::time::Duration::from_secs(3),
    )?;
    assert!(worker.run_one(&server.pool, &server.storage).await?);
    let info = server
        .get_json(&admin.token, &format!("/v1/assets/{asset_id}/thumbnail"))
        .await?;
    assert_eq!(info["status"], "unsupported");
    assert!(info.get("href").is_none());
    assert!(!worker.run_one(&server.pool, &server.storage).await?);
    for suffix in ["audio", "video"] {
        let state = server
            .get_json(&admin.token, &format!("/v1/assets/{asset_id}/{suffix}"))
            .await?;
        assert_eq!(state["status"], "unsupported");
    }
    let extraction = server
        .get_json(&admin.token, &format!("/v1/assets/{asset_id}/extraction"))
        .await?;
    assert_eq!(extraction["status"], "pending");
    assert_eq!(extraction["ocr"]["status"], "unsupported");
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and libvips"]
async fn unavailable_thumbnail_processor_keeps_the_job_pending_until_retry() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let png = tokio::fs::read(image_fixture(&server, 12, 12, "png").await?).await?;
    let asset = server.quarantine(&admin.token, &png).await?;
    let asset_id = asset["id"].as_str().unwrap();
    let metadata = format!("/v1/assets/{asset_id}/thumbnail");
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, png);

    let unavailable = Thumbnailer::new(
        server.storage_root.path().join("not-a-processor"),
        std::time::Duration::from_secs(3),
    )?;
    assert!(unavailable.run_one(&server.pool, &server.storage).await?);
    let pending = server.get_json(&admin.token, &metadata).await?;
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["failure"], "processor_unavailable");
    assert!(!unavailable.run_one(&server.pool, &server.storage).await?);

    sqlx::query("UPDATE asset_thumbnails SET available_at = now() WHERE asset_id = $1")
        .bind(Uuid::parse_str(asset_id)?)
        .execute(&server.pool)
        .await?;
    let available = Thumbnailer::new(vips_executable(), std::time::Duration::from_secs(10))?;
    assert!(available.run_one(&server.pool, &server.storage).await?);
    let ready = server.get_json(&admin.token, &metadata).await?;
    assert_eq!(ready["status"], "ready");
    assert!(ready.get("failure").is_none());
    Ok(())
}

fn exiftool_executable() -> PathBuf {
    std::env::var_os("STOWPOT_EXIFTOOL")
        .unwrap_or_else(|| "exiftool".into())
        .into()
}

fn extractor() -> anyhow::Result<Extractor> {
    Extractor::new(
        exiftool_executable(),
        std::env::var_os("STOWPOT_PDFTOTEXT")
            .unwrap_or_else(|| "pdftotext".into())
            .into(),
        Duration::from_secs(10),
    )
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn scanned_attachments_join_search_without_repeating_items_or_exposing_text()
-> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let catalog: Value = server
        .create_type(
            &admin.token,
            &json!({"name":"Parts","fields":[{"key":"sku","type":"text"}]}),
        )
        .await?;
    let item: Value = server
        .create(
            &admin.token,
            "instructions",
            &json!({
                "title": "Assembly", "content": {"format": "json", "value": {"sku": "A1"}},
                "content_type": {"id": catalog["id"], "version": 1}
            }),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut text = b"# Rackbrace mounting\nfastener torque".to_vec();
    text.resize(256 * 1024 - 1, b' ');
    text.extend_from_slice("é afterlimit".as_bytes());
    let asset = server
        .upload(&admin.token, &item["id"], "rackbrace.md", &text)
        .await?;
    let id = asset["id"].as_str().unwrap();
    let extraction = format!("/v1/assets/{id}/extraction");
    let filename = "/v1/items?q=rackbrace";
    let phrase = "/v1/items?q=%22fastener%20torque%22";
    let worker = extractor()?;

    assert!(!worker.run_one(&server.pool, &server.storage).await?);
    assert_eq!(
        server
            .request(Method::GET, &extraction, &reader.token)
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        server.get_json(&reader.token, filename).await?["items"],
        json!([])
    );

    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, text);
    assert_eq!(
        server.get_json(&reader.token, extraction.as_str()).await?["status"],
        "pending"
    );
    assert_eq!(
        server.get_json(&reader.token, filename).await?["items"][0]["id"],
        item["id"]
    );
    assert_eq!(
        server.get_json(&reader.token, phrase).await?["items"],
        json!([])
    );

    let (first, second) = tokio::try_join!(
        worker.run_one(&server.pool, &server.storage),
        worker.run_one(&server.pool, &server.storage),
    )?;
    assert_ne!(first, second);
    assert_eq!(
        server.get_json(&reader.token, phrase).await?["items"][0]["id"],
        item["id"]
    );
    assert_eq!(
        server
            .get_json(&reader.token, "/v1/items?q=afterlimit")
            .await?["items"],
        json!([])
    );

    let info = server.get_json(&reader.token, &extraction).await?;
    assert_eq!(info["format"], "text");
    assert_eq!(info["truncated"], true);
    assert!(info.get("text").is_none());
    let with_text = format!("{extraction}?include_text=true");
    assert_eq!(
        server
            .client
            .get(format!("{}{with_text}", server.url))
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let response = server
        .request(Method::GET, &with_text, &reader.token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(response.headers()["cache-control"], "no-store");
    let response: Value = response.json().await?;
    assert_eq!(
        response["text"].as_str().unwrap().as_bytes(),
        &text[..256 * 1024 - 1]
    );
    let mcp = server
        .tool(
            &reader.token,
            "get_asset_extraction",
            json!({"id": id, "include_text": true}),
        )
        .await?;
    assert_eq!(mcp["result"]["structuredContent"], response);

    let other: Value = server
        .create(&admin.token, "part", &note("Rackbrace", "Bracket"))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let filtered = server
        .tool(
            &reader.token,
            "list_items",
            json!({"q": "rackbrace", "content_type_id": catalog["id"], "limit": 1}),
        )
        .await?;
    assert_eq!(
        filtered["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        filtered["result"]["structuredContent"]["items"][0]["id"],
        item["id"]
    );
    assert_eq!(
        filtered["result"]["structuredContent"]["next_cursor"],
        Value::Null
    );
    let first = server
        .get_json(&reader.token, &format!("{filename}&limit=1"))
        .await?;
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = server
        .get_json(
            &reader.token,
            &format!("{filename}&limit=1&cursor={cursor}"),
        )
        .await?;
    let mut ids = [
        first["items"][0]["id"].as_str().unwrap(),
        second["items"][0]["id"].as_str().unwrap(),
    ];
    ids.sort_unstable();
    let mut expected = [item["id"].as_str().unwrap(), other["id"].as_str().unwrap()];
    expected.sort_unstable();
    assert_eq!(ids, expected);
    assert_eq!(second["next_cursor"], Value::Null);
    Ok(())
}

fn pdf_fixture() -> anyhow::Result<Vec<u8>> {
    pdf_with_scan(None)
}

fn pdf_with_scan(image: Option<&[u8]>) -> anyhow::Result<Vec<u8>> {
    let stream = "BT /F1 14 Tf 40 200 Td (Calibration parallax) Tj ET\n";
    let mut objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ].map(String::into_bytes).to_vec();
    if let Some(image) = image {
        let size = imagesize::blob_size(image)?;
        let height = 220.0 * size.height as f64 / size.width as f64;
        let placement = format!("q 220 0 0 {height} 40 130 cm /Scan Do Q\n");
        objects[1] = b"<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>".to_vec();
        objects.push(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 7 0 R /Resources << /XObject << /Scan 8 0 R >> >> >>".to_vec());
        objects.push(
            format!(
                "<< /Length {} >>\nstream\n{placement}endstream",
                placement.len()
            )
            .into_bytes(),
        );
        let mut scanned = format!(
            "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            size.width, size.height, image.len()
        ).into_bytes();
        scanned.extend_from_slice(image);
        scanned.extend_from_slice(b"\nendstream");
        objects.push(scanned);
    }
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        writeln!(pdf, "{} 0 obj", index + 1)?;
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    write!(pdf, "xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1)?;
    for offset in offsets {
        writeln!(pdf, "{offset:010} 00000 n ")?;
    }
    writeln!(
        pdf,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF",
        objects.len() + 1
    )?;
    Ok(pdf)
}

fn docx_fixture() -> anyhow::Result<Vec<u8>> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    archive.start_file("word/document.xml", options)?;
    archive.write_all(br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Cross</w:t></w:r><w:r><w:t>section torque</w:t></w:r></w:p></w:body></w:document>"#)?;
    Ok(archive.finish()?.into_inner())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and Poppler"]
async fn pdf_docx_and_plain_text_are_extracted_and_searchable() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let item: Value = server
        .create(&admin.token, "documents", &note("Documents", "Manuals"))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let worker = extractor()?;
    for (filename, bytes, format, extracted) in [
        ("drawing.pdf", pdf_fixture()?, "pdf", "Calibration parallax"),
        (
            "drawing.docx",
            docx_fixture()?,
            "docx",
            "Crosssection torque",
        ),
        (
            "drawing.txt",
            b"Galvanized flange".to_vec(),
            "text",
            "Galvanized flange",
        ),
    ] {
        let asset = server
            .upload(&admin.token, &item["id"], filename, &bytes)
            .await?;
        let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
        assert!(scanner.scan_one(&server.pool, &server.storage).await?);
        assert_eq!(received.await??, bytes);
        assert!(worker.run_one(&server.pool, &server.storage).await?);
        let id = asset["id"].as_str().unwrap();
        let info = server
            .get_json(
                &admin.token,
                &format!("/v1/assets/{id}/extraction?include_text=true"),
            )
            .await?;
        assert_eq!(info["status"], "ready", "{filename}: {info}");
        assert_eq!(info["format"], format);
        assert_eq!(info["text"].as_str().unwrap().trim(), extracted);
        let results = server
            .tool(
                &admin.token,
                "list_items",
                json!({"q": format!("\"{extracted}\"")}),
            )
            .await?;
        assert_eq!(
            results["result"]["structuredContent"]["items"][0]["id"],
            item["id"]
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database, libvips, and ExifTool"]
async fn embedded_image_metadata_preserves_namespaces_and_reaches_search() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let image = image_fixture(&server, 12, 12, "jpg").await?;
    let status = tokio::process::Command::new(exiftool_executable())
        .args([
            "-overwrite_original",
            "-EXIF:Artist=Anthracite",
            "-EXIF:DateTimeOriginal=2024:02:29 16:02:00",
            "-EXIF:Make=Stowpot",
            "-EXIF:Model=Test Camera",
            "-IPTC:Keywords=Tourmaline",
            "-XMP-dc:Description=Phosphorescence",
        ])
        .arg(&image)
        .status()
        .await?;
    anyhow::ensure!(
        status.success(),
        "ExifTool could not write the image fixture"
    );
    let bytes = tokio::fs::read(image).await?;
    let asset = server.quarantine(&admin.token, &bytes).await?;
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, bytes);
    assert!(extractor()?.run_one(&server.pool, &server.storage).await?);
    let id = asset["id"].as_str().unwrap();
    let info = server
        .get_json(&admin.token, &format!("/v1/assets/{id}/extraction"))
        .await?;
    assert_eq!(info["status"], "ready", "{info}");
    assert_eq!(info["format"], "image");
    let metadata = info["metadata"].as_object().unwrap();
    assert_eq!(metadata["EXIF:IFD0:Artist"], "Anthracite");
    assert_eq!(metadata["IPTC:Keywords"], "Tourmaline");
    assert_eq!(metadata["XMP:XMP-dc:Description"], "Phosphorescence");
    let normalized = json!({
        "author": "Anthracite",
        "capture_date": "2024-02-29",
        "camera_make": "Stowpot",
        "camera_model": "Test Camera",
    });
    assert_eq!(info["normalized_metadata"], normalized);
    let extraction = server
        .tool(&admin.token, "get_asset_extraction", json!({"id": id}))
        .await?;
    assert_eq!(
        extraction["result"]["structuredContent"]["normalized_metadata"],
        normalized
    );
    assert!(metadata.keys().all(|key| key.starts_with("EXIF:")
        || key.starts_with("IPTC:")
        || key.starts_with("XMP:")));
    for term in ["anthracite", "tourmaline", "phosphorescence"] {
        let page = server
            .get_json(&admin.token, &format!("/v1/items?q={term}"))
            .await?;
        assert_eq!(page["items"][0]["id"], asset["item_id"]);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn upgrading_backfills_each_existing_search_document() -> anyhow::Result<()> {
    let url = isolated_database().await?;
    let old = sqlx::PgPool::connect(url.as_str()).await?;
    sqlx::migrate!().run_to(15, &old).await?;
    let server = TestServer::with_pool(old.clone()).await?;
    let admin = server.bootstrap().await?;
    let item: Value = server
        .create(
            &admin.token,
            "search-upgrade-item",
            &note("Existing item", "legacyrevision"),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let bytes = b"legacyextraction";
    let asset = server
        .upload(&admin.token, &item["id"], "legacyfilename.txt", bytes)
        .await?;
    let asset_id = Uuid::parse_str(asset["id"].as_str().unwrap())?;
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, bytes);
    assert!(extractor()?.run_one(&server.pool, &server.storage).await?);
    let ocr = sqlx::query(
        "UPDATE asset_ocr SET status = 'ready', recognized_text = 'legacyocr',
             search_document = to_tsvector('simple', 'legacyocr') WHERE asset_id = $1",
    )
    .bind(asset_id)
    .execute(&old)
    .await?;
    assert_eq!(ocr.rows_affected(), 1);

    connect_database(Some(url.as_str())).await?.close().await;
    for term in [
        "legacyrevision",
        "legacyfilename",
        "legacyextraction",
        "legacyocr",
    ] {
        let response = server
            .get_json(&admin.token, &format!("/v1/items?q={term}"))
            .await?;
        assert_eq!(response["items"][0]["id"], item["id"]);
    }
    let across_documents = server
        .get_json(&admin.token, "/v1/items?q=legacyrevision%20legacyocr")
        .await?;
    assert_eq!(across_documents["items"], json!([]));
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn upgrading_queues_previously_cleared_files_for_extraction() -> anyhow::Result<()> {
    let url = isolated_database().await?;
    let old = sqlx::PgPool::connect(url.as_str()).await?;
    sqlx::migrate!().run_to(7, &old).await?;
    let server = TestServer::with_pool(old.clone()).await?;
    let admin = server.bootstrap().await?;
    let cms: Uuid = sqlx::query_scalar("SELECT id FROM workspaces")
        .fetch_one(&old)
        .await?;
    let item = Uuid::now_v7();
    let id = Uuid::now_v7();
    let mut transaction = old.begin().await?;
    sqlx::query("INSERT INTO items (workspace_id, id, current_revision) VALUES ($1, $2, 1)")
        .bind(cms)
        .bind(item)
        .execute(&mut *transaction)
        .await?;
    sqlx::query(r#"INSERT INTO item_revisions (workspace_id, item_id, revision, title, content, tags, search_document)
        VALUES ($1, $2, 1, 'Existing', '{"format":"markdown","value":"Manual"}', ARRAY[]::text[], to_tsvector('simple','Manual'))"#)
        .bind(cms).bind(item).execute(&mut *transaction).await?;
    let text = b"Documentation predating the extraction worker";
    sqlx::query("INSERT INTO assets (workspace_id, id, item_id, storage_location, filename, size_bytes, uploaded_bytes, status, sha256)
        VALUES ($1,$2,$3,'default','notes.txt',$4,$4,'ready',$5)")
        .bind(cms).bind(id).bind(item).bind(text.len() as i64).bind(Sha256::digest(text).to_vec())
        .execute(&mut *transaction).await?;
    transaction.commit().await?;
    tokio::fs::write(
        server
            .storage_root
            .path()
            .join("default")
            .join(format!("{id}.staged")),
        text,
    )
    .await?;

    connect_database(Some(url.as_str())).await?;
    let path = format!("/v1/assets/{id}/extraction");
    assert_eq!(
        server.get_json(&admin.token, &path).await?["status"],
        "pending"
    );
    assert!(extractor()?.run_one(&server.pool, &server.storage).await?);
    let page = server
        .get_json(&admin.token, "/v1/items?q=predating")
        .await?;
    assert_eq!(page["items"][0]["id"], item.to_string());
    assert_eq!(
        server.get_json(&admin.token, &path).await?["ocr"]["status"],
        "pending"
    );
    assert!(ocr_worker()?.run_one(&server.pool, &server.storage).await?);
    assert_eq!(
        server.get_json(&admin.token, &path).await?["ocr"]["status"],
        "unsupported"
    );
    Ok(())
}

fn ocr_worker() -> anyhow::Result<OcrWorker> {
    OcrWorker::new(OcrConfig {
        tesseract: std::env::var_os("STOWPOT_TESSERACT")
            .unwrap_or_else(|| "tesseract".into())
            .into(),
        pdftotext: std::env::var_os("STOWPOT_PDFTOTEXT")
            .unwrap_or_else(|| "pdftotext".into())
            .into(),
        pdftoppm: std::env::var_os("STOWPOT_PDFTOPPM")
            .unwrap_or_else(|| "pdftoppm".into())
            .into(),
        languages: "eng".into(),
        tessdata: std::env::var_os("STOWPOT_TESSDATA").map(Into::into),
        timeout: Duration::from_secs(30),
    })
}

async fn scanned_word_fixture(server: &TestServer, word: &str) -> anyhow::Result<Vec<u8>> {
    let root = server.storage_root.path();
    let mask = root.join("mask.png");
    let inverted = root.join("inverted.png");
    let output = root.join("ocr.jpg");
    let status = tokio::process::Command::new(vips_executable())
        .arg("text")
        .arg(&mask)
        .args([word, "--font", "sans 64", "--dpi", "96"])
        .status()
        .await?;
    anyhow::ensure!(status.success(), "libvips text failed");
    let size = imagesize::size(&mask)?;
    let status = tokio::process::Command::new(vips_executable())
        .arg("invert")
        .arg(&mask)
        .arg(&inverted)
        .status()
        .await?;
    anyhow::ensure!(status.success(), "libvips invert failed");
    let status = tokio::process::Command::new(vips_executable())
        .arg("embed")
        .arg(&inverted)
        .arg(&output)
        .args([
            "50",
            "60",
            &(size.width + 100).to_string(),
            &(size.height + 120).to_string(),
            "--extend=white",
        ])
        .status()
        .await?;
    anyhow::ensure!(status.success(), "libvips embed failed");
    Ok(tokio::fs::read(output).await?)
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and Poppler"]
async fn password_protected_pdf_reports_distinct_extraction_and_ocr_failure() -> anyhow::Result<()>
{
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let item: Value = server
        .create(
            &admin.token,
            "pdf-password-status",
            &note("PDF status", "Fixtures"),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let extraction = extractor()?;
    let ocr = ocr_worker()?;
    for (filename, bytes, failure) in [
        (
            "locked.pdf",
            include_bytes!("fixtures/password-required.pdf").as_slice(),
            "password_required",
        ),
        (
            "damaged.pdf",
            b"%PDF-1.4\nno valid objects".as_slice(),
            "invalid_document",
        ),
    ] {
        let asset = server
            .upload(&admin.token, &item["id"], filename, bytes)
            .await?;
        let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
        assert!(scanner.scan_one(&server.pool, &server.storage).await?);
        assert_eq!(received.await??, bytes);
        assert!(extraction.run_one(&server.pool, &server.storage).await?);
        assert!(ocr.run_one(&server.pool, &server.storage).await?);
        let id = asset["id"].as_str().unwrap();
        let result = server
            .get_json(
                &admin.token,
                &format!("/v1/assets/{id}/extraction?include_text=true"),
            )
            .await?;
        assert_eq!(result["status"], "failed");
        assert_eq!(result["failure"], failure);
        assert_eq!(result["ocr"]["status"], "failed");
        assert_eq!(result["ocr"]["failure"], failure);
        assert!(result.get("text").is_none());
        let tool = server
            .tool(
                &admin.token,
                "get_asset_extraction",
                json!({"id": id, "include_text": true}),
            )
            .await?;
        assert_eq!(tool["result"]["structuredContent"], result);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn password_protected_docx_reports_a_password_requirement() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let item: Value = server
        .create(
            &admin.token,
            "docx-password-status",
            &note("DOCX status", "Fixture"),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let bytes = include_bytes!("fixtures/password-required.docx");
    let asset = server
        .upload(&admin.token, &item["id"], "locked.docx", bytes)
        .await?;
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, bytes.as_slice());
    assert!(extractor()?.run_one(&server.pool, &server.storage).await?);
    let id = asset["id"].as_str().unwrap();
    let result = server
        .get_json(
            &admin.token,
            &format!("/v1/assets/{id}/extraction?include_text=true"),
        )
        .await?;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["failure"], "password_required");
    assert!(result.get("text").is_none());
    let tool = server
        .tool(
            &admin.token,
            "get_asset_extraction",
            json!({"id": id, "include_text": true}),
        )
        .await?;
    assert_eq!(tool["result"]["structuredContent"], result);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn upgrading_retries_only_previously_unsupported_docx() -> anyhow::Result<()> {
    let url = isolated_database().await?;
    let old = sqlx::PgPool::connect(url.as_str()).await?;
    sqlx::migrate!().run_to(20, &old).await?;
    let server = TestServer::with_pool(old.clone()).await?;
    let admin = server.bootstrap().await?;
    let item: Value = server
        .create(
            &admin.token,
            "docx-upgrade",
            &note("Existing uploads", "Fixture"),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut ids = Vec::new();
    for (name, bytes) in [
        (
            "existing.DOCX",
            include_bytes!("fixtures/password-required.docx").as_slice(),
        ),
        ("existing.bin", b"unrecognized".as_slice()),
    ] {
        let asset = server
            .upload(&admin.token, &item["id"], name, bytes)
            .await?;
        let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
        assert!(scanner.scan_one(&server.pool, &server.storage).await?);
        assert_eq!(received.await??, bytes);
        let id = Uuid::parse_str(asset["id"].as_str().unwrap())?;
        sqlx::query("UPDATE asset_extractions SET status = 'unsupported' WHERE asset_id = $1")
            .bind(id)
            .execute(&old)
            .await?;
        ids.push(id);
    }
    let upgraded = connect_database(Some(url.as_str())).await?;
    assert!(extractor()?.run_one(&upgraded, &server.storage).await?);
    assert!(!extractor()?.run_one(&upgraded, &server.storage).await?);
    let response = server
        .get_json(&admin.token, &format!("/v1/assets/{}/extraction", ids[0]))
        .await?;
    assert_eq!(response["failure"], "password_required");
    let other = server
        .get_json(&admin.token, &format!("/v1/assets/{}/extraction", ids[1]))
        .await?;
    assert_eq!(other["status"], "unsupported");
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database, libvips and Tesseract"]
async fn photo_ocr_is_independent_of_embedded_extraction_and_private() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let image = scanned_word_fixture(&server, "PALIMPSEST").await?;
    let asset = server.quarantine(&admin.token, &image).await?;
    let id = asset["id"].as_str().unwrap();
    let path = format!("/v1/assets/{id}/extraction");
    let search = "/v1/items?q=palimpsest";
    let worker = ocr_worker()?;
    assert!(!worker.run_one(&server.pool, &server.storage).await?);
    assert_eq!(
        server.get_json(&reader.token, search).await?["items"],
        json!([])
    );

    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, image);
    assert_eq!(
        server.get_json(&reader.token, &path).await?["ocr"]["status"],
        "pending"
    );

    let (first, second) = tokio::try_join!(
        worker.run_one(&server.pool, &server.storage),
        worker.run_one(&server.pool, &server.storage)
    )?;
    assert_ne!(first, second);
    let info = server.get_json(&reader.token, &path).await?;
    assert_eq!(info["status"], "pending");
    assert_eq!(
        info["ocr"],
        json!({"status":"ready","pages_processed":1,"truncated":false})
    );
    assert_eq!(
        server.get_json(&reader.token, search).await?["items"][0]["id"],
        asset["item_id"]
    );
    let text_path = format!("{path}?include_text=true");
    let denied = server
        .client
        .get(format!("{}{text_path}", server.url))
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let rest = server.get_json(&reader.token, &text_path).await?;
    assert_eq!(rest["ocr"]["text"].as_str().unwrap().trim(), "PALIMPSEST");
    let mcp = server
        .tool(
            &reader.token,
            "get_asset_extraction",
            json!({"id": id, "include_text": true}),
        )
        .await?;
    assert_eq!(mcp["result"]["structuredContent"], rest);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database, libvips, Poppler and Tesseract"]
async fn a_mixed_pdf_indexes_embedded_and_recognized_pages() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let image = scanned_word_fixture(&server, "MICROSCOPE").await?;
    let pdf = pdf_with_scan(Some(&image))?;
    let asset = server.quarantine(&admin.token, &pdf).await?;
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, pdf);
    assert!(extractor()?.run_one(&server.pool, &server.storage).await?);
    assert!(ocr_worker()?.run_one(&server.pool, &server.storage).await?);
    let id = asset["id"].as_str().unwrap();
    let info = server
        .get_json(
            &admin.token,
            &format!("/v1/assets/{id}/extraction?include_text=true"),
        )
        .await?;
    assert_eq!(
        info["text"].as_str().unwrap().trim(),
        "Calibration parallax"
    );
    assert_eq!(info["ocr"]["status"], "ready", "{info}");
    assert_eq!(info["ocr"]["pages_processed"], 1);
    assert_eq!(info["ocr"]["text"].as_str().unwrap().trim(), "MICROSCOPE");
    for term in ["parallax", "microscope"] {
        let result = server
            .tool(&admin.token, "list_items", json!({"q": term}))
            .await?;
        assert_eq!(
            result["result"]["structuredContent"]["items"][0]["id"],
            asset["item_id"]
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn folder_import_resumes_a_committed_chunk_and_rejects_changed_source_bytes()
-> anyhow::Result<()> {
    use axum::{extract::Request, middleware::Next, response::IntoResponse};
    use std::{
        io::Seek,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    const FIRST_CHUNK: usize = 8 * 1024 * 1024;
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let stop_after_first = Arc::new(AtomicBool::new(true));
    let interrupted = stop_after_first.clone();
    let app = router(server.pool.clone(), server.storage.clone()).layer(axum::middleware::from_fn(
        move |request: Request, next: Next| {
            let fail = interrupted.load(Ordering::Relaxed)
                && request.method() == Method::PATCH
                && request
                    .headers()
                    .get("upload-offset")
                    .is_some_and(|offset| offset != "0");
            async move {
                if fail {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                next.run(request).await
            }
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let proxy = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let temp = tempfile::tempdir()?;
    let source = temp.path().join("source");
    let session = temp.path().join("session");
    let nested = source.join("work orders");
    std::fs::create_dir_all(&nested)?;
    let document = nested.join("report.txt");
    // Interruption must occur after a full API-sized chunk has been committed.
    let mut contents = vec![b'a'; FIRST_CHUNK];
    contents.extend_from_slice(b"tail");
    std::fs::write(&document, &contents)?;
    let mtime = document.metadata()?.modified()?;

    let command = || {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_stowpot-import"));
        command
            .arg(&source)
            .arg("--session")
            .arg(&session)
            .args([
                "--url",
                &url,
                "--storage-location",
                "archive",
                "--jobs",
                "2",
            ])
            .env("STOWPOT_TOKEN", &admin.token);
        command
    };
    let first = command().output().await?;
    assert!(!first.status.success());
    let first_stdout = std::str::from_utf8(&first.stdout)?;
    assert!(
        first_stdout.contains("upload chunk returned HTTP 503"),
        "{first_stdout}"
    );
    let interrupted_summary: Value = serde_json::from_str(first_stdout.lines().last().unwrap())?;
    let import_id = interrupted_summary["session_id"].as_str().unwrap();
    let import_path = format!("/v1/imports/{import_id}");
    let import_files_path = format!("{import_path}/files");
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let listing = server.get_json(&admin.token, "/v1/items").await?;
    let item_id = listing["items"][0]["id"].as_str().unwrap();
    let path = format!("/v1/items/{item_id}");
    let captured = server.get_json(&admin.token, &path).await?;
    assert_eq!(
        captured["content"]["value"]["source_path"],
        "work orders/report.txt"
    );
    assert!(captured["content_type"].is_null());
    let assets_path = format!("{path}/assets");
    let initial = server.get_json(&admin.token, &assets_path).await?;
    let asset = &initial["items"][0];
    assert_eq!(asset["status"], "uploading");
    assert_eq!(asset["uploaded_bytes"], FIRST_CHUNK);
    let asset_id = asset["id"].as_str().unwrap();
    let active = server.get_json(&reader.token, &import_path).await?;
    assert_eq!(active["uploading_files"], 1);
    assert_eq!(active["uploaded_bytes"], FIRST_CHUNK);
    assert_eq!(active["total_bytes"], contents.len());
    let files = server.get_json(&reader.token, &import_files_path).await?;
    assert_eq!(files["items"][0]["relative_path"], "work orders/report.txt");
    assert_eq!(files["items"][0]["asset_id"], asset_id);
    assert_eq!(files["items"][0]["status"], "uploading");
    assert_eq!(
        server
            .request(Method::PUT, &import_files_path, &reader.token)
            .json(&json!({"relative_path":"work orders/report.txt", "asset_id":asset_id}))
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    stop_after_first.store(false, Ordering::Relaxed);

    let held = temp.path().join("held.txt");
    std::fs::rename(&document, &held)?;
    let missing = command().output().await?;
    assert!(!missing.status.success());
    assert!(std::str::from_utf8(&missing.stdout)?.contains("unfinished upload source is missing"));
    std::fs::rename(&held, &document)?;

    let overwrite_tail = |tail: &[u8]| -> anyhow::Result<()> {
        let mut file = std::fs::OpenOptions::new().write(true).open(&document)?;
        file.seek(std::io::SeekFrom::Start(FIRST_CHUNK as u64))?;
        file.write_all(tail)?;
        file.set_modified(mtime)?;
        Ok(())
    };
    overwrite_tail(b"oops")?;
    let changed = command().output().await?;
    assert!(!changed.status.success());
    assert!(
        std::str::from_utf8(&changed.stdout)?
            .contains("source bytes changed since the upload snapshot")
    );
    let still_pending = server
        .get_json(&admin.token, &format!("/v1/assets/{asset_id}"))
        .await?;
    assert_eq!(still_pending["uploaded_bytes"], FIRST_CHUNK);

    overwrite_tail(b"tail")?;
    std::fs::write(source.join("empty.txt"), b"")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&document, source.join("link.txt"))?;
    let finished = command().output().await?;
    anyhow::ensure!(
        finished.status.success(),
        "import failed: {}",
        String::from_utf8_lossy(&finished.stdout)
    );
    let events = std::str::from_utf8(&finished.stdout)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let report = events
        .iter()
        .find(|event| event["asset_id"] == asset_id)
        .unwrap();
    assert_eq!(report["resumed_from"], FIRST_CHUNK);
    assert_eq!(report["status"], "quarantined");
    assert_eq!(events.last().unwrap()["processing_files"], 2);
    assert_eq!(events.last().unwrap()["uploaded_bytes"], contents.len());
    #[cfg(unix)]
    assert_eq!(events.last().unwrap()["skipped_entries"], 1);

    // Keep the v1 checkpoints and server assets even after removing a completed source file.
    std::fs::remove_file(source.join("empty.txt"))?;
    sqlx::query("DELETE FROM import_sessions WHERE id = $1")
        .bind(Uuid::parse_str(import_id)?)
        .execute(&server.pool)
        .await?;
    let again = command().output().await?;
    assert!(again.status.success());
    let summary = server.get_json(&reader.token, &import_path).await?;
    assert_eq!(summary["total_files"], 2);
    assert_eq!(summary["processing_files"], 2);
    assert_eq!(summary["uploaded_bytes"], contents.len());
    let tool_summary = server
        .tool(&reader.token, "get_import", json!({"id":import_id}))
        .await?;
    assert_eq!(tool_summary["result"]["structuredContent"], summary);
    let first_page = server
        .get_json(&reader.token, &format!("{import_files_path}?limit=1"))
        .await?;
    let cursor = first_page["next_cursor"].as_str().unwrap();
    let second_page = server
        .tool(
            &reader.token,
            "list_import_files",
            json!({"id":import_id,"cursor":cursor,"limit":1}),
        )
        .await?;
    let remaining = &second_page["result"]["structuredContent"];
    assert_eq!(first_page["items"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["items"].as_array().unwrap().len(), 1);
    assert_ne!(
        first_page["items"][0]["asset_id"],
        remaining["items"][0]["asset_id"]
    );
    assert!(remaining["next_cursor"].is_null());
    assert_eq!(
        server
            .request(Method::PUT, &import_files_path, &admin.token)
            .json(&json!({"relative_path":"../private.txt","asset_id":asset_id}))
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server
            .request(Method::PUT, &import_files_path, &admin.token)
            .json(&json!({"relative_path":"another.txt","asset_id":asset_id}))
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    let listing = server.get_json(&admin.token, "/v1/items").await?;
    assert_eq!(listing["items"].as_array().unwrap().len(), 2);
    let assets = server.get_json(&admin.token, &assets_path).await?;
    assert_eq!(assets["items"].as_array().unwrap().len(), 1);
    assert_eq!(assets["items"][0]["id"], asset_id);
    let file = server
        .storage_root
        .path()
        .join("archive")
        .join(format!("{asset_id}.staged"));
    assert_eq!(std::fs::read(file)?, contents);
    proxy.abort();
    Ok(())
}

fn ffmpeg_executable() -> PathBuf {
    std::env::var_os("STOWPOT_FFMPEG")
        .unwrap_or_else(|| "ffmpeg".into())
        .into()
}

fn audio_worker(ffmpeg: PathBuf) -> anyhow::Result<AudioTranscoder> {
    AudioTranscoder::new(
        ffmpeg,
        std::env::var_os("STOWPOT_FFPROBE")
            .unwrap_or_else(|| "ffprobe".into())
            .into(),
        Duration::from_secs(20),
    )
}

async fn wave_fixture(server: &TestServer, channels: u32) -> anyhow::Result<Vec<u8>> {
    let output = server
        .storage_root
        .path()
        .join(format!("audio-{channels}.wav"));
    let status = tokio::process::Command::new(ffmpeg_executable())
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=0.25",
            "-ac",
            &channels.to_string(),
            "-c:a",
            "pcm_s16le",
            "-metadata",
            "title=private label",
        ])
        .arg(&output)
        .status()
        .await?;
    anyhow::ensure!(status.success(), "FFmpeg could not generate a WAV fixture");
    Ok(tokio::fs::read(output).await?)
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and FFmpeg"]
async fn audio_renditions_preserve_mono_downmix_surround_and_support_private_ranges()
-> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let worker = audio_worker(ffmpeg_executable())?;
    for (source_channels, output_channels) in [(1, 1), (6, 2)] {
        let wav = wave_fixture(&server, source_channels).await?;
        let asset = server.quarantine(&admin.token, &wav).await?;
        let id = asset["id"].as_str().unwrap();
        let metadata = format!("/v1/assets/{id}/audio");
        let playback = format!("{metadata}/content");
        assert_eq!(
            server
                .request(Method::GET, &metadata, &reader.token)
                .send()
                .await?
                .status(),
            StatusCode::CONFLICT
        );
        assert!(!worker.run_one(&server.pool, &server.storage).await?);
        let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
        assert!(scanner.scan_one(&server.pool, &server.storage).await?);
        assert_eq!(received.await??, wav);
        let pending = server.get_json(&reader.token, &metadata).await?;
        assert_eq!(pending["status"], "pending");
        assert!(pending.get("href").is_none());
        assert_eq!(
            server
                .request(Method::GET, &playback, &reader.token)
                .send()
                .await?
                .status(),
            StatusCode::CONFLICT
        );
        let (first, second) = tokio::try_join!(
            worker.run_one(&server.pool, &server.storage),
            worker.run_one(&server.pool, &server.storage),
        )?;
        assert_ne!(first, second);

        let info = server.get_json(&reader.token, &metadata).await?;
        assert_eq!(info["status"], "ready", "{info}");
        assert_eq!(info["channels"], output_channels);
        assert_eq!(info["href"], playback);
        assert!((240..=280).contains(&info["duration_ms"].as_u64().unwrap()));
        assert_eq!(
            Uuid::parse_str(info["rendition_id"].as_str().unwrap())?.get_version_num(),
            7
        );

        for path in [&metadata, &playback] {
            assert_eq!(
                server
                    .client
                    .get(format!("{}{path}", server.url))
                    .send()
                    .await?
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let audio = server
            .request(Method::GET, &playback, &reader.token)
            .send()
            .await?
            .error_for_status()?;
        assert_eq!(audio.headers()["content-type"], "audio/mp4");
        assert_eq!(audio.headers()["content-disposition"], "inline");
        assert_eq!(audio.headers()["cache-control"], "no-store");
        let bytes = audio.bytes().await?;
        assert_eq!(info["size_bytes"], bytes.len());
        let moov = bytes.windows(4).position(|bytes| bytes == b"moov").unwrap();
        let mdat = bytes.windows(4).position(|bytes| bytes == b"mdat").unwrap();
        assert!(moov < mdat);
        assert!(bytes.windows(4).any(|bytes| bytes == b"mp4a"));
        assert!(!bytes.windows(13).any(|bytes| bytes == b"private label"));
        let response = server
            .request(Method::GET, &playback, &reader.token)
            .header("Range", "bytes=32-63")
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            response.headers()["content-range"],
            format!("bytes 32-63/{}", bytes.len())
        );
        assert_eq!(response.bytes().await?, &bytes[32..64]);
        let result = server
            .tool(&reader.token, "get_asset_audio", json!({"id": id}))
            .await?;
        assert_eq!(result["result"]["structuredContent"], info);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and FFmpeg"]
async fn non_audio_payloads_cannot_produce_a_playback_rendition() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let path = server.storage_root.path().join("clip.mp4");
    let status = tokio::process::Command::new(ffmpeg_executable())
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=s=32x32:d=0.25",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=0.25",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
        ])
        .arg(&path)
        .status()
        .await?;
    anyhow::ensure!(
        status.success(),
        "FFmpeg could not generate an audio/video fixture"
    );
    let clip = tokio::fs::read(path).await?;
    let worker = audio_worker(ffmpeg_executable())?;
    for bytes in [
        &clip[..],
        b"#EXTM3U\n#EXTINF:5\nhttps://media.invalid/example.wav\n",
    ] {
        let asset = server.quarantine(&admin.token, bytes).await?;
        let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
        assert!(scanner.scan_one(&server.pool, &server.storage).await?);
        assert_eq!(received.await??, bytes);
        assert_eq!(
            worker.run_one(&server.pool, &server.storage).await?,
            bytes == clip
        );
        let id = asset["id"].as_str().unwrap();
        let metadata = format!("/v1/assets/{id}/audio");
        let info = server.get_json(&admin.token, &metadata).await?;
        assert_eq!(info["status"], "unsupported", "{info}");
        assert!(info.get("href").is_none());
        assert_eq!(
            server
                .request(Method::GET, &format!("{metadata}/content"), &admin.token)
                .send()
                .await?
                .status(),
            StatusCode::CONFLICT
        );
    }
    Ok(())
}

fn video_worker() -> anyhow::Result<VideoTranscoder> {
    VideoTranscoder::new(
        ffmpeg_executable(),
        std::env::var_os("STOWPOT_FFPROBE")
            .unwrap_or_else(|| "ffprobe".into())
            .into(),
        Duration::from_secs(30),
    )
}

async fn video_fixture(
    server: &TestServer,
    size: &str,
    seconds: &str,
    audio: bool,
) -> anyhow::Result<PathBuf> {
    let path = server.storage_root.path().join(format!("video-{size}.mp4"));
    let mut command = tokio::process::Command::new(ffmpeg_executable());
    command.args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c=blue:s={size}:r=8:d={seconds}"),
    ]);
    if audio {
        command.args([
            "-f",
            "lavfi",
            "-i",
            &format!("sine=duration={seconds}"),
            "-c:a",
            "aac",
        ]);
    }
    let status = command
        .args([
            "-c:v",
            "libx264",
            "-threads",
            "2",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&path)
        .status()
        .await?;
    anyhow::ensure!(
        status.success(),
        "FFmpeg could not generate a video fixture"
    );
    Ok(path)
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and FFmpeg"]
async fn private_hls_uses_source_dimensions_and_requires_auth_on_every_part() -> anyhow::Result<()>
{
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let source = video_fixture(&server, "320x240", "5", true).await?;
    let bytes = tokio::fs::read(source).await?;
    let asset = server.quarantine(&admin.token, &bytes).await?;
    let id = asset["id"].as_str().unwrap();
    let metadata = format!("/v1/assets/{id}/video");
    let master = format!("{metadata}/master.m3u8");
    let worker = video_worker()?;
    assert!(!worker.run_one(&server.pool, &server.storage).await?);
    assert_eq!(
        server
            .request(Method::GET, &master, &reader.token)
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, bytes);
    assert_eq!(
        server.get_json(&reader.token, &metadata).await?["variants"],
        json!([])
    );
    let (a, b) = tokio::try_join!(
        worker.run_one(&server.pool, &server.storage),
        worker.run_one(&server.pool, &server.storage),
    )?;
    assert_ne!(a, b);
    let status = server.get_json(&reader.token, &metadata).await?;
    assert_eq!(status["status"], "ready", "{status}");
    assert_eq!(status["href"], master);
    let variant = &status["variants"][0];
    assert_eq!(variant["tier"], "source");
    assert_eq!(variant["width"], 320);
    assert_eq!(variant["height"], 240);
    let variant_id = variant["id"].as_str().unwrap();
    assert_eq!(Uuid::parse_str(variant_id)?.get_version_num(), 7);

    let master_response = server
        .request(Method::GET, &master, &reader.token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        master_response.headers()["content-type"],
        "application/vnd.apple.mpegurl"
    );
    assert_eq!(master_response.headers()["cache-control"], "no-store");
    let master_text = master_response.text().await?;
    assert!(master_text.contains("RESOLUTION=320x240"));
    assert!(master_text.contains(&format!("{variant_id}/index.m3u8")));
    let variant_base = format!("{metadata}/{variant_id}");
    let playlist_path = format!("{variant_base}/index.m3u8");
    let init_path = format!("{variant_base}/init.mp4");
    let segment_path = format!("{variant_base}/seg-00001.m4s");
    let playlist = server
        .request(Method::GET, &playlist_path, &reader.token)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert!(playlist.contains("#EXT-X-MAP:URI=\"init.mp4\""));
    assert!(playlist.contains("seg-00000.m4s"));
    assert!(playlist.contains("seg-00001.m4s"));
    assert!(playlist.contains("#EXT-X-ENDLIST"));

    for route in [
        &metadata,
        &master,
        &playlist_path,
        &init_path,
        &segment_path,
    ] {
        assert_eq!(
            server
                .client
                .get(format!("{}{route}", server.url))
                .send()
                .await?
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let segment = server
        .request(Method::GET, &segment_path, &reader.token)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let seek = server
        .request(Method::GET, &segment_path, &reader.token)
        .header("Range", "bytes=-16")
        .send()
        .await?;
    assert_eq!(seek.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(seek.bytes().await?, &segment[segment.len() - 16..]);
    for part in ["seg-99999.m4s", "video.mp4"] {
        assert_eq!(
            server
                .request(
                    Method::GET,
                    &format!("{variant_base}/{part}"),
                    &reader.token
                )
                .send()
                .await?
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    let mut media = server
        .request(Method::GET, &init_path, &reader.token)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?
        .to_vec();
    media.extend_from_slice(&segment);
    let playable = server.storage_root.path().join("playable.mp4");
    tokio::fs::write(&playable, media).await?;
    let probe = tokio::process::Command::new(
        std::env::var_os("STOWPOT_FFPROBE").unwrap_or_else(|| "ffprobe".into()),
    )
    .args([
        "-v",
        "error",
        "-show_entries",
        "stream=codec_name,width,height",
        "-of",
        "json",
    ])
    .arg(&playable)
    .output()
    .await?;
    anyhow::ensure!(
        probe.status.success(),
        "returned HLS fragments could not be decoded"
    );
    let info: Value = serde_json::from_slice(&probe.stdout)?;
    assert_eq!(
        info["streams"][0],
        json!({"codec_name":"h264","width":320,"height":240})
    );
    assert_eq!(info["streams"][1], json!({"codec_name":"aac"}));
    let decoded = tokio::process::Command::new(ffmpeg_executable())
        .args(["-v", "error", "-xerror", "-i"])
        .arg(&playable)
        .args(["-map", "0:v:0", "-frames:v", "1", "-f", "framecrc", "-"])
        .output()
        .await?;
    assert!(decoded.status.success());
    assert!(
        std::str::from_utf8(&decoded.stdout)?
            .lines()
            .any(|line| !line.starts_with('#'))
    );
    let mcp = server
        .tool(&reader.token, "get_asset_video", json!({"id": id}))
        .await?;
    assert_eq!(mcp["result"]["structuredContent"], status);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and FFmpeg"]
async fn hls_ladder_adds_4k_and_respects_rotated_portrait() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let worker = video_worker()?;
    // The test encodes three real sizes from a short 4K source.
    let large = tokio::fs::read(video_fixture(&server, "3840x2160", "0.25", false).await?).await?;
    let landscape = video_fixture(&server, "1280x720", "0.25", false).await?;
    let mut portrait = tokio::fs::read(landscape).await?;
    // Write the MP4 track matrix directly so fixture creation works across FFmpeg versions.
    let track = portrait
        .windows(4)
        .position(|bytes| bytes == b"tkhd")
        .unwrap();
    let matrix = track + if portrait[track + 4] == 1 { 56 } else { 44 };
    let (matrix, _) = portrait[matrix..matrix + 36].as_chunks_mut::<4>();
    for (bytes, value) in matrix
        .iter_mut()
        .zip([0_i32, -65536, 0, 65536, 0, 0, 0, 0, 1 << 30])
    {
        *bytes = value.to_be_bytes();
    }
    for (bytes, expected) in [
        (
            large,
            vec![
                ("p720", 1280, 720),
                ("p1080", 1920, 1080),
                ("p2160", 3840, 2160),
            ],
        ),
        (portrait, vec![("p720", 720, 1280)]),
    ] {
        let asset = server.quarantine(&admin.token, &bytes).await?;
        let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
        assert!(scanner.scan_one(&server.pool, &server.storage).await?);
        assert_eq!(received.await??, bytes);
        assert!(worker.run_one(&server.pool, &server.storage).await?);
        let id = asset["id"].as_str().unwrap();
        let info = server
            .get_json(&admin.token, &format!("/v1/assets/{id}/video"))
            .await?;
        assert_eq!(info["status"], "ready", "{info}");
        let variants = info["variants"].as_array().unwrap();
        assert_eq!(variants.len(), expected.len());
        for (variant, (tier, width, height)) in variants.iter().zip(expected) {
            assert_eq!(variant["tier"], tier);
            assert_eq!(variant["width"], width);
            assert_eq!(variant["height"], height);
            let variant_id = variant["id"].as_str().unwrap();
            let base = format!("/v1/assets/{id}/video/{variant_id}");
            let playlist_path = format!("{base}/index.m3u8");
            let playlist = server
                .request(Method::GET, &playlist_path, &admin.token)
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            assert!(playlist.contains("#EXT-X-TARGETDURATION:1"));
            let init = server
                .request(Method::GET, &format!("{base}/init.mp4"), &admin.token)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await?;
            let init_path = server.storage_root.path().join("variant-init.mp4");
            tokio::fs::write(&init_path, init).await?;
            let probe = tokio::process::Command::new(
                std::env::var_os("STOWPOT_FFPROBE").unwrap_or_else(|| "ffprobe".into()),
            )
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,width,height",
                "-of",
                "json",
            ])
            .arg(init_path)
            .output()
            .await?;
            anyhow::ensure!(
                probe.status.success(),
                "cannot read encoded variant initialization file"
            );
            let stream: Value = serde_json::from_slice(&probe.stdout)?;
            assert_eq!(
                stream["streams"][0],
                json!({"codec_name":"h264","width":width,"height":height})
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and FFmpeg"]
async fn hls_keeps_the_smallest_variant_playable_when_a_higher_tier_exceeds_disk_budget()
-> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let source = video_fixture(&server, "1920x1080", "0.25", false).await?;
    let bytes = tokio::fs::read(source).await?;
    let asset = server.quarantine(&admin.token, &bytes).await?;
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, bytes);

    let ffmpeg = ffmpeg_executable();
    let ffmpeg = ffmpeg.canonicalize().unwrap_or(ffmpeg);
    let executable = ffmpeg.to_str().unwrap().replace('\'', "'\"'\"'");
    let wrapper = server.storage_root.path().join("fill-higher-tier");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nfor arg do\n case \"$arg\" in scale=1920:1080:*) dd if=/dev/zero of=seg-00000.m4s.tmp bs=1 count=1 seek=4294967296 2>/dev/null || exit 7; exec sleep 15;; esac\ndone\nexec '{executable}' \"$@\"\n"
        ),
    )?;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700))?;
    let worker = VideoTranscoder::new(
        wrapper,
        std::env::var_os("STOWPOT_FFPROBE")
            .unwrap_or_else(|| "ffprobe".into())
            .into(),
        Duration::from_secs(30),
    )?;
    assert!(worker.run_one(&server.pool, &server.storage).await?);
    let id = asset["id"].as_str().unwrap();
    let metadata = format!("/v1/assets/{id}/video");
    let info = server.get_json(&admin.token, &metadata).await?;
    assert_eq!(info["status"], "failed", "{info}");
    assert_eq!(info["failure"], "output_limit");
    assert_eq!(info["variants"].as_array().unwrap().len(), 1);
    let variant = &info["variants"][0];
    assert_eq!(variant["tier"], "p720");
    let variant_id = variant["id"].as_str().unwrap();
    let master = server
        .request(Method::GET, info["href"].as_str().unwrap(), &admin.token)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert!(master.contains(&format!("{variant_id}/index.m3u8")));
    let response = server
        .request(
            Method::GET,
            &format!("{metadata}/{variant_id}/seg-00000.m4s"),
            &admin.token,
        )
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(response.headers()["content-type"], "video/mp4");
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn lifecycle_preserves_archives_and_revokes_access_until_restore_or_purge()
-> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let item: Value = server
        .create(
            &admin.token,
            "lifecycle",
            &note("Retained catalog", "Record"),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let item_id = item["id"].as_str().unwrap();
    let text = b"Only in this attachment: sphalerite";
    let asset = server
        .upload(&admin.token, &item["id"], "records.txt", text)
        .await?;
    let id = asset["id"].as_str().unwrap();
    let path = format!("/v1/assets/{id}");
    let archive_path = format!("/v1/items/{item_id}/archive");
    let search = "/v1/items?q=sphalerite";
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, text);
    assert!(extractor()?.run_one(&server.pool, &server.storage).await?);
    assert_eq!(
        server.get_json(&reader.token, search).await?["items"][0]["id"],
        item_id
    );

    assert_eq!(
        server
            .request(Method::POST, &archive_path, &reader.token)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let archived = server
        .tool(&admin.token, "archive_item", json!({"id":item_id}))
        .await?;
    assert!(archived["result"]["structuredContent"]["archived_at"].is_string());
    assert_eq!(
        server.get_json(&reader.token, search).await?["items"],
        json!([])
    );
    let archive = server
        .get_json(&reader.token, &format!("{search}&archived=true"))
        .await?;
    assert_eq!(archive["items"][0]["id"], item_id);
    assert_eq!(
        server
            .get_json(&reader.token, &format!("/v1/items/{item_id}?revision=1"))
            .await?["revision"],
        1
    );
    server
        .request(Method::DELETE, &archive_path, &admin.token)
        .send()
        .await?
        .error_for_status()?;

    let trashed: Value = server
        .request(Method::DELETE, &path, &admin.token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let deadline = chrono::DateTime::parse_from_rfc3339(trashed["purge_at"].as_str().unwrap())?;
    let removed = chrono::DateTime::parse_from_rfc3339(trashed["trashed_at"].as_str().unwrap())?;
    assert_eq!((deadline - removed).num_days(), 30);
    assert_eq!(
        server.get_json(&admin.token, "/v1/trash").await?["items"][0]["id"],
        id
    );
    for route in [
        path.clone(),
        format!("{path}/content"),
        format!("{path}/extraction?include_text=true"),
        format!("{path}/thumbnail/content"),
    ] {
        assert_eq!(
            server
                .request(Method::GET, &route, &reader.token)
                .send()
                .await?
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        server.get_json(&reader.token, search).await?["items"],
        json!([])
    );
    assert!(!stowpot::lifecycle::purge_one(&server.pool, &server.storage).await?);
    server
        .request(Method::PUT, "/v1/settings/trash-retention", &admin.token)
        .json(&json!({"days":2}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        server.get_json(&admin.token, "/v1/trash").await?["items"][0]["purge_at"],
        trashed["purge_at"]
    );
    server
        .request(Method::POST, &format!("{path}/restore"), &admin.token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        server.get_json(&reader.token, search).await?["items"][0]["id"],
        item_id
    );

    let shorter: Value = server
        .request(Method::DELETE, &path, &admin.token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let deadline = chrono::DateTime::parse_from_rfc3339(shorter["purge_at"].as_str().unwrap())?;
    let removed = chrono::DateTime::parse_from_rfc3339(shorter["trashed_at"].as_str().unwrap())?;
    assert_eq!((deadline - removed).num_days(), 2);
    assert_eq!(
        server
            .request(Method::POST, &format!("{path}/purge"), &admin.token)
            .send()
            .await?
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        server
            .request(Method::POST, &format!("{path}/restore"), &admin.token)
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    assert!(stowpot::lifecycle::purge_one(&server.pool, &server.storage).await?);
    assert!(
        !server
            .storage_root
            .path()
            .join("default")
            .join(format!("{id}.staged"))
            .exists()
    );
    assert_eq!(
        server.get_json(&admin.token, "/v1/trash").await?["items"],
        json!([])
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM asset_extractions WHERE asset_id = $1")
            .bind(Uuid::parse_str(id)?)
            .fetch_one(&server.pool)
            .await?;
    assert_eq!(count, 0);
    let logged: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE target_id = $1 AND action = 'asset_purged' AND actor_id IS NULL")
        .bind(Uuid::parse_str(id)?).fetch_one(&server.pool).await?;
    assert_eq!(logged, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and FFmpeg"]
async fn scoped_video_grants_expire_and_do_not_revive_after_trash_restore() -> anyhow::Result<()> {
    let url = isolated_database().await?;
    let server = TestServer::with_grants(connect_database(Some(url.as_str())).await?, true).await?;
    let admin = server.bootstrap().await?;
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let source = video_fixture(&server, "320x240", "0.25", false).await?;
    let bytes = tokio::fs::read(source).await?;
    let asset = server.quarantine(&admin.token, &bytes).await?;
    let id = asset["id"].as_str().unwrap();
    let path = format!("/v1/assets/{id}");
    let issue = format!("{path}/media-grants");
    let input = json!({"kind":"video","ttl_seconds":60});
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, bytes);
    assert!(
        video_worker()?
            .run_one(&server.pool, &server.storage)
            .await?
    );
    assert_eq!(
        server
            .request(Method::POST, &issue, &reader.token)
            .json(&input)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let issue_grant = || {
        server
            .request(Method::POST, &issue, &admin.token)
            .json(&input)
            .send()
    };
    let first: Value = issue_grant().await?.error_for_status()?.json().await?;
    let href = first["href"].as_str().unwrap();
    let granted = |relative: &str| server.client.get(format!("{}{relative}", server.url));
    let master = granted(href).send().await?.error_for_status()?;
    assert_eq!(master.headers()["cache-control"], "no-store");
    assert_eq!(master.headers()["referrer-policy"], "no-referrer");
    let text = master.text().await?;
    let suffix = text.lines().find(|line| !line.starts_with('#')).unwrap();
    let base = href.strip_suffix("master.m3u8").unwrap();
    let playlist = format!("{base}{suffix}");
    let init = playlist.replace("index.m3u8", "init.mp4");
    let fragment = playlist.replace("index.m3u8", "seg-00000.m4s");
    for path in [&playlist, &init] {
        let response = granted(path).send().await?.error_for_status()?;
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    let response = granted(&fragment)
        .header("Range", "bytes=0-15")
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.bytes().await?.len(), 16);
    assert_eq!(
        granted(&href.replace("/video/master.m3u8", "/content"))
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let grant_id = Uuid::parse_str(first["id"].as_str().unwrap())?;
    sqlx::query("UPDATE media_grants SET expires_at = now() WHERE id = $1")
        .bind(grant_id)
        .execute(&server.pool)
        .await?;
    assert_eq!(
        granted(&fragment).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );

    let second = server
        .tool(
            &admin.token,
            "issue_media_grant",
            json!({
                "asset_id": id, "grant": input
            }),
        )
        .await?;
    let grant = &second["result"]["structuredContent"];
    let href = grant["href"].as_str().unwrap();
    assert_eq!(granted(href).send().await?.status(), StatusCode::OK);
    let revocation = format!("/v1/media-grants/{}", grant["id"].as_str().unwrap());
    assert_eq!(
        server
            .request(Method::DELETE, &revocation, &admin.token)
            .send()
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        granted(href).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );

    let third: Value = issue_grant().await?.error_for_status()?.json().await?;
    let href = third["href"].as_str().unwrap();
    assert_eq!(granted(href).send().await?.status(), StatusCode::OK);
    server
        .request(Method::DELETE, &path, &admin.token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        granted(href).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    server
        .request(Method::POST, &format!("{path}/restore"), &admin.token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        granted(href).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn public_asset_links_require_explicit_publication_and_can_be_revoked() -> anyhow::Result<()>
{
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let bytes = b"synthetic file bytes";
    let item: Value = server
        .create(
            &admin.token,
            "public-asset",
            &note("Public asset", "Fixture"),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let asset = server
        .upload(&admin.token, &item["id"], "fixture.mp4", bytes)
        .await?;
    let id = asset["id"].as_str().unwrap();
    let path = format!("/v1/assets/{id}");
    let publication = format!("{path}/public-link");
    let publish = |token: &str| server.request(Method::PUT, &publication, token).send();
    let anonymous = |href: &str| server.client.get(format!("{}{href}", server.url));

    assert_eq!(
        publish(&reader.token).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(publish(&admin.token).await?.status(), StatusCode::CONFLICT);
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, bytes);
    assert_eq!(
        anonymous(&format!("/v1/public/assets/{id}"))
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );

    let first: Value = publish(&admin.token)
        .await?
        .error_for_status()?
        .json()
        .await?;
    let href = first["href"].as_str().unwrap();
    let retry = server
        .tool(&admin.token, "publish_asset", json!({"id": id}))
        .await?;
    assert_eq!(retry["result"]["structuredContent"], first);
    let response = anonymous(href).header("Range", "bytes=0-8").send().await?;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-type"], "video/mp4");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.bytes().await?, bytes[..9]);
    assert_eq!(
        anonymous(&format!("{path}/content")).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );

    assert_eq!(
        server
            .request(Method::DELETE, &publication, &reader.token)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let response = server
        .tool(&admin.token, "unpublish_asset", json!({"id": id}))
        .await?;
    assert_ne!(response["result"]["isError"], true);
    let response = anonymous(href).send().await?;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.headers()["cache-control"], "no-store");

    let new_link: Value = publish(&admin.token)
        .await?
        .error_for_status()?
        .json()
        .await?;
    let new_href = new_link["href"].as_str().unwrap();
    assert_ne!(href, new_href);
    assert_eq!(
        anonymous(new_href)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?,
        bytes.as_slice()
    );
    server
        .request(Method::DELETE, &path, &admin.token)
        .send()
        .await?
        .error_for_status()?;
    server
        .request(Method::POST, &format!("{path}/restore"), &admin.token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        anonymous(new_href).send().await?.status(),
        StatusCode::NOT_FOUND
    );

    let audit = server.get_json(&admin.token, "/v1/audit-events").await?;
    let events = audit["items"].as_array().unwrap();
    for (action, count) in [("asset_published", 2), ("asset_unpublished", 1)] {
        assert_eq!(
            events
                .iter()
                .filter(|event| {
                    event["action"] == action
                        && event["target_id"] == id
                        && event["actor_id"] == json!(admin.user_id)
                })
                .count(),
            count
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and FFmpeg"]
async fn playback_grant_stops_when_a_replacement_becomes_current() -> anyhow::Result<()> {
    let url = isolated_database().await?;
    let server = TestServer::with_grants(connect_database(Some(url.as_str())).await?, true).await?;
    let admin = server.bootstrap().await?;
    let source = video_fixture(&server, "320x240", "0.25", false).await?;
    let bytes = tokio::fs::read(source).await?;
    let asset = server.quarantine(&admin.token, &bytes).await?;
    let original_id = asset["id"].as_str().unwrap();
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, bytes);
    let worker = video_worker()?;
    assert!(worker.run_one(&server.pool, &server.storage).await?);

    let issue_grant = |id: &str| {
        server
            .request(
                Method::POST,
                &format!("/v1/assets/{id}/media-grants"),
                &admin.token,
            )
            .json(&json!({"kind":"video"}))
            .send()
    };
    let first: Value = issue_grant(original_id)
        .await?
        .error_for_status()?
        .json()
        .await?;
    let public_link: Value = server
        .request(
            Method::PUT,
            &format!("/v1/assets/{original_id}/public-link"),
            &admin.token,
        )
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let play = |grant: &Value| {
        let href = grant["href"].as_str().unwrap();
        server.client.get(format!("{}{href}", server.url))
    };
    assert_eq!(play(&first).send().await?.status(), StatusCode::OK);

    let replacement: Value = server
        .request(
            Method::POST,
            &format!("/v1/assets/{original_id}/revisions"),
            &admin.token,
        )
        .header("Idempotency-Key", "replace-granted-video")
        .json(&json!({"filename":"replacement.mp4","size_bytes":bytes.len()}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let replacement_id = replacement["id"].as_str().unwrap();
    assert_ne!(replacement_id, original_id);
    server
        .chunk(
            &admin.token,
            &format!("/v1/assets/{replacement_id}"),
            0,
            bytes.clone(),
        )
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(play(&first).send().await?.status(), StatusCode::OK);

    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, bytes);
    let expired_grant = play(&first).send().await?;
    assert_eq!(expired_grant.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(expired_grant.headers()["cache-control"], "no-store");
    assert_eq!(
        play(&public_link).send().await?.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        issue_grant(original_id).await?.status(),
        StatusCode::CONFLICT
    );

    assert!(worker.run_one(&server.pool, &server.storage).await?);
    let second: Value = issue_grant(replacement_id)
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(play(&second).send().await?.status(), StatusCode::OK);
    assert_eq!(
        play(&first).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn replacement_keeps_history_and_switches_search_only_after_scan() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let item: Value = server
        .create(
            &admin.token,
            "replace-item",
            &note("Report", "Instructions"),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let original = server
        .upload(
            &admin.token,
            &item["id"],
            "original.txt",
            b"obsidian legacy words",
        )
        .await?;
    let id = original["id"].as_str().unwrap();
    let item_id = original["item_id"].as_str().unwrap();
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, b"obsidian legacy words");
    let worker = extractor()?;
    assert!(worker.run_one(&server.pool, &server.storage).await?);
    assert_eq!(
        server
            .get_json(&admin.token, "/v1/items?q=obsidian")
            .await?["items"][0]["id"],
        item_id
    );
    let history = format!("/v1/assets/{id}/revisions");
    let new_bytes = b"citrine current words";
    let input =
        json!({"filename":"report.txt","size_bytes":new_bytes.len(),"storage_location":"archive"});
    let request = || {
        server
            .request(Method::POST, &history, &admin.token)
            .header("Idempotency-Key", "replacement-test")
            .json(&input)
    };
    let response = request().send().await?;
    assert_eq!(response.status(), StatusCode::CREATED);
    let candidate: Value = response.json().await?;
    let new_id = candidate["id"].as_str().unwrap();
    assert_ne!(id, new_id);
    assert_eq!(candidate["series_id"], original["series_id"]);
    assert_eq!(candidate["version"], 2);
    assert_eq!(candidate["is_current"], false);
    let path = format!("/v1/assets/{new_id}");
    server
        .chunk(&admin.token, &path, 0, new_bytes.to_vec())
        .send()
        .await?
        .error_for_status()?;
    let assets = format!("/v1/items/{item_id}/assets");
    assert_eq!(
        server.get_json(&admin.token, &assets).await?["items"][0]["id"],
        id
    );
    assert_eq!(
        server
            .get_json(&admin.token, "/v1/items?q=obsidian")
            .await?["items"][0]["id"],
        item_id
    );

    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, new_bytes);
    assert_eq!(
        server.get_json(&admin.token, &assets).await?["items"][0]["id"],
        new_id
    );
    assert_eq!(
        server
            .get_json(&admin.token, "/v1/items?q=obsidian")
            .await?["items"],
        json!([])
    );
    assert!(worker.run_one(&server.pool, &server.storage).await?);
    assert_eq!(
        server.get_json(&admin.token, "/v1/items?q=citrine").await?["items"][0]["id"],
        item_id
    );
    let historical = server.get_json(&admin.token, &history).await?;
    assert_eq!(historical["items"].as_array().unwrap().len(), 2);
    assert_eq!(historical["items"][1]["is_current"], false);
    let old_data = server
        .request(
            Method::GET,
            &format!("/v1/assets/{id}/content"),
            &admin.token,
        )
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    assert_eq!(old_data, b"obsidian legacy words".as_slice());
    let replay: Value = request().send().await?.error_for_status()?.json().await?;
    assert_eq!(replay["id"], new_id);

    server
        .request(Method::PUT, "/v1/settings/trash-retention", &admin.token)
        .json(&json!({"days":0}))
        .send()
        .await?
        .error_for_status()?;
    server
        .request(Method::DELETE, &path, &admin.token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        server
            .request(
                Method::GET,
                &format!("/v1/assets/{id}/content"),
                &admin.token
            )
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    assert!(stowpot::lifecycle::purge_one(&server.pool, &server.storage).await?);
    assert!(stowpot::lifecycle::purge_one(&server.pool, &server.storage).await?);
    assert!(
        !server
            .storage_root
            .path()
            .join("default")
            .join(format!("{id}.staged"))
            .exists()
    );
    assert!(
        !server
            .storage_root
            .path()
            .join("archive")
            .join(format!("{new_id}.staged"))
            .exists()
    );
    assert!(!stowpot::lifecycle::purge_one(&server.pool, &server.storage).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn mcp_accepts_the_configured_public_host_and_rejects_other_hosts_and_origins()
-> anyhow::Result<()> {
    let database = isolated_database().await?;
    let public_url = reqwest::Url::parse("https://cms.example")?;
    let server = TestServer::with_options(
        connect_database(Some(database.as_str())).await?,
        false,
        None,
        Some(&public_url),
    )
    .await?;
    let admin = server.bootstrap().await?;
    let tools = || {
        server
            .request(Method::POST, "/mcp", &admin.token)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
    };

    tools()
        .header("Host", "cms.example")
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        tools()
            .header("Host", "other.example")
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        tools()
            .header("Host", "cms.example")
            .header("Origin", "https://other.example")
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

async fn signed_oauth_fixture(
    key: &std::path::Path,
    subject: &str,
    audience: &str,
) -> anyhow::Result<String> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use std::process::Stdio;

    let header = json!({"alg":"RS256","kid":"fixture"});
    let claims = json!({
        "iss":"https://issuer.example/realm",
        "aud":audience,
        "sub":subject,
        "exp":chrono::Utc::now().timestamp() + 300,
        "scope":"stowpot.read stowpot.write stowpot.manage_types"
    });
    let head = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?);
    let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
    let payload = format!("{head}.{claims}");
    let mut openssl = tokio::process::Command::new("openssl")
        .args(["dgst", "-sha256", "-sign"])
        .arg(key)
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

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn oauth_invitation_binds_a_valid_issuer_identity_and_live_user_permissions()
-> anyhow::Result<()> {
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
    let oauth = OAuth::new(
        "https://issuer.example/realm".into(),
        "https://cms.example",
        &jwks_url,
    )?;
    let url = isolated_database().await?;
    let server = TestServer::with_options(
        connect_database(Some(url.as_str())).await?,
        false,
        Some(oauth),
        None,
    )
    .await?;
    let admin = server.bootstrap().await?;
    let reader = server.create_user(&admin.token).await?;
    let user = reader["id"].as_str().unwrap();
    let permission = format!("/v1/users/{user}/access");
    server
        .request(Method::PUT, &permission, &admin.token)
        .json(
            &json!({"active":true,"permissions":{"edit_items":true,"manage_content_types":false}}),
        )
        .send()
        .await?
        .error_for_status()?;
    let discovery = server
        .client
        .get(format!(
            "{}/.well-known/oauth-protected-resource",
            server.url
        ))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(discovery["resource"], "https://cms.example/mcp");
    assert_eq!(
        discovery["authorization_servers"][0],
        "https://issuer.example/realm"
    );
    let token = signed_oauth_fixture(&key, "account-001", "https://cms.example/mcp").await?;
    let wrong = signed_oauth_fixture(&key, "account-001", "https://wrong.example/mcp").await?;
    let missing = server
        .request(Method::GET, "/v1/items", &token)
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    assert!(
        missing.headers()["www-authenticate"]
            .to_str()?
            .contains("https://cms.example/.well-known/oauth-protected-resource")
    );
    let invitation: Value = server
        .request(
            Method::POST,
            &format!("/v1/users/{user}/oauth-invitations"),
            &admin.token,
        )
        .json(&json!({"subject":"account-001"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let body = json!({"code": invitation["code"]});
    let redeem = |token| {
        server
            .request(Method::POST, "/v1/oauth/invitations/redeem", token)
            .json(&body)
            .send()
    };
    assert_eq!(redeem(&wrong).await?.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(redeem(&token).await?.status(), StatusCode::NO_CONTENT);
    assert_eq!(redeem(&token).await?.status(), StatusCode::CONFLICT);
    assert_eq!(
        server
            .request(Method::GET, "/v1/items", &wrong)
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let result = server
        .tool(
            &token,
            "capture_item",
            json!({"item":note("OAuth", "Checked")}),
        )
        .await?;
    assert!(result["result"]["structuredContent"]["id"].is_string());
    assert_eq!(
        server
            .request(Method::GET, "/v1/users", &token)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    server
        .request(Method::PUT, &permission, &admin.token)
        .json(
            &json!({"active":true,"permissions":{"edit_items":false,"manage_content_types":false}}),
        )
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        server
            .create(&token, "denied", &note("Denied", "Denied"))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    issuer.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn metrics_and_audit_require_admin_and_omit_resource_ids_from_metric_labels()
-> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let reader =
        credentials::issue_token(&server.pool, admin.user_id, credentials::Scope::Read).await?;
    let user = server.create_user(&admin.token).await?;
    let item: Value = server
        .create(&admin.token, "metrics", &note("Sample", "Data"))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = item["id"].as_str().unwrap();
    server
        .get_json(&reader.token, &format!("/v1/items/{id}"))
        .await?;
    let response = server
        .request(Method::GET, "/v1/metrics", &reader.token)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let metrics = server
        .request(Method::GET, "/v1/metrics", &admin.token)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert!(
        metrics.contains("stowpot_http_request_duration_seconds_count{route=\"/v1/items/{id}\"}")
    );
    assert!(metrics.contains("stowpot_queue_pending_jobs{queue=\"extraction\"}"));
    assert!(!metrics.contains(id));
    let audit = server.get_json(&admin.token, "/v1/audit-events").await?;
    assert!(audit["items"].as_array().unwrap().iter().any(|entry| {
        entry["target_id"] == user["id"]
            && entry["actor_id"] == json!(admin.user_id)
            && entry["action"] == "user_created"
    }));
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn worker_completion_metrics_survive_purge_and_api_restart() -> anyhow::Result<()> {
    let server = TestServer::start().await?;
    let admin = server.bootstrap().await?;
    let text = b"Text for worker throughput";
    let asset = server.quarantine(&admin.token, text).await?;
    let asset_id = asset["id"].as_str().unwrap();
    let TestClamd { scanner, received } = clamd(b"stream: OK\0").await?;
    assert!(scanner.scan_one(&server.pool, &server.storage).await?);
    assert_eq!(received.await??, text);
    assert!(extractor()?.run_one(&server.pool, &server.storage).await?);

    let path = format!("/v1/assets/{asset_id}");
    server
        .request(Method::DELETE, &path, &admin.token)
        .send()
        .await?
        .error_for_status()?;
    server
        .request(Method::POST, &format!("{path}/purge"), &admin.token)
        .send()
        .await?
        .error_for_status()?;
    assert!(stowpot::lifecycle::purge_one(&server.pool, &server.storage).await?);
    assert!(!stowpot::lifecycle::purge_one(&server.pool, &server.storage).await?);

    let restarted = TestServer::with_pool(server.pool.clone()).await?;
    let metrics = restarted
        .request(Method::GET, "/v1/metrics", &admin.token)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let samples: Vec<_> = metrics
        .lines()
        .filter_map(|line| line.strip_prefix("stowpot_worker_completed_jobs_total"))
        .collect();
    assert_eq!(
        samples,
        [
            "{queue=\"extraction\",outcome=\"unsupported\"} 1",
            "{queue=\"purge\",outcome=\"purged\"} 1",
            "{queue=\"scan\",outcome=\"ready\"} 1",
        ]
    );
    Ok(())
}
