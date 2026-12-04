use reqwest::{Client, Method, Response, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use stowpot::{connect_database, credentials, router, storage::Storage};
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
}

impl TestServer {
    async fn start() -> anyhow::Result<Self> {
        let url = isolated_database().await?;
        Self::with_pool(connect_database(Some(url.as_str())).await?).await
    }

    async fn with_pool(pool: sqlx::PgPool) -> anyhow::Result<Self> {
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
        let app = router(pool.clone(), storage);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Ok(Self {
            client: Client::new(),
            url,
            pool,
            task,
            storage_root,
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
        StatusCode::NOT_FOUND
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
    assert_eq!(
        server
            .chunk(&admin.token, &offline_path, 0, b"x".to_vec())
            .send()
            .await?
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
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
