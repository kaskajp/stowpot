# Deploy and recover Stowpot

The base Compose file publishes only the Stowpot port, bound to localhost. Use the `workers` profile for scanning and media processing. PostgreSQL and ClamAV communicate over the Compose network.

## HTTPS

On a Linux host with Docker Compose 2.24.4 or newer, point a DNS hostname at the host and make TCP ports 80 and 443 reachable. Set `STOWPOT_DOMAIN` to the hostname in `.env` and start the Caddy example.

```sh
docker compose -f compose.yaml -f ops/compose.https.yaml --profile workers up --build -d --wait --wait-timeout 300
```

For a prebuilt Compose bundle, pull the configured images and use `--no-build` when starting the HTTPS stack.

Caddy handles TLS and proxies to the API on the private network. The override removes the loopback port binding. Use the public HTTPS address for remote REST, MCP, uploads, downloads and media grants. [Caddy reverse proxy](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy)

In Coolify, use the Docker Compose build strategy and assign an HTTPS domain to service `stowpot` on container port 8080. Enable the `workers` profile with `COMPOSE_PROFILES=workers` in the Compose environment. Use the Coolify proxy in place of the Caddy override. Check `GET /healthz` through the public URL, then test an authenticated MCP call and an upload through the proxy. Use TLS end to end when the proxy is on a different host. [Coolify Compose deployment](https://coolify.io/docs/applications/builds/docker-compose)

Set `STOWPOT_PUBLIC_URL` to the external HTTPS origin for MCP host validation. The Caddy override defaults it to `https://${STOWPOT_DOMAIN}`. If you use an existing proxy, forward requests to the loopback port from a host proxy or to `stowpot:8080` from the Compose network. Preserve `Host`, `Authorization`, the MCP request headers and the standard range headers. Leave request and response streaming enabled. Disable proxy access logs that include media-grant paths when grants are enabled.

## Homepoint planner gateway

Migration 30 adds expiring assistant connections. The routes require Apple sign-in configuration and an explicit `STOWPOT_HOMEPOINT_GATEWAY_KEY` of 64 random hex digits. Leave it unset to keep both the app management routes and private gateway routes disabled. Only the API and separate Homepoint gateway need this secret. Keep it out of clients, logging and CMS tokens.

The app manages connections at `/{membership}/assistants` under the account or paired-device household API. Adults can manage their own and child connections. Pending codes expire in ten minutes. A redeemed connection expires in 30 days or earlier upon disconnection or membership removal. The private gateway uses `/v1/homepoint/redeem` and `/v1/homepoint/connections/{grant}` with the service credential. Use direct requests to `stowpot:8080` on a private network or `127.0.0.1` with an explicit port. Public hosts and forwarded requests are rejected. Block these routes at any public proxy too. The gateway is trusted to validate planner commands and browser approvals. Stowpot rechecks the grant, membership, protected fields and expected planner revision. This feature is independent of the CMS MCP server.

## Personal workspaces with Sign in with Apple

For a website, leave Apple settings empty. Bootstrap, existing tokens, invited OAuth users and shared content continue to use the default workspace. An upgrade from a single CMS marks its workspace as the default. Upgrade all API and worker processes before enabling registration.

For one native Apple app, enable Sign in with Apple for the app identifier and configure the API service over HTTPS. Set these variables on the server only.

| Variable | Value |
| --- | --- |
| `STOWPOT_PUBLIC_URL` | External HTTPS origin |
| `STOWPOT_APPLE_CLIENT_ID` | Native app bundle ID used as the Apple identity token audience |
| `STOWPOT_APPLE_CLIENT_SECRET` | Signed Apple client-secret JWT for that client ID. Rotate it before expiry and restart the API. Stowpot uses it to exchange a fresh authorization code and revoke access during account deletion. |
| `STOWPOT_PERSONAL_QUOTA_BYTES` | Optional positive upload allowance assigned to each new personal workspace. For example, `1073741824` allows 1 GiB. Empty means unlimited. |

The client ID enables registration for anyone with a verified identity for that app. Missing HTTPS configuration or a missing secret prevents startup when enabled. Leave the client ID empty to disable all personal session routes and bearer access. This preserves stored accounts. Changing the client ID changes the identity namespace. Keep the signing key and client secret off the phone. See [Apple token validation](https://developer.apple.com/documentation/signinwithapplerestapi/generate-and-validate-tokens).

### Native client flow

1. Generate 32 cryptographically random bytes and encode them as a 64-character hexadecimal string, `raw_nonce`. Set the native authorization request's `nonce` to lowercase hex SHA-256 of the UTF-8 bytes of that string. Use new random bytes for every attempt.
2. Within five minutes, POST JSON with `identity_token` (the UTF-8 Apple identity JWT) and `raw_nonce` to `/v1/auth/apple`. Stowpot verifies the signature against Apple's keys, issuer, audience, freshness, expiry and nonce. It accepts a nonce once. The verified issuer, client ID and subject identify one personal workspace, independent of email. A returning user gets the same content on every device.
3. Save the returned `refresh_token` in Keychain. Use `access_token` as the bearer credential for the normal REST or MCP requests. With the Swift SDK, construct `StowpotClient(baseURL: origin, token: accessToken)`. The server chooses the workspace. Personal sessions allow content and type editing within it and have no administrative permissions.
4. Before `expires_at` (up to 15 minutes), POST `{"refresh_token":"…"}` to `/v1/auth/refresh`. Serialize refreshes. Replace both credentials together because the old pair stops working immediately. Sign in again after `refresh_until` (30 days from sign-in), if a refresh response is lost, or if refresh returns 401.
5. On logout, POST the latest refresh token in the same JSON shape to `/v1/auth/logout`. Clear local credentials. Follow [Apple's credential state guidance](https://developer.apple.com/documentation/signinwithapple/verifying-a-user) on app launch and changes to the signed-in Apple account. Stowpot does not receive Apple's account-change notifications.

### Deletion and operational limits

For [account deletion](https://developer.apple.com/documentation/technotes/tn3194-handling-account-deletions-and-revoking-tokens-for-sign-in-with-apple), confirm the user's intent in the app and request fresh Apple authorization. Send `DELETE /v1/account` with the Stowpot bearer token and JSON `{"authorization_code":"…"}` using the UTF-8 Apple authorization code. Stowpot checks the subject returned by Apple's code exchange against the session owner before revoking the Apple grant. If Apple rejects the code or revocation fails, obtain a fresh code and retry. A 202 response disables all sessions and queues removal. Keep the existing `purge` worker running. It removes originals and derivatives before erasing the workspace, revisions and identity. New sign-ins are blocked until removal finishes. A later sign-in creates an empty workspace.

Each file and replacement reserves its declared original size until permanent purge, including incomplete uploads and trash. HTTP 507 with `quota_exceeded` means the reservation would exceed the personal allowance. The default workspace has no personal allowance. Derivatives, processing time and database content share host resources. Set filesystem budgets, proxy rate limits and worker resource limits before opening registration to the public.

Isolation is enforced by workspace-scoped API queries. Database and host operators have instance-wide access. Backups contain all workspaces, including session digests. Apply a backup expiry policy and reconcile deletions and revocations before restoring traffic.

### Shared households

Migration 24 adds shared planners separately from CMS workspaces. Deploy the migrated API before connecting a household client. The household routes are available with Apple sign-in enabled. They require a personal access token. A household never changes the workspace selected by a REST or MCP credential. The shared planner is a database document and consumes no file reservation.

1. Call `GET /v1/household`. A 204 means the account can create a household or join one. A 200 includes the current `membership_id`, household name, roles and display names. An adult can also see pending invitation IDs.
2. Create via `POST /v1/household` with `{"name":"Family","member_name":"Alex"}`. The creator is an adult. Each account can belong to one household at a time.
3. An adult calls `POST /v1/household/{membership}/invitations` with `{"role":"child"}` or `{"role":"adult"}`. Treat the returned code as a secret. Whoever redeems it first gets that role. Send it privately to the intended person. Only its digest is stored. The code expires in 24 hours. An adult can cancel it via `DELETE /v1/household/{membership}/invitations/{id}`.
4. The recipient signs in with their own account and sends `{"code":"…","member_name":"Sam"}` to `POST /v1/household/join`. The server consumes the invitation and creates membership in one transaction. Never put codes in URLs or logs.
5. Use the caller’s own `membership_id` for `{membership}`. Both roles can read and replace the shared planner at `/v1/household/{membership}/planner`. GET returns `{"revision":0,"planner":null}` initially. PUT an object such as `{"expected_revision":0,"planner":{"tasks":[]}}`. The entire JSON request must fit in 96 KiB. Server-side membership and roles are independent of every field in this object. Clients validate the app-specific schema. A 409 requires reconciliation with a fresh read before another write.
6. An adult can revoke another member’s access via `DELETE /v1/household/{membership}/members/{id}`. This invalidates outstanding invitations issued by that member. The shared planner stays intact. A rejoin gets a new membership ID, so a client must never reuse cached writes from an earlier membership. Offline copies may remain on devices.

Deleting a personal account also removes its membership. If only children would remain, deletion returns 409 and another adult must join first. The check runs before contacting Apple and again in the deletion transaction. The last member’s account deletion also removes the empty household and its planner. Account deletion does not delete another member’s private data. Backups and offline caches require separate retention controls.

## Remote MCP authentication

Local bearer credentials work with compatible REST and MCP clients over HTTPS. For OAuth clients, configure an issuer and set `STOWPOT_PUBLIC_URL`, `STOWPOT_OAUTH_ISSUER` and `STOWPOT_OAUTH_JWKS_URL`. Stowpot exposes OAuth protected-resource metadata at `/.well-known/oauth-protected-resource/mcp`. The external issuer supplies discovery, client setup and authorization.

Configure RS256 access tokens with a signing-key ID (`kid`), expiry, issuer, subject and an audience of `https://<cms-host>/mcp`. Include `stowpot.read` in the space-separated `scope` claim, plus `stowpot.write` or `stowpot.manage_types` when needed. Create the local user with the intended permissions. Issue an invitation with `POST /v1/users/{id}/oauth-invitations` and the issuer subject in `{"subject":"…"}`. Redeem the code via `POST /v1/oauth/invitations/redeem` with that subject's audience-bound access token before connecting the user through OAuth. The issuer and Stowpot must preserve the same subject across future sign-ins.

For Keycloak, configure the client for Standard Flow with S256 PKCE and an explicit callback URI. Use the Audience mapper to add the MCP resource URL to the access token. Verify that the client includes the Subject mapper in its effective access-token mappers, especially when importing a realm with custom scopes. [Keycloak administration guide](https://www.keycloak.org/docs/latest/server_admin/)

## Storage and upgrades

Keep the PostgreSQL data directory and every configured storage location on persistent private mounts outside the proxy's web root. On macOS, check FileVault with `fdesetup status`. On Windows, check BitLocker with `manage-bde -status`. Apply disk encryption to the volume holding Docker Desktop's data and to separate bind mounts holding private files. [BitLocker operations guide](https://learn.microsoft.com/en-us/windows/security/operating-system-security/bitlocker/operations-guide)

For Linux, unlock and mount an operator-managed LUKS filesystem. Set `STOWPOT_ENCRYPTED_DATA` to the absolute mount point. Verify the encrypted mount before creating the `postgres` and `assets` directories, and give the asset directory mode 0700 and ownership 10001:10001. Use the override with a fresh project or restore an existing workspace into fresh volumes. Compose reuses volumes by name, so verify their backing paths before moving traffic. [cryptsetup manual](https://man7.org/linux/man-pages/man8/cryptsetup.8.html) · [Compose named bind mounts](https://docs.docker.com/reference/compose-file/volumes/)

```sh
export STOWPOT_ENCRYPTED_DATA=/srv/stowpot-encrypted
mountpoint -q "$STOWPOT_ENCRYPTED_DATA" &&
  docker compose -f compose.yaml -f ops/compose.encrypted.yaml --profile workers up -d --wait
```

In Coolify, configure equivalent mounts for the Compose resource and verify them from the host with `findmnt --target`. PostgreSQL stores WAL with its data by default. Put any separate WAL directory and every additional asset volume on encrypted mounts as well. Staged uploads and derivative working files use each asset's storage location. The override gives workers and ClamAV size-limited private `/tmp` filesystems and read-only root filesystems. Disable swap or encrypt it on the host. Keep LUKS unlock material, backup identities and deployment secrets under operator control, outside the Compose files.

For additional Compose storage locations, add the mount to `stowpot` and every worker using it, and add its absolute container path to the `STOWPOT_STORAGE_LOCATIONS` JSON map. Preserve each location ID and its contents across upgrades. The backup tool requires each location to be a separate, non-nested volume or bind mount.

To enforce an independent disk budget, give each location a dedicated filesystem of the intended size. Its limit covers originals, working files and derivatives, including writes by concurrent workers. Locations that share a filesystem share its available space. Verify that every host mount is active before starting Compose. Keep the configured data directory inside its mount point so an absent mount leaves the path missing.

Use an immutable release tag or image digest for each of `STOWPOT_IMAGE` and `STOWPOT_SCANNER_IMAGE` when deploying prebuilt images. Pull those images and use `up --no-build` with the same Compose files and project name. For a source deployment, build both targets from the intended revision before stopping the old version.

For an upgrade, stop all Stowpot writers and take a backup. Start the new version against the same volumes. The API applies migrations before listening, and Compose starts workers once `/healthz` reports ready. Check previously issued credentials, item history and an existing attachment after the upgrade. To roll back across a schema change, restore the pre-upgrade backup into fresh volumes with the previous image. Keep PostgreSQL on the same major version for this procedure.

## Build release images

From the release revision, set `STOWPOT_IMAGE` and `STOWPOT_SCANNER_IMAGE` to versioned references in your registry. Use a Buildx builder with both Linux platforms and push each target. [Docker multi-platform builds](https://docs.docker.com/build/building/multi-platform/)

```sh
docker buildx build --platform linux/amd64,linux/arm64 --target runtime -t "$STOWPOT_IMAGE" --push .
docker buildx build --platform linux/amd64,linux/arm64 --target scanner -t "$STOWPOT_SCANNER_IMAGE" --push .
docker buildx imagetools inspect "$STOWPOT_IMAGE"
docker buildx imagetools inspect "$STOWPOT_SCANNER_IMAGE"
```

From the same source checkout used for both images, package the quickstart and corresponding source. Use the registry's multi-platform manifest digests for a release that always selects the same images.

```sh
ops/package-compose ./stowpot-compose "$STOWPOT_IMAGE" "$STOWPOT_SCANNER_IMAGE"
```

Test from the generated directory using its quickstart. It includes the environment template, Compose files, deployment guide, licensing and a source archive. [Docker image digests](https://docs.docker.com/dhi/explore/security-concepts/digests)

## Private metrics

Scrape `GET /v1/metrics` with an administrator credential. Keep the token in the scraper's secret store. The endpoint reports request timings, errors, queue depth and age, and storage usage. Use `rate(stowpot_worker_completed_jobs_total[5m])` to see completions per second by queue and terminal outcome.

Each configured location has a `stowpot_storage_available` gauge for whether its filesystem can be inspected. Reachable locations report `stowpot_storage_free_bytes` and `stowpot_storage_capacity_bytes` from the filesystem. Use separate filesystems when those figures need to represent separate budgets. `stowpot_storage_uploaded_bytes` reports committed original bytes from the catalog.

Worker counters start at migration `0017` and survive API and worker restarts. A series appears after its first completion. A job contributes when a claimed worker records its terminal outcome. Retries that remain queued and unsupported jobs skipped during scan clearance do not increment the counters.

## Encrypted backup

Run the backup from the Compose host with Bash, Docker Compose, jq, OpenSSL and [age](https://github.com/FiloSottile/age). Use the same Compose files, project name and environment as the deployment. Set `COMPOSE_FILE` and `COMPOSE_PROJECT_NAME` if you normally override them. The destination directory must be new.

Generate an age identity on a recovery machine with `age-keygen -o recovery.key`. Keep that file in your recovery storage and copy only the public recipient (from `age-keygen -y recovery.key`) to the backup host.

Stop the project and any external writers, including one-off Stowpot commands. Bring up only PostgreSQL. Pause any deploy automation for the maintenance window. This keeps the files and database consistent while the backup is taken.

```sh
docker compose --profile workers stop
docker compose up -d --wait postgres
./ops/workspace-backup backup /path/to/new-backup "$AGE_RECIPIENT"
```

The backup contains an encrypted logical PostgreSQL dump, an encrypted archive for each storage location, and an encrypted manifest covering their checksums. The command checks for original files referenced by the database before archiving each location. The database includes Stowpot users, token hashes and OAuth identity bindings. Move the entire directory to operator-controlled storage after the command succeeds and apply your backup retention policy. Keep a separate encrypted recovery copy of the Compose and environment settings, any external OAuth issuer state and signing keys, and any secrets managed by Coolify.

## Restore into fresh volumes

Restore a backup you created or obtained from a trusted source. Use a new Compose project name, a fresh PostgreSQL 17 data volume and empty writable asset mounts. Give the mounts the same location IDs captured by the backup. Their paths can differ. Keep the API, workers and other project services stopped until the restore finishes. Use the image from the backup's version for the first start.

```sh
docker compose up -d --wait postgres
./ops/workspace-backup restore /path/to/backup /secure/path/recovery.key
docker compose --profile workers up -d --wait --wait-timeout 300
```

The restore checks archive integrity and confirms that the target is empty before writing. PostgreSQL restores the dump in a single transaction. An interruption can leave files in the asset mounts even though PostgreSQL rolled back. Retry against fresh database and asset volumes. Verify an existing read credential through REST and MCP, compare an attachment from each location, and verify that an anonymous request gets HTTP 401. For an OAuth restore, also verify access with the corresponding issuer, public URL and user identity.

A native Linux AMD64 rehearsal on the Coolify host restored a workspace with two storage mounts into fresh Compose volumes. The pre-backup read credential could fetch item history via REST and the current revision via MCP. Both originals matched byte for byte, and the restored service still denied anonymous downloads and writes made with the read credential.

The deployed Coolify workspace was also backed up with its writers stopped and restored into a separate plain Compose project on macOS. The original and current revisions survived, the pre-backup read credential still worked, and a file from each restored mount matched the live HTTPS download. The restored service denied anonymous access. The live service returned to readiness before the restore began.

## Local release checks

The local recovery rehearsal used Keycloak 26.1.5 with authorization code and S256 PKCE. It verified invitation redemption, read-only REST and MCP access, and rejection of the same access token after user deactivation. Killing the scan worker during a live ClamAV request kept the file private until its replacement reclaimed the expired lease and cleared the original bytes. Killing `pg_restore` during its transaction rolled back the database. Stowpot refused to reuse the partially populated asset mounts. A retry into fresh volumes restored 405 assets and byte-identical originals from both locations.

For the local search baseline, run `stowpot-bench --query pantry --concurrency 8` and the same command with `--mcp` concurrently. Use 5,000 requests per transport for the idle and settled runs, and 18,000 per transport for the mixed run. These figures come from an Apple M3 Max running Linux ARM64 containers in Docker Desktop with 14 CPUs and 7.65 GiB of VM memory. Stage 45 labeled PNGs and four 10-second 1080p videos with OCR and video workers stopped. Let the scan worker clear them, measure idle search, then start OCR and video together. Start search while importing another 403 files and issuing 40 edits. The mixed sample includes periods before and after the individual jobs finish. Check active database claims to confirm the jobs actually overlap.

| Phase | REST p95 / p99 | MCP p95 / p99 | Local budget p95 / p99 |
| --- | ---: | ---: | ---: |
| Idle | 5.3 / 6.3 ms | 5.5 / 6.8 ms | 10 / 25 ms |
| Mixed | 9.8 / 973 ms | 10.8 / 966 ms | 20 / 100 ms |
| Mixed repeat from the original fixture | 11.1 / 14.1 ms | 12.6 / 15.9 ms | 20 / 100 ms |
| After the queues drain | 5.8 / 7.1 ms | 7.0 / 8.7 ms | 10 / 25 ms |

The request failure budget is zero. All 56,000 search requests in the first rehearsal succeeded, but both mixed p99 results exceeded the local budget. The full repeat passed on both transports, with no PostgreSQL statements logged at the 100 ms threshold. The cause of the initial spike remains open. Use the same mixed-workload check on the deployment host before release. These budgets apply to the local fixture and concurrency above.

Run the search gate separately on each path while import, edits, OCR and video processing are active. Run the origin trial inside the Hetzner Stowpot container with `STOWPOT_URL=http://127.0.0.1:8080`. Run the public trial from the Swedish reference client with `STOWPOT_URL=https://cms.stowpot.com`. Set `STOWPOT_TOKEN` to a read credential and set `MAX_P95_MS` and `MAX_P99_MS` from the limits below.

| Mixed search path | p95 limit | p99 limit | Request failures allowed |
| --- | ---: | ---: | ---: |
| Hetzner origin loopback | 20 ms | 100 ms | 0 |
| Public HTTPS from Sweden | 50 ms | 130 ms | 0 |

The public targets use a rounded 30 ms allowance over the origin targets for the measured client route. Idle health-check p95 and p99 on that route were 25.0 and 26.6 ms over reused TLS. Set a separate reference and baseline for tests from another client region.

```sh
stowpot-bench --url "$STOWPOT_URL" --query pantry --requests 18000 --concurrency 8 --max-p95-ms "$MAX_P95_MS" --max-p99-ms "$MAX_P99_MS" > mixed-rest.json &
rest_pid=$!
stowpot-bench --url "$STOWPOT_URL" --query pantry --requests 18000 --concurrency 8 --max-p95-ms "$MAX_P95_MS" --max-p99-ms "$MAX_P99_MS" --mcp > mixed-mcp.json &
mcp_pid=$!
rest_status=0
mcp_status=0
wait "$rest_pid" || rest_status=$?
wait "$mcp_pid" || mcp_status=$?
test "$rest_status" -eq 0 && test "$mcp_status" -eq 0
```

### Hetzner test deployment

The public benchmark ran from macOS in Sweden against the Coolify host with four CPUs and 7.6 GiB of RAM. Both transports ran concurrently with eight requests in flight each. The mixed sample used a 403-file import interrupted and resumed during the run, 40 item edits, and live OCR and video jobs. PostgreSQL reported simultaneous OCR and video claims during the sample.

| Phase | Requests per transport | REST p50 / p95 / p99 | MCP p50 / p95 / p99 |
| --- | ---: | ---: | ---: |
| Public HTTPS, idle | 1,000 | 25.1 / 32.9 / 40.5 ms | 25.4 / 34.4 / 40.7 ms |
| Public HTTPS, mixed | 18,000 | 33.5 / 107.1 / 304.1 ms | 35.2 / 108.0 / 312.5 ms |
| Container loopback, after fixture archival | 1,000 | 13.6 / 23.0 / 29.6 ms | 13.9 / 23.7 / 34.9 ms |

All requests succeeded. Public mixed throughput was 172 REST and 165 MCP requests per second. These public results exceed the public limits above. The loopback sample used the catalog after the fixture was archived and still exceeded 20 ms p95.

On that settled catalog, a separate direct-origin probe at concurrency eight measured 2.0 ms p95 for authenticated storage listing, 2.6 ms for item listing and 26.2 ms for search. In two PostgreSQL-only trials of the same search, parsing and planning each execution averaged 5.3–5.4 ms, while prepared statements averaged 1.0–1.2 ms. Stowpot currently replans searches to account for term frequency. Before changing that policy, compare rare and common terms on a larger active catalog, where a generic plan can choose a different access path.

The follow-up used a disposable PostgreSQL 17 database with 100,000 items, 95,000 active items and 20,000 OCR records. Four concurrent database clients requested the first 51 rows for each term. Times below are averages for 100 requests per cell.

| Search term | Generic prepared plan | Term-specific custom plan |
| --- | ---: | ---: |
| Rare item text | 56.7 ms | 6.1 ms |
| Common item text | 144.2 ms | 6.3 ms |
| Rare OCR text | 53.9 ms | 6.6 ms |
| Common OCR text | 17.6 ms | 5.8 ms |

Removing the optional type and archive filters for the default query shape lowered generic common item search to 73.9 ms, still above the corresponding 7.1 ms custom plan. A separate prototype that reused parsed SQL and forced term-specific planning ranged from 0.6 ms faster to 0.2 ms slower per request across the four terms. Retain the current plan policy. These database-only runs address the plan choice, and the public mixed-load tail still needs investigation.

Public workflow checks passed for typed inventory with a Room reference and photo, OCR-only search, rejection of an invalid classification, stable history after classification, scoped reads, private audio and HLS seeking, and file placement on the second private mount. The resumed import returned the same item IDs for paths seen before and after interruption. Synthetic items were archived.

### Worker CPU isolation experiments

Each public trial ran 4,000 searches per transport at concurrency eight, a 188-file interrupted and resumed import, and 40 edits. Each trial observed concurrent OCR and video claims while reads, import and edits were active. The trials shared the four-core Hetzner host and the catalog retained archived fixtures from earlier trials.

| Worker scheduling | REST p95 / p99 | MCP p95 / p99 |
| --- | ---: | ---: |
| Original Coolify configuration | 103.6 / 141.4 ms | 103.9 / 147.1 ms |
| Tighter worker CPU caps | 89.1 / 153.2 ms | 91.1 / 155.9 ms |
| Lower worker CPU weight | 75.7 / 127.8 ms | 76.6 / 134.8 ms |
| Workers restricted to two shared cores | 104.5 / 153.3 ms | 107.1 / 150.9 ms |

The lower-weight trial had one client DNS lookup failure. The other trials had zero request failures. In the affinity trial, Stowpot's own MCP route histogram recorded 46 of 4,000 calls taking over 100 ms before network and proxy time. None of the configurations met the mixed-load budget. The original CPU configuration was restored.

### Search timing under load

A repeated public trial used normal worker CPU settings and temporarily logged PostgreSQL phases taking at least 20 ms, with parameter values suppressed. All 8,000 search requests succeeded. Public p99 was 139.1 ms for REST and 135.5 ms for MCP. Search generated 3 slow parse phases, 540 slow bind phases and 717 slow execute phases. The respective maxima were 37.2, 74.3 and 85.6 ms. PostgreSQL's bind phase includes custom planning. These are counts of logged phases, so multiple entries can come from the same search. Backend samples showed up to ten active search statements, most with no PostgreSQL wait event.

Set `RUST_LOG=warn,stowpot::items=debug` on an instrumented Stowpot process to log `pool_wait_ms` and `query_ms` for each search. The round-trip timing covers the request to PostgreSQL and result decoding, while PostgreSQL's logs distinguish bind and execute. Search terms and results are excluded from the timing event.

A separate test of the new event against a local restore exercised 240 authenticated REST and MCP searches at concurrency 16. With the default 12-connection pool, p95 pool acquisition was 38.1 ms and p95 query round trip was 78.6 ms. With a one-connection pool as a contention control, the corresponding values were 812.2 and 59.6 ms. The local run used archived search results with no concurrent import.

On Hetzner, a temporary loopback-only process used the live PostgreSQL database and the same 12-connection pool limit. It handled 8,000 searches over an SSH tunnel while the public service handled imports and edits and the workers ran OCR and video jobs. Pool acquisition was 11.9 ms p95 and 24.2 ms p99. Query round trip was 55.1 ms p95 and 83.2 ms p99. For 79 of the 80 searches with the largest combined database time, the round trip took longer than pool acquisition. The median round-trip share in this group was 87%. PostgreSQL logged 371 bind and 923 execute phases above the 20 ms threshold. The query path is the larger contributor to investigate before tuning the pool. The temporary process was removed and PostgreSQL's logging settings were restored.

A repeat through the tunnel used PostgreSQL's `auto_explain` in the temporary process's database sessions. It sampled 10% of statements, logged plans for executions of at least 40 ms, and suppressed parameter values and per-node timings. All 8,000 requests succeeded. REST p95/p99 was 100.8/145.8 ms and MCP was 103.4/152.2 ms, with profiling and the tunnel in the request path. The import resumed, OCR and video overlapped, and 189 synthetic items were archived at the end.

The 12 sampled search plans took 42.0–93.7 ms and reported only shared buffer hits. In 10 plans, the extraction and OCR branches each scanned the archive-heavy item table and looked up assets for 102–189 active items. Each branch then probed its document table 63–190 times. In the other two plans, extraction scanned 1,739 rows and matched 875 before joining items. The samples show repeated lookups for selective terms and a scan for common terms. Per-node execution times were unavailable. The temporary process was removed and the original PostgreSQL logging settings were verified.

Three SQL alternatives were tested in disposable local databases with four concurrent PostgreSQL clients and per-execution planning. Output matched for the tested terms, active and archived views, and two cursor positions. The first two alternatives used 100,000 items with 95,000 active and 20,000 OCR records. Correlated asset existence checks changed most term means by less than 0.6 ms and slowed filename search from 2.26 to 2.54 ms. A look at the latest five pages before falling back to the existing search slowed all six terms, from 2.28–7.37 ms to 13.11–17.98 ms.

Materializing extraction and OCR matches before joining was also tested with both text sources populated. On the 1,740-item archive-heavy catalog, common OCR increased from 2.44 to 3.36 ms and common extraction from 2.47 to 2.76 ms. On the 100,000-item catalog, their means increased from 7.46 to 22.51 ms and 7.19 to 21.95 ms. Rare matches changed by less than 0.2 ms. The existing query remains in use.

A partial index on active items, keyed by workspace and item ID, was tested against the same catalogs. The order was baseline, index enabled twice, then baseline again, with 300 queries per term per trial. On the archive-heavy catalog all seven term means changed by at most 0.09 ms. On the 100,000-item catalog the biggest reduction was 0.89 ms for rare OCR. The plans showed comparable shared buffer activity. The index was limited to the disposable databases.

### PostgreSQL CPU scheduling under load

Two public HTTPS runs sent 4,000 requests per transport at eight concurrent requests each. The control had no concurrent import or edits. The mixed run added a resumed 188-file import, 40 edits, OCR and video. Both runs had zero failed searches.

| Workload | REST p95 / p99 | MCP p95 / p99 | Host CPU pressure | PostgreSQL CPU pressure |
| --- | ---: | ---: | ---: | ---: |
| Searches only | 35.4 / 44.0 ms | 35.9 / 45.2 ms | 50% | 35% |
| Mixed | 128.2 / 167.8 ms | 130.4 / 178.6 ms | 88% | 76% |

CPU pressure is the share of the sampled interval in which at least one runnable task waited for a CPU. In consecutive 200 ms samples of the Stowpot database backends, run-queue wait accounted for 46% of the sum of on-core and run-queue time during the control and 85% during mixed load. These counts include the backends serving searches, edits and workers. They exclude time spent sleeping or waiting on database locks and do not attribute individual requests. The sampled execution plans and the scheduler data point to CPU contention during overlap.

The same mixed fixture ran against a temporary loopback-only process at pool sizes of six and twelve, in that order. Each run served 8,000 successful searches over an SSH tunnel, with three samples showing simultaneous import, edits, OCR and video claims. At six connections, query round-trip p99 fell from 65.1 to 57.9 ms and pool wait p99 rose from 18.6 to 55.1 ms. The combined database p99 rose from 71.5 to 98.5 ms. REST/MCP p99 over the tunnel was 174.9/178.5 ms with six connections and 146.7/153.3 ms with twelve. The deployment retained twelve connections and the temporary process was removed.

After the trials, 39 idle public `GET /healthz` requests each returned HTTP 200 on a reused TLS connection. The Swedish test machine measured 20.8/25.0/26.6 ms time to first byte at p50/p95/p99. This includes the network, proxy and health handler.

### Split search gate results

The origin and public trials ran separately on the same four-CPU Hetzner host. Each used a fresh 403-file import with 125 PNGs, 275 text files and three videos. Each import was interrupted and resumed while REST and MCP sent 18,000 searches per transport at concurrency eight. Both runs included 40 edits and had observed overlap between search, import, editing, OCR and video. The origin benchmark client ran inside the Stowpot container.

| Route | Transport | p50 / p95 / p99 | Successful requests/s | Failed requests |
| --- | --- | ---: | ---: | ---: |
| Hetzner origin loopback | REST | 32.4 / 81.5 / 113.7 ms | 207 | 0 |
| Hetzner origin loopback | MCP | 32.9 / 82.9 / 114.6 ms | 206 | 0 |
| Public HTTPS from Sweden | REST | 38.6 / 100.1 / 156.5 ms | 168 | 0 |
| Public HTTPS from Sweden | MCP | 40.0 / 103.5 / 159.7 ms | 161 | 0 |

All four runs exceeded both latency limits for their route. The origin's p95 exceeded 80 ms, so the latency gate remains open even on loopback. Each trial archived its 404 synthetic items after the benchmark. The public readiness check passed afterward.

### Unified search index rehearsal

A SQL-only rewrite that joined filename, extraction and OCR matches together passed 128 comparisons on each of two catalogs. It increased common OCR mean latency from 7.0 to 21.1 ms and filename search from 1.9 to 17.5 ms on the 100,000-item catalog.

Migration `0016` builds one search index over current item revisions and separate documents for ready filenames, extraction and OCR. It backfills existing documents and updates the index in the same PostgreSQL transaction as changes to those sources. A term query must match a single document. Search still checks the current item revision, content type, archive state and asset visibility from their source rows. The migration replaces the four previous full-text indexes.

On local PostgreSQL 17, an archive-heavy fixture held 1,740 items, of which 190 were active. Twelve search clients queried common OCR text while one client targeted 40 write transactions per second. Each write advanced an item revision and refreshed an OCR document. Four eight-second runs used the previous schema, the new migration twice, then the previous schema again.

| PostgreSQL measurements | Previous search | Unified search index |
| --- | ---: | ---: |
| Search p95 | 3.51–3.65 ms | 1.97–2.00 ms |
| Search p99 | 4.02–4.56 ms | 2.18–2.22 ms |
| Successful searches per second | 4,414–4,777 | 8,810–8,911 |
| Write p95 | 2.55–3.78 ms | 2.69–3.22 ms |

No transactions failed. The two queries returned the same results for 152 comparisons before and after mutations covering item revisions, archive state, OCR updates, an extraction failure, a filename change and asset purge. All 38 REST and MCP transport integration tests passed on PostgreSQL, including backfill from migration `0015`. These local results exclude HTTP and background media CPU. The mixed REST and MCP release gate on Hetzner remains open.

### Hetzner search index rollout

The `stowpot:test-search-dc99cceee0c1` image upgraded an isolated copy of the Hetzner database from migration `0015` to `0016`. The previous image returned the same search results after reversing the migration in that copy.

The live test deployment took a consistent encrypted database backup and archived both storage mounts while writers were paused. The backup was retained on the host. The manifest decrypted with the existing recovery identity, and all encrypted archive hashes matched. Coolify's eight runtime image pins changed to the new image. The PostgreSQL and ClamAV images stayed pinned to their prior versions.

Public readiness returned 67 seconds after maintenance began and all workers were ready after 80 seconds. Authenticated REST and MCP searches passed. An existing item revision and both mounted asset originals matched their pre-upgrade SHA-256 hashes.

The split gate was repeated with the same 403-file fixture, 40 edits and 18,000 searches per transport at concurrency eight. Both trials observed simultaneous import, edits, OCR and video. All 72,000 requests succeeded and the synthetic items were archived.

| Route | Transport | Mixed p50 / p95 / p99 | Successful requests/s |
| --- | --- | ---: | ---: |
| Hetzner origin loopback | REST | 20.1 / 57.0 / 82.0 ms | 319 |
| Hetzner origin loopback | MCP | 20.7 / 57.4 / 82.5 ms | 313 |
| Public HTTPS from Sweden | REST | 28.3 / 58.0 / 85.8 ms | 244 |
| Public HTTPS from Sweden | MCP | 29.8 / 60.1 / 86.5 ms | 230 |

All four p99 values passed their route limits. The mixed p95 values still exceed 20 ms at the origin and 50 ms over public HTTPS. In a separate search-only control after archival, both routes served 2,000 requests per transport at the same concurrency with zero failures. Origin p95 was 15.5 ms REST and 15.7 ms MCP. Public p95 was 26.9 ms REST and 27.2 ms MCP. OCR and video had zero active claims at the start and end of both control runs.

### Search planning and workload isolation

The unified query was retested with PostgreSQL prepared statements. With 100,000 items and 95,000 active, a forced generic plan averaged 124.2 ms for rare item text, 118.6 ms for rare OCR and 110.1 ms for an absent term, compared with 0.80, 0.89 and 0.67 ms with per-execution planning. Prepared statements with forced custom plans saved less than 0.3 ms across the tested terms. PostgreSQL's automatic plan selection also regressed on several searches on the smaller archive-heavy fixture. The application still uses per-execution plans.

Making the content-type join conditional reduced mean latency by 0.10–0.31 ms for untyped, active searches on the archive-heavy fixture and by 0.10–0.24 ms on the 100,000-item fixture. Typed OCR remained within 0.02 ms of the previous mean in both trials. The conditional query matched the previous results for 152 cases on each fixture. All 38 transport tests passed on PostgreSQL.

The deployed migration-0016 image was also tested with 65 synthetic matching items and 4,000 origin searches per transport at concurrency eight. Each stage used the same populated search page.

| Concurrent work | REST p95 | MCP p95 |
| --- | ---: | ---: |
| Searches only | 20.6 ms | 21.7 ms |
| Resumed 188-file text import and 40 edits | 25.1 ms | 26.2 ms |
| Two video uploads already queued for processing | 36.1 ms | 37.2 ms |

All 24,000 searches succeeded. Video was claimed throughout the video trial. The text workflow used no video fixtures, though a video-worker claim was observed during that stage. These comparisons isolate workloads more closely than the release gate and do not replace its 403-file mixed test.

On the same deployed image, temporarily lowering just the video worker's Linux CPU weight from 100 to 25 reduced video-only search p95 from 26.0–33.7 ms to 21.8 ms for REST and from 26.6–34.1 ms to 22.3 ms for MCP. Each trial encoded two matching clips. Both reached readiness in 12.3 and 16.9 seconds at weight 25, within the variation seen across the two normal-priority trials.

The split gate was then repeated at weight 25 with the 403-file mixed fixture, 40 edits and 18,000 searches per transport at concurrency eight. Both routes observed simultaneous import, edits, OCR and video. All 72,000 requests succeeded.

| Route | Transport | Normal p95 / p99 | Lower video weight p95 / p99 |
| --- | --- | ---: | ---: |
| Hetzner origin loopback | REST | 57.0 / 82.0 ms | 50.9 / 72.7 ms |
| Hetzner origin loopback | MCP | 57.4 / 82.5 ms | 51.1 / 74.2 ms |
| Public HTTPS from Sweden | REST | 58.0 / 85.8 ms | 55.0 / 92.1 ms |
| Public HTTPS from Sweden | MCP | 60.1 / 86.5 ms | 56.7 / 94.9 ms |

Both routes still missed p95, and public p99 increased with the lower video weight while staying below its 130 ms limit. The benchmark items were archived and the video worker's original weight of 100 was restored.

### Query refinement rollout

The `stowpot:test-query-5d655d144e5e` image changes the embedded search query to skip the content-type join when the request has no type filter. A canary against the deployed catalog returned the same authenticated REST and MCP search results as the previous image, including a typed search that returned an existing item.

Coolify replaced the API container and returned public readiness within six seconds of starting the replacement. Authenticated REST and MCP searches passed. The PostgreSQL migration stayed at `0016`, and the database, scanner and all worker container IDs and start times matched their pre-deployment values. The repeat benchmark used the video worker's normal CPU weight of 100.

The split gate used the same 403-file import with resume, 40 edits and 18,000 searches per transport at concurrency eight. Both routes observed simultaneous import, edits, OCR and video. All 72,000 search requests succeeded, and both trials archived their synthetic items.

| Route | Transport | Mixed p50 / p95 / p99 | Successful requests/s |
| --- | --- | ---: | ---: |
| Hetzner origin loopback | REST | 20.7 / 49.9 / 69.9 ms | 329 |
| Hetzner origin loopback | MCP | 21.3 / 50.5 / 70.8 ms | 322 |
| Public HTTPS from Sweden | REST | 28.8 / 58.2 / 82.7 ms | 242 |
| Public HTTPS from Sweden | MCP | 30.2 / 60.5 / 83.1 ms | 228 |

Against the prior run at normal video priority, origin p95 improved by about 7 ms on both transports. Public p95 stayed within 0.5 ms of the prior run. Both routes still exceeded their mixed p95 limits. All four p99 readings passed their limits. The public readiness check passed after the benchmark.

### Request phase and concurrency profiling

An instrumented container used the same API query and PostgreSQL instance as the test deployment. The public API served writes while the temporary container recorded phase timings for 4,000 REST and 4,000 MCP searches per condition. The control had 65 matching items. The mixed trial added a resumed 188-file import, 40 edits, OCR and video, and it also started with 65 matches. All 16,000 search requests succeeded.

| Server-side phase, mixed p95 | REST | MCP |
| --- | ---: | ---: |
| Authentication pool acquisition | 24.3 ms | 25.7 ms |
| Authentication database round trip | 6.3 ms | 5.9 ms |
| Search pool acquisition | 25.8 ms | 26.9 ms |
| Search database round trip | 66.5 ms | 63.1 ms |
| Authentication through response construction | 103.6 ms | 101.4 ms |

Percentiles are measured separately for each phase. Among the slowest 5% of requests, the search database round trip accounted for a median 65.7% of REST time and 61.7% of MCP time. The credential SQL round trip accounted for a median below 1% on both transports. Host CPU pressure rose from 85.0% in the control to 93.5% during mixed load. PostgreSQL CPU pressure rose from 72.4% to 83.4%. This run included detailed per-request logging and an extra API container, so its absolute timings serve as diagnostic measurements.

The regular API then ran the same shorter mixed fixture with 3,000 origin searches per transport at each concurrency. Each trial started with 65 matches, resumed a 188-file import alongside 40 edits and observed simultaneous OCR and video claims. All 18,000 searches succeeded.

| Concurrent requests per transport | REST p95 / p99 | MCP p95 / p99 | Combined searches/s | PostgreSQL CPU pressure |
| ---: | ---: | ---: | ---: | ---: |
| 2 | 42.4 / 60.9 ms | 42.6 / 59.7 ms | 227 | 52.7% |
| 4 | 67.0 / 89.4 ms | 64.6 / 86.7 ms | 288 | 77.1% |
| 8 | 73.7 / 103.6 ms | 75.3 / 101.4 ms | 424 | 76.8% |

All three concurrency levels missed the 20 ms origin p95 limit, including two requests in flight per transport. The eight-per-transport trial also missed the 100 ms p99 limit for this shorter, overlap-heavy fixture. The guest reported zero CPU steal time during the three runs. These are origin capacity measurements using the shorter fixture. The 403-file release gate retains its original concurrency and targets.

### Background worker pacing trial

The trial applies a delay before the next extraction, OCR or video claim when Linux reports a 10-second host CPU pressure average of at least 60%. A completed job taking at least 20 ms adds a delay of twice its elapsed time, capped at three seconds. The delay starts after the job records its outcome. The test uses a temporary Compose override for those three workers.

The normal and paced runs use the same release fixture and search gates. Each run resumes a 403-file import during edits and 18,000 searches per transport at concurrency eight. Two video uploads are queued before the import. Processing drain time runs from import completion to the first poll in which all 405 fixture assets have terminal scan, thumbnail, extraction, OCR, audio and video states. The timer therefore includes up to one polling interval plus the database check.

| Route | REST p95 / p99, normal → paced | MCP p95 / p99, normal → paced | Processing drain, normal → paced |
| --- | ---: | ---: | ---: |
| Hetzner origin | 67.3 / 95.5 ms → 53.3 / 76.1 ms | 67.0 / 95.5 ms → 54.1 / 77.0 ms | 36.4 → 45.3 s |
| Sweden HTTPS | 62.6 / 92.2 ms → 54.2 / 81.0 ms | 64.3 / 94.6 ms → 55.5 / 83.0 ms | 31.9 → 46.2 s |

All 144,000 searches succeeded. Each run observed concurrent import, edits, OCR and video, and each processed all 405 assets without a recorded failure. The expected 125 OCR results and five videos were ready in all four runs. The paced workers logged 201 extraction delays, 196 OCR delays and 13 video delays across both routes.

Pacing cut origin p95 by 13–14 ms and public p95 by 8–9 ms in this comparison. Both routes still exceeded their p95 limits. Processing finished 9.0 seconds later in the origin run and 14.4 seconds later in the public run. The temporary workers were replaced with the original images, the API and PostgreSQL kept their original starts, and the public readiness check passed.

### Skip unsupported jobs at scan completion

The scanner retains the first 16 bytes it already reads during the malware scan. After clearance, it uses the same OCR and media format checks as the workers to store unsupported outcomes for files those workers cannot process. The clearance, digest and job states are written in one transaction. Extraction and thumbnails still follow their existing paths. Existing jobs can run as before, and the change uses the current schema.

A local comparison used fresh PostgreSQL databases, the 403-file import with two preloaded videos, and a scanner test double for the synthetic files. All media processing used the regular workers. Both versions resumed the import, served 8,000 searches successfully, and finished with 125 OCR results and five videos. No fixture asset failed.

| Worker claim attempts | Previous scanner | Header-aware scanner |
| --- | ---: | ---: |
| Thumbnail | 405 | 405 |
| Extraction | 405 | 405 |
| OCR | 405 | 125 |
| Audio | 405 | 5 |
| Video | 405 | 5 |
| Total | 2,025 | 945 |

Processing drain time was 10.9 seconds after the import in the baseline and 8.8 seconds with the change. Search p95 was 23.5/25.8 ms for REST/MCP in the baseline and 20.2/22.2 ms with the change. Only the baseline observed full overlap among import, edits, OCR and video, so those latency measurements are directional. The worker claim reduction was verified directly. All 38 transport tests passed on PostgreSQL. The Hetzner gate remains open.

### Hetzner scan dispatch rollout

Coolify replaced the scan worker with `stowpot:test-dispatch-1c0cddbf4983`. Compose confirmed it was running one second after replacement began. The API, PostgreSQL, ClamAV and other worker container IDs and start times matched their pre-deployment values. The schema remained at migration `0016`.

The split gate used the normal worker settings, a resumed 403-file import, two preloaded videos, 40 edits and 18,000 searches per transport at concurrency eight. Both routes observed simultaneous import, edits, OCR and video. All 72,000 searches succeeded.

| Route | Transport | Mixed p50 / p95 / p99 | Successful requests/s |
| --- | --- | ---: | ---: |
| Hetzner origin loopback | REST | 26.8 / 65.0 / 89.8 ms | 256 |
| Hetzner origin loopback | MCP | 27.0 / 66.4 / 91.7 ms | 253 |
| Public HTTPS from Sweden | REST | 28.5 / 74.3 / 107.9 ms | 223 |
| Public HTTPS from Sweden | MCP | 30.0 / 76.3 / 109.8 ms | 212 |

On each route, all 405 assets finished with zero failures, 125 OCR results and five videos. The workers claimed 125 OCR jobs, five audio jobs and five video jobs. Extraction and thumbnails each claimed 405 jobs, yielding 945 claims in total across these five workers. The prior normal-priority fixtures had one OCR, audio and video claim per imported asset. Processing finished 33.5 seconds after the origin import and 34.1 seconds after the public import.

All four p99 readings passed their limits. Origin p95 was close to the latest normal-priority baseline of 67.3/67.0 ms for REST/MCP. Public p95 was higher than the 62.6/64.3 ms baseline. This run verified the queue savings and did not verify a search latency improvement. Both routes still exceeded their p95 limits. The fixtures were archived and the API was ready after the benchmark.

## Child device pairing

Migration 25 adds pairing to Apple-enabled instances. A child needs no Apple account or CMS workspace. Rate limit POST /v1/device/pairing at the proxy. The database holds at most 4096 outstanding requests. Issuing another code clears expired requests.

1. The device requests a code from POST /v1/device/pairing. Display the 12 hex digits in groups of four. Keep the separate device secret private and in memory.
2. Within ten minutes, a signed-in adult sends the lowercase code without spaces and a child display name to POST /v1/household/{membership}/pairings. The pending approval appears as a cancellable child invitation.
3. POST the device secret to /v1/device/approval. A 204 means pending. On 200 confirm the displayed household and child names, then POST the secret and approval ID to /v1/device/claim. Only one claim can succeed.
4. Save the returned token pair securely. Use /v1/device/household and /v1/device/household/{membership}/planner for the roster and revision-checked planner. No other household, account or CMS permissions are granted. Device sessions use the existing refresh and logout endpoints with 15-minute access and a fixed 30-day refresh deadline.

Each claim creates one child membership. Removing the member or signing out ends device access and removes the profile. A disconnected device may retain offline data. After expiration or lost credentials, revoke the old profile and pair again. Before deleting the last adult account, remove child profiles or add another adult.

## Adult tablet pairing

Migration 26 adds POST /v1/device/adult-pairing. An existing adult must explicitly approve that code with `adult_name` in place of `child_name`. The two code types cannot be interchanged. The preview includes the role and corresponding name. Claim, refresh, expiry and logout use the same flow as child devices.

Adult device tokens can manage invitations, pair devices and revoke other members under /v1/device/household/{membership}. They have no CMS or personal account access. A household that still has members must retain at least one adult with an Apple account for recovery. Revocation cancels the device's outstanding invitations and approvals.

## Foreground planner changes

An authenticated member can wait at `GET /v1/household/{membership}/planner/changes/{revision}`. Paired devices use the same path under `/v1/device/household`. A different revision returns immediately. Otherwise the server waits up to nine seconds without holding a database connection. Set the proxy response timeout above that interval.

Each API process wakes its own waiting readers after a successful write. Clients of another replica learn about the write at the next revision check. The response carries only the current revision. Read the planner through the normal membership checks and continue to send the expected revision on writes.

## Household people

Migration 29 preserves existing memberships. Device clients send the `Homepoint-People: 1` header on roster reads. Group members by `person_id` (defaults to the membership ID) and display `person_name` (defaults to the membership name). Keep the membership ID for authentication, revocation and private preferences.

An adult can POST `{"person_id":"…"}` to `members/{device}/person` under their membership path, or include `person_id` when approving a pairing. Only standalone paired devices can be combined with another person of the same role in the household. Linking moves task assignments and explicit reminder recipients in one transaction. Each access can be revoked independently. Revocation does not split previously combined tasks.

## Private household notification settings

Migration 27 adds per-membership choices. Use the same access token and membership as the planner at `/v1/household/{membership}/notifications` or `/v1/device/household/{membership}/notifications`. GET returns `{"todo":true,"reminder":true,"homework":true,"chore":true}` for a new member. PUT one change such as `{"kind":"homework","enabled":false}` and read the complete updated settings in the response.

Each member can read and change only their own settings. Removing the membership deletes them. Settings do not advance the shared planner revision. Clients refresh them separately and schedule alerts on the device. The API sends no push notifications.
