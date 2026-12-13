# Stowpot

Stowpot is a self-hosted CMS with REST and MCP interfaces. By default, everyone on an installation shares one workspace. [Optional Sign in with Apple](docs/deployment.md#personal-workspaces-with-sign-in-with-apple) gives each mobile app user a private workspace on the same instance. Capture notes and JSON, search and tag items, or apply a content type with validated fields. Each edit creates a revision.

## Run locally

Install Docker with Compose. Copy `.env.example` to `.env` and set `STOWPOT_POSTGRES_PASSWORD` to a generated password. Set `STOWPOT_PORT` if port 8080 is already in use.

```sh
docker compose --profile workers up --build -d --wait --wait-timeout 300
docker compose run --rm stowpot bootstrap Home
```

Save the returned administrator token securely. Bootstrap initializes the default workspace. Issue a separate integration credential with `docker compose run --rm stowpot issue-token USER_ID --scope read`. Revoke it with `docker compose run --rm stowpot revoke-token TOKEN_ID`.

The service binds to localhost by default and accepts bearer tokens for local REST and MCP. The workers scan quarantined uploads and generate their derivatives. For HTTPS, upgrades and encrypted backups, see the [deployment guide](docs/deployment.md).

To run from source against an existing PostgreSQL database, set `DATABASE_URL` or the standard `PGHOST`, `PGDATABASE`, `PGUSER`, and `PGPASSWORD` variables. With Rust 1.94 or later, use `cargo run --locked -- bootstrap Home` and `cargo run --locked -- serve`. The process applies migrations at startup.

An upgrade of a database with one existing CMS preserves its item IDs and token permissions. Run bootstrap once after upgrading to create the first administrator. If a legacy database predating the single-CMS migration already has several workspaces, give each workspace its own database before upgrading.

### Connect from T3 Code

Issue a read-scoped credential for the local CMS and make it available to the T3 Code project as `STOWPOT_LOCAL_TOKEN`. Add a Streamable HTTP MCP server to that project's settings.

```json
{
  "stowpot-local": {
    "url": "http://127.0.0.1:8080/mcp",
    "headers": {"Authorization": "Bearer ${STOWPOT_LOCAL_TOKEN}"}
  }
}
```

In a fresh session in that project, ask T3 Code to list items using `stowpot-local`. Use the configured port if you changed it. For write testing, issue a separate write-scoped token for a user with item editing access.

## Manage access

Active users can read shared items and content types in their own workspace. Admins grant item editing and content-type management independently. A new regular user starts with read access. Using an administrator credential, create a user at `POST /v1/users` with `{"name":"Alex","role":"user"}` and issue a credential at `POST /v1/users/{id}/tokens`.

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

Browse the [REST contract](docs/openapi.yaml), also served as `/openapi.yaml`, and the [MCP tool reference](docs/mcp-tools.md). The Streamable HTTP endpoint is `/mcp`, with the same bearer token. Clients can discover the current tool schemas through `tools/list`. New resource IDs are UUIDv7 strings in JSON and distinct ID types in Rust.

## SDKs and starters

The [TypeScript](sdks/typescript), [Python](sdks/python), [PHP](sdks/php), [Rust](sdks/rust), and [Ruby](sdks/ruby) SDKs share the REST API for items, content types, pagination, revisions, and scoped access. Ruby clients can use the SDK from Rails through Bundler. The [Node blog starter](examples/blog) uses the TypeScript npm package to serve posts from Stowpot.

Install the [Go SDK](sdks/go) with `go get github.com/kaskajp/stowpot/sdks/go`. The module includes a Markdown import example.

The [Swift SDK](sdks/swift) includes a [Vapor blog starter](examples/vapor-blog) that works with the same Blog Post and Blog Draft content types.

The [Elixir SDK](sdks/elixir) powers the [Phoenix blog starter](examples/phoenix-blog) with the same Blog Post and Blog Draft content types.

Build the blog starter with `python3 examples/blog/package.py ../stowpot-website/public/downloads/stowpot-blog-starter.zip`. The starter installs the TypeScript SDK from npm.
Build the local TypeScript package with `npm --prefix sdks/typescript run build`, then run `python3 sdks/test_contract.py` to check request and error parity across the SDKs. The contract check uses Node.js, Python, PHP, Ruby, Rust, and Go. When the .NET and JVM source directories are present, it checks those clients with .NET and Maven as well.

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

The completed asset appears as `quarantined` in item asset listings. The scan worker moves it to `ready` after a clean verdict.

The server defaults to `./data` for local runs, and Compose uses a named data volume. Set `STOWPOT_STORAGE_LOCATIONS` to a JSON map of names to existing private mount paths, with a `default` entry. For example, `{"default":"/mnt/stowpot","archive":"/mnt/archive/stowpot"}`. Keep the same names across restarts. `GET /v1/storage-locations` lists names without exposing the paths. `STOWPOT_MAX_FILE_BYTES` sets the limit per file and defaults to 64 GiB.

An upload to an unavailable location returns HTTP 503 with `storage_unavailable`. A full filesystem or exceeded filesystem quota returns HTTP 507 with `storage_full`. The location and committed offset stay on the asset. Resume at that offset when the location is writable again.

## Import a local folder

Run the import client on the machine that holds the files. Set `STOWPOT_TOKEN` to a credential with item editing access. Use HTTPS for a remote instance or the default localhost URL.

```sh
cargo run --locked --bin stowpot-import -- ./photos --session ./photos-import
```

The client creates one untyped item per regular file and preserves its relative path in `content.value.source_path`. Symlinks and special files are skipped. Discovery and uploads run together with four uploads by default. Use `--jobs` to set concurrency from one to eight, `--url` for another server, and `--storage-location` to choose a configured location.

The importer identifies its upload requests as bulk and retries when the server reports `upload_busy`. Bulk requests can occupy up to six of the eight upload slots. The other two are reserved for interactive uploads.

Put the session directory outside the source folder. After interruption, rerun with the same folder, session directory, URL, and storage location. Stowpot returns the committed offset and the client checks remaining chunks against its saved hashes before uploading. Keep unfinished source files in place with their original bytes and modification time. A new session imports new items.

The client writes JSON Lines to stdout with per-file status and a final summary. `processing_files` are fully uploaded and awaiting scan clearance. Rerunning the same session refreshes their status without reuploading completed files. Failed entries produce a nonzero exit code.

Use the summary's `session_id` to inspect aggregate progress with `GET /v1/imports/{id}` or MCP `get_import`. Use `GET /v1/imports/{id}/files` or MCP `list_import_files` to page through registered paths and their current upload and scan status. Errors that occur before the server receives a file, such as a local read failure, appear in the client's JSONL output.

## Scan and download files

Run a ClamAV daemon (`clamd`) on a private interface reachable from the worker. Set `AlertExceedsMax yes` and `AlertEncrypted yes` in `clamd.conf` so skipped content is flagged. Configure `StreamMaxLength` and `MaxFileSize` at least as high as the worker's `STOWPOT_SCAN_MAX_BYTES`. The worker defaults to 100 MiB per file and ClamAV's engine ceiling is just under 2 GiB. Files beyond the configured scan limit stay private and report `scan_limit`. [ClamAV configuration reference](https://github.com/Cisco-Talos/clamav/blob/main/etc/clamd.conf.sample)

Run the worker with the same database and storage settings as the API. Use a private TCP address for the scanner. On a local host with `clamd` listening on port 3310, run:

```sh
cargo run --locked -- scan --clamd 127.0.0.1:3310
```

The Compose `workers` profile starts ClamAV and its scan worker. The first startup downloads signature databases. To use a separate daemon, run `docker compose run --rm stowpot scan --clamd PRIVATE_CLAMD_HOST:3310` with the daemon reachable from the Compose network. Add `--once` to process at most one queued file. The worker retries transient failures. An administrator can call `POST /v1/assets/{id}/scan-retry` after resolving a failed scan.

Retrieve a cleared original with authenticated `GET /v1/assets/{id}/content`. The route serves a download and supports a single HTTP byte range. Asset metadata includes the SHA-256 digest of the bytes the scanner cleared.

## Publish an individual file

An administrator can publish a scanned, current file with `PUT /v1/assets/{id}/public-link` or the MCP tool `publish_asset`. Resolve the returned `href` against your Stowpot base URL. Anyone with that URL can fetch the original without signing in. The URL supports byte ranges and plays MP4 files inline. Publishing the same file again returns the existing link.

Use `DELETE /v1/assets/{id}/public-link` or `unpublish_asset` to make the file private again. The old URL stops serving new requests. Republishing creates a new URL. Trashing the file or replacing it with a new revision also invalidates the link. Restoring a trashed file does not restore its public link. Already downloaded copies remain with their recipients.

## Generate private thumbnails

A successful scan queues a thumbnail job. Run the thumbnail worker with the same database and storage settings as the API. Compose includes libvips in the image. Native runs require the `vips` executable on PATH or an absolute path in `STOWPOT_VIPS`.

```sh
docker compose run --rm stowpot thumbnail
```

For a native worker, run `cargo run --locked -- thumbnail`. Add `--once` to process at most one job. Supported JPEG, PNG, and WebP files get a JPEG preview with metadata stripped and the longest side at most 512 pixels. The worker preserves aspect ratio and does not upscale. Inputs are limited to 64 MiB, 64 megapixels, and 32,768 pixels per side. The default processing timeout is 60 seconds and can be set with `STOWPOT_THUMBNAIL_TIMEOUT_SECONDS`.

Use authenticated `GET /v1/assets/{id}/thumbnail` or MCP `get_asset_thumbnail` for progress, dimensions, and the preview URL once ready. The image is available through authenticated `GET /v1/assets/{id}/thumbnail/content` or the MCP `read_asset_thumbnail` image result.

In ChatGPT, `read_asset_thumbnail` displays a private preview. Choose **Describe in chat** to attach the JPEG to a follow-up message for visual inspection.

## Extract searchable file metadata and text

A successful scan queues extraction. Run the worker with the same database and storage settings as the API. Compose includes ExifTool and Poppler. For a native run, install `exiftool` and Poppler's `pdftotext` and put them on PATH or set `STOWPOT_EXIFTOOL` and `STOWPOT_PDFTOTEXT` to their executable paths.

```sh
docker compose run --rm stowpot extract
cargo run --locked -- extract
```

Add `--once` to process at most one job. The worker reads embedded EXIF, IPTC, and XMP tags from JPEG, PNG, and WebP where present. It extracts UTF-8 text from `.txt`, `.md`, and `.markdown` files, the text layer of PDFs, and the main document body of DOCX files.

The REST and MCP extraction responses retain the namespaced tags in `metadata`. When available, `normalized_metadata` provides the author, capture date, camera make, and camera model. Author precedence is XMP Creator, IPTC By-line, then EXIF Artist. Capture date uses EXIF DateTimeOriginal, then XMP DateTimeOriginal or DateCreated, then IPTC DateCreated. Camera fields prefer EXIF over XMP TIFF.

Asset extraction accepts up to 128 MiB per image, PDF, or DOCX, subject to the upload and scan limits. DOCX document XML is capped at 8 MiB uncompressed. Embedded metadata output is capped at 64 KiB. Text is capped at 256 KiB and reports `truncated` when it exceeds that limit. The worker timeout defaults to 60 seconds and can be set with `STOWPOT_EXTRACTION_TIMEOUT_SECONDS`.

If a PDF requires a password to open, both extraction and OCR report `failed` with `failure: password_required`. Extraction also reports this status for password-protected Office Open XML DOCX files. The upgrade queues a fresh extraction for scanned DOCX files previously marked unsupported. Stowpot does not accept document passwords.

## Recognize text in images and scanned PDFs

The OCR worker processes cleared files using local Tesseract. Run it with the same database and storage settings as the API. Compose includes Tesseract with the English model and the required Poppler tools. A native worker needs `tesseract`, `pdftotext`, and `pdftoppm` on PATH. Set `STOWPOT_TESSERACT`, `STOWPOT_PDFTOTEXT`, or `STOWPOT_PDFTOPPM` to use explicit executable paths.

```sh
docker compose run --rm stowpot ocr
cargo run --locked -- ocr
```

Add `--once` to process at most one job. To use other installed Tesseract models, set `STOWPOT_OCR_LANGUAGES` to a value such as `eng+swe`. Set `STOWPOT_TESSDATA` if the language files are outside Tesseract's default model directory.

OCR accepts JPEG, PNG, WebP, and PDF inputs up to 128 MiB. Images are limited to 32 megapixels and 12,000 pixels per side. The worker inspects the first 20 PDF pages and renders pages whose embedded text contains no letters or numbers. The embedded-text probe is capped at 1 MiB. Each job has a 120-second default timeout, configurable through `STOWPOT_OCR_TIMEOUT_SECONDS`, and a separate 256 KiB output limit. The `ocr.truncated` flag reports when a page, probe, or text limit was reached.

Use authenticated `GET /v1/assets/{id}/extraction` or MCP `get_asset_extraction` for status and metadata. Set `include_text=true` to retrieve extracted document text and the recognized text in `ocr.text`. `GET /v1/items?q=...` and MCP `list_items` search current item content, cleared filenames, embedded metadata, document text, and OCR text. Each source is matched independently. Results appear once per item and retain the same cursor ordering and content-type filters.

## Enrich images with a local model

Image enrichment is opt-in. Start a private [Ollama instance with cloud features disabled](https://docs.ollama.com/faq#how-do-i-disable-ollama-s-cloud-features) and install a tagged vision model that supports structured outputs. Run Ollama in the same network namespace as the worker, with `OLLAMA_NO_CLOUD=1` and `OLLAMA_NUM_PARALLEL=1`. The worker connects only to IPv4 loopback, checks Ollama's cloud status, and uses an installed model.

```sh
cargo run --locked -- enrich-images --model qwen3.6:35b-a3b
```

Choose a model that fits the worker host. Use the same database and storage settings as the other workers. Set `STOWPOT_OLLAMA_PORT` when Ollama uses a different port, or add `--once` to process at most one job. Compose does not start the enrichment worker by default.

The worker sends the metadata-stripped JPEG thumbnail to Ollama. Already-generated thumbnails for current assets are queued on upgrade. Each database leases one enrichment job at a time and the worker requests two CPU inference threads. For shared hosts, size the model and limit its service resources to preserve capacity for the API, imports, and media workers. The timeout defaults to 120 seconds and can be set with `STOWPOT_IMAGE_ENRICHMENT_TIMEOUT_SECONDS`.

Read status, tags, category suggestions, description, and model digest at `GET /v1/assets/{id}/image-enrichment`. A write credential can review or correct these values using `PUT`, remove them using `DELETE`, or requeue a failed job for a current revision using `POST /v1/assets/{id}/image-enrichment/retry`. REST and MCP item search include suggestions from current revisions as a separate source. Item tags, content types, and embedded metadata are preserved.

Before enabling on a deployment by default, evaluate a representative set of its images. Record the model digest, original and reviewed suggestions, and which original tags and descriptions reviewers accepted unchanged. Run the same labeled queries before and after enrichment and compare the fraction of relevant images returned. Keep the worker opt-in until those results meet the deployment's needs.

## Play private audio

The audio worker creates an AAC-LC M4A playback copy after scan clearance. It preserves mono and downmixes multichannel sources to stereo. Supported inputs include WAV, FLAC, MP3, ADTS AAC, Ogg audio, and audio-only MP4, Matroska, and WebM files. The copy has a front-loaded MP4 index for progressive playback and seeking. The original remains available through the authenticated download route.

Run the worker with the same database and storage settings as the API. Compose includes FFmpeg and FFprobe. For native runs, install the two executables on PATH or set `STOWPOT_FFMPEG` and `STOWPOT_FFPROBE`.

```sh
docker compose run --rm stowpot audio
cargo run --locked -- audio
```

Add `--once` to process at most one job. Each worker handles one job at a time. Input is capped at 512 MiB and four hours, subject to the upload and scan limits, and output is capped at 256 MiB. The timeout defaults to 300 seconds and can be set with `STOWPOT_AUDIO_TIMEOUT_SECONDS`.

Read playback status, channel count, and duration with authenticated `GET /v1/assets/{id}/audio` or MCP `get_asset_audio`. When the rendition is ready, its `href` serves private `audio/mp4` with single HTTP byte ranges. Send the bearer token on playback and range requests.

## Play private video

The video worker encodes cleared MP4, Matroska/WebM, and Ogg video as on-demand HLS with H.264, AAC when the source has audio, and fragmented MP4 segments. It fits eligible renditions within the 720p, 1080p, and 2160p bounding boxes, preserves display orientation and aspect ratio, and never increases either source dimension. Smaller videos get a source-sized or smaller rendition. Output is capped at 30 frames per second.

Run the worker with the same database and storage settings as the API. Compose includes FFmpeg and FFprobe. For native runs, install FFmpeg with `libx264` support and put both executables on PATH. Set `STOWPOT_FFMPEG` and `STOWPOT_FFPROBE` for explicit executable paths.

```sh
docker compose run --rm stowpot video
cargo run --locked -- video
```

Add `--once` to process at most one job. Inputs are limited to 512 MiB and 30 minutes. The worker checks the total temporary bytes for each rendition during encoding and stops FFmpeg when they exceed 4 GiB. It also checks the size before publishing. Writes can briefly exceed the limit between checks. Use a storage filesystem quota when a hard disk limit is required. The default processing timeout is 30 minutes and can be set with `STOWPOT_VIDEO_TIMEOUT_SECONDS`. A retry removes temporary video files from interrupted attempts for that asset. Purging the asset also removes its temporary video files.

Use authenticated `GET /v1/assets/{id}/video` or MCP `get_asset_video` for status and the master playlist path. The master lists each completed variant as it becomes available, starting with the smallest. Send the bearer token on every playlist, initialization file, and segment request.

## Run checks locally

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Set `STOWPOT_TEST_DATABASE_URL` to a disposable PostgreSQL database to run the transport and persistence integration tests. They create test schemas and credentials and apply the database migrations. Media tests also use local libvips, ExifTool, Poppler, Tesseract with the English model, and FFmpeg.

```sh
cargo test --locked -- --ignored
```

`stowpot serve` writes structured logs to stdout. Set `RUST_LOG=stowpot=debug,info` to include request completion timings. With a running instance and a read token in `STOWPOT_TOKEN`, run the benchmark to emit JSON latency percentiles and throughput.

```sh
cargo run --locked --bin stowpot-bench -- --requests 1000 --concurrency 8
```

Use `--item ITEM_ID` for direct fetch or `--query TEXT` for search. Add `--mcp` to measure the equivalent MCP tool calls. The JSON report identifies the transport and counts MCP tool errors as failures even when the HTTP response succeeds. Record machine and dataset details alongside runs you intend to compare.

## License

Stowpot is available under [AGPL-3.0-only](LICENSE).
