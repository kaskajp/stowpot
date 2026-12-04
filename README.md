# Stowpot

Stowpot is a self-hosted CMS with REST and MCP interfaces. Each installation has one shared CMS. Capture notes and JSON, search and tag items, or apply a content type with validated fields. Each edit creates a revision.

## Run locally

Install Docker with Compose. Copy `.env.example` to `.env` and set `STOWPOT_POSTGRES_PASSWORD` to a generated password. Set `STOWPOT_PORT` if port 8080 is already in use.

```sh
docker compose up --build -d
docker compose run --rm stowpot bootstrap Home
```

Save the returned administrator token securely. Bootstrap initializes one CMS per database. Issue a separate integration credential with `docker compose run --rm stowpot issue-token USER_ID --scope read`. Revoke it with `docker compose run --rm stowpot revoke-token TOKEN_ID`.

The service binds to localhost by default. This slice uses bearer tokens for local REST and MCP. The project plan tracks OAuth and verification with ChatGPT.

To run from source against an existing PostgreSQL database, set `DATABASE_URL` or the standard `PGHOST`, `PGDATABASE`, `PGUSER`, and `PGPASSWORD` variables. With Rust 1.94 or later, use `cargo run --locked -- bootstrap Home` and `cargo run --locked -- serve`. The process applies migrations at startup.

An upgrade of a database with one existing CMS preserves its item IDs and token permissions. Run bootstrap once after upgrading to create the first administrator. If a database already has several workspaces, give each workspace its own database before upgrading.

## Manage access

All active users can read shared items and content types. Admins grant item editing and content-type management independently. A new regular user starts with read access. Using an administrator credential, create a user at `POST /v1/users` with `{"name":"Alex","role":"user"}` and issue a credential at `POST /v1/users/{id}/tokens`.

Use `PUT /v1/users/{id}/access` to set the user's status and permissions. This is the request for an editor who may edit items and read type definitions.

```json
{
  "active": true,
  "permissions": {
    "edit_items": true,
    "manage_content_types": false
  }
}
```

An existing credential can exercise only its own scope and the user's current permissions. For example, a read-scoped credential stays read-only even when the user can edit. Disabling a user denies requests from their credentials.

## Capture and find an item

Set `STOWPOT_TOKEN` to the issued token in your shell. The commands below use the default local URL.

```sh
curl -fsS http://127.0.0.1:8080/v1/items \
  -H "Authorization: Bearer $STOWPOT_TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: drill-note-1' \
  --data '{"title":"Drill","content":{"format":"markdown","value":"On the garage shelf."},"tags":["inventory"]}'

curl -fsS -G http://127.0.0.1:8080/v1/items \
  -H "Authorization: Bearer $STOWPOT_TOKEN" \
  --data-urlencode 'q=garage'
```

Browse the [REST contract](docs/openapi.yaml), also served as `/openapi.yaml`. The Streamable HTTP endpoint is `/mcp`, with the same bearer token. Clients can discover the item and content-type tools through `tools/list`. New resource IDs are UUIDv7 strings in JSON and distinct ID types in Rust.

## Create and apply a content type

Use `POST /v1/content-types` or MCP `create_content_type` with a credential allowed to manage types. A Room type can define a required text field with `{"name":"Room","fields":[{"key":"name","type":"text","required":true}]}`.

Use `POST /v1/items` or MCP `capture_item` to capture a typed item. Substitute the type ID returned by the first call.

```json
{
  "title": "Garage",
  "content_type": {"id": "CONTENT_TYPE_ID", "version": 1},
  "content": {"format": "json", "value": {"name": "Garage"}}
}
```

Apply the same payload to a previously captured item with `PUT /v1/items/{id}` or MCP `revise_item`. Supply the current `expected_revision` and the replacement payload as `item`. Reference fields take an existing item ID. Validation errors identify the affected field.

Changing a type creates a version. Existing items keep their assigned version. When editing an item, omit `content_type` to keep its assignment, supply a type and version to change it, or pass `null` to clear it. Read earlier content with `GET /v1/items/{id}?revision=1` and earlier schemas with `GET /v1/content-types/{id}?version=1`.

## Upload an attachment

Start an upload with `POST /v1/items/{id}/assets` or MCP `create_asset_upload`. Provide the filename, its size in bytes, and an optional `storage_location`. An idempotency key lets the same request retrieve its existing upload and committed offset.

Send bytes with authenticated `PATCH /v1/assets/{id}` requests using `Content-Type: application/octet-stream` and `Upload-Offset` set to the last committed byte count. Each request can carry up to 8 MiB. An optional `Upload-SHA256` header verifies the chunk. After an interrupted request, use `GET /v1/assets/{id}` or MCP `get_asset` to retrieve `uploaded_bytes`, then resume from that offset. Send a zero-byte chunk to finalize an empty file.

The completed asset appears as `quarantined` in item asset listings. Original bytes are private on disk while the scanning and download workflow is being built.

The server defaults to `./data` for local runs, and Compose uses a named data volume. Set `STOWPOT_STORAGE_LOCATIONS` to a JSON map of names to existing private mount paths, with a `default` entry. For example, `{"default":"/mnt/stowpot","archive":"/mnt/archive/stowpot"}`. Keep the same names across restarts. `GET /v1/storage-locations` lists names without exposing the paths. `STOWPOT_MAX_FILE_BYTES` sets the limit per file and defaults to 64 GiB.

## Run checks locally

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Set `STOWPOT_TEST_DATABASE_URL` to a disposable PostgreSQL database to run the transport and persistence integration tests. They create workspaces and credentials and apply the database migrations.

```sh
cargo test --locked --test transport -- --ignored
```

`stowpot serve` writes structured logs to stdout. Set `RUST_LOG=stowpot=debug,info` to include request completion timings. With a running instance and a read token in `STOWPOT_TOKEN`, run the benchmark to emit JSON latency percentiles and throughput.

```sh
cargo run --locked --bin stowpot-bench -- --requests 1000 --concurrency 8
```

Use `--item ITEM_ID` for direct fetch or `--query TEXT` for search. Record machine and dataset details alongside runs you intend to compare.

## License

Stowpot is available under [AGPL-3.0-only](LICENSE).
