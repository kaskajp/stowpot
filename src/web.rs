mod assistants;
mod devices;
mod households;

use crate::{
    apple::{self, AppleSignIn},
    asset_revisions,
    assets::{self, Asset, AssetInput, UploadChunk},
    audio::{self, Audio},
    content_types::{self, ContentType, TypeInput, TypeSummary},
    credentials::{self, Principal},
    download,
    error::Error,
    extraction::{self, Extraction},
    grants::{self, IssuedGrant, Kind},
    idempotency::CreateOutcome,
    ids::{
        AssetId, AuditEventId, ContentTypeId, ItemId, MediaGrantId, TokenId, UserId, VideoVariantId,
    },
    image_enrichment::{self, Enrichment, Suggestions},
    imports::{self, ImportFile, ImportFileInput, ImportSummary},
    items::{self, Item, ItemInput, ItemPage, ListInput},
    lifecycle::{self, Archive, AuditEvent, Retention, TrashedAsset},
    mcp::CmsTools,
    metrics::{self, HttpMetrics},
    oauth::{self, OAuth},
    pagination::{Page, PageQuery},
    personal,
    public_assets::{self, PublicLink},
    storage::{Locations, Storage, UploadClass},
    thumbnails::{self, Thumbnail},
    users::{self, NewUser, User, UserAccess},
    video::{self, Video},
};
use axum::{
    Extension, Json, Router,
    extract::{
        DefaultBodyLimit, MatchedPath, Path, Query, Request, State, rejection::JsonRejection,
    },
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use std::time::Instant;
use tracing::Instrument;
use uuid::Uuid;

const MAX_REQUEST_BYTES: usize = 96 * 1024;
const IDEMPOTENCY_KEY: &str = "idempotency-key";

pub fn router(pool: PgPool, storage: Storage) -> Router {
    router_with_media_grants(pool, storage, false)
}

#[derive(Clone, Copy)]
struct MediaGrantsEnabled(bool);

pub fn router_with_media_grants(pool: PgPool, storage: Storage, media_grants: bool) -> Router {
    router_with_options(pool, storage, media_grants, None, None)
}

pub fn router_with_options(
    pool: PgPool,
    storage: Storage,
    media_grants: bool,
    oauth: Option<OAuth>,
    public_url: Option<&reqwest::Url>,
) -> Router {
    router_with_sign_in(pool, storage, media_grants, oauth, public_url, None)
}

pub fn router_with_sign_in(
    pool: PgPool,
    storage: Storage,
    media_grants: bool,
    oauth: Option<OAuth>,
    public_url: Option<&reqwest::Url>,
    apple: Option<AppleSignIn>,
) -> Router {
    let mcp_pool = pool.clone();
    let mcp_storage = storage.clone();
    let mut config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MAX_REQUEST_BYTES)
        .enforce_origin_validation();
    if let Some(host) = public_url.and_then(reqwest::Url::host_str) {
        config.allowed_hosts.push(host.to_owned());
    }
    let mcp = StreamableHttpService::new(
        move || {
            Ok(CmsTools::new(
                mcp_pool.clone(),
                mcp_storage.clone(),
                media_grants,
            ))
        },
        LocalSessionManager::default().into(),
        config,
    );

    let mut protected = Router::new()
        .route("/v1/metrics", get(get_metrics))
        .route("/v1/audit-events", get(list_audit))
        .route("/v1/items", get(list_items).post(create_item))
        .route("/v1/items/{id}", get(get_item).put(revise_item))
        .route(
            "/v1/items/{id}/archive",
            post(archive_item).delete(restore_item),
        )
        .route("/v1/items/{id}/assets", get(list_assets).post(create_asset))
        .route(
            "/v1/assets/{id}",
            get(get_asset).patch(upload_chunk).delete(trash_asset),
        )
        .route("/v1/assets/{id}/restore", post(restore_asset))
        .route(
            "/v1/assets/{id}/revisions",
            get(list_asset_revisions).post(begin_replacement),
        )
        .route(
            "/v1/assets/{id}/public-link",
            put(publish_asset).delete(unpublish_asset),
        )
        .route("/v1/assets/{id}/media-grants", post(issue_media_grant))
        .route("/v1/media-grants/{id}", delete(revoke_media_grant))
        .route("/v1/assets/{id}/purge", post(purge_asset))
        .route("/v1/trash", get(list_trash))
        .route(
            "/v1/settings/trash-retention",
            get(get_retention).put(set_retention),
        )
        .route("/v1/assets/{id}/content", get(download_asset))
        .route("/v1/assets/{id}/audio", get(get_audio))
        .route("/v1/assets/{id}/audio/content", get(read_audio))
        .route("/v1/assets/{id}/video", get(get_video))
        .route("/v1/assets/{id}/video/master.m3u8", get(get_video_master))
        .route(
            "/v1/assets/{id}/video/{variant}/{part}",
            get(read_video_part),
        )
        .route("/v1/assets/{id}/extraction", get(get_extraction))
        .route(
            "/v1/assets/{id}/image-enrichment",
            get(get_image_enrichment)
                .put(review_image_enrichment)
                .delete(remove_image_enrichment),
        )
        .route(
            "/v1/assets/{id}/image-enrichment/retry",
            post(retry_image_enrichment),
        )
        .route("/v1/assets/{id}/thumbnail", get(get_thumbnail))
        .route("/v1/assets/{id}/thumbnail/content", get(read_thumbnail))
        .route("/v1/assets/{id}/scan-retry", post(retry_asset_scan))
        .route("/v1/imports/{id}", get(get_import).put(open_import))
        .route(
            "/v1/imports/{id}/files",
            get(list_import_files).put(register_import_file),
        )
        .route("/v1/storage-locations", get(list_storage_locations))
        .route("/v1/content-types", get(list_types).post(create_type))
        .route("/v1/content-types/{id}", get(get_type).put(revise_type))
        .route("/v1/users", get(list_users).post(create_user))
        .route("/v1/users/{id}", get(get_user))
        .route("/v1/users/{id}/access", put(update_user_access))
        .route("/v1/users/{id}/tokens", post(issue_token))
        .route(
            "/v1/users/{id}/oauth-invitations",
            post(issue_oauth_invitation),
        )
        .route("/v1/tokens/{id}", delete(revoke_token))
        .route_service("/mcp", mcp);
    if apple.is_some() {
        protected = protected
            .route("/v1/account", delete(delete_account))
            .merge(households::routes());
    }
    let protected = protected
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .route_layer(middleware::from_fn_with_state(pool.clone(), authenticate));

    let mut app = Router::new()
        .route("/healthz", get(health))
        .route("/openapi.yaml", get(openapi))
        .merge(
            Router::new()
                .route(
                    "/v1/public/assets/{id}",
                    get(download_public_asset).options(media_preflight),
                )
                .layer(middleware::from_fn(shared_media_response)),
        )
        .merge(protected);
    if apple.is_some() {
        app = app
            .route(
                "/v1/calendars/{file}",
                get(households::calendar).layer(middleware::from_fn(no_store)),
            )
            .merge(assistants::gateway())
            .merge(devices::routes())
            .merge(
                Router::new()
                    .route("/v1/auth/apple", post(apple_sign_in))
                    .route("/v1/auth/refresh", post(refresh_session))
                    .route("/v1/auth/logout", post(sign_out))
                    .layer(DefaultBodyLimit::max(24 * 1024))
                    .layer(middleware::from_fn(no_store)),
            );
    }
    if oauth.is_some() {
        app = app
            .route("/.well-known/oauth-protected-resource", get(oauth_metadata))
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(oauth_metadata),
            )
            .route(
                "/v1/oauth/invitations/redeem",
                post(redeem_oauth_invitation),
            );
    }
    if media_grants {
        app = app.merge(
            Router::new()
                .route(
                    "/v1/media-grants/{token}/content",
                    get(granted_content).options(media_preflight),
                )
                .route(
                    "/v1/media-grants/{token}/video/master.m3u8",
                    get(granted_master).options(media_preflight),
                )
                .route(
                    "/v1/media-grants/{token}/video/{variant}/{part}",
                    get(granted_video_part).options(media_preflight),
                )
                .layer(middleware::from_fn(shared_media_response)),
        );
    }
    if let Some(provider) = apple {
        app = app
            .layer(Extension(provider))
            .layer(Extension(crate::households::PlannerEvents::new()));
    }
    app.layer(Extension(MediaGrantsEnabled(media_grants)))
        .layer(Extension(oauth))
        .layer(Extension(storage))
        .layer(middleware::from_fn(trace_request))
        .layer(Extension(HttpMetrics::default()))
        .with_state(pool)
}

async fn publish_asset(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<PublicLink>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    public_assets::publish(&pool, principal, id).await.map(Json)
}

async fn unpublish_asset(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<StatusCode, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    public_assets::unpublish(&pool, principal, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn download_public_asset(
    State(pool): State<PgPool>,
    Extension(storage): Extension<Storage>,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let Path(id) = path.map_err(|_| Error::AssetNotFound)?;
    let asset = public_assets::resolve(&pool, id).await?;
    let mp4 = std::path::Path::new(&asset.filename)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mp4"));
    let mut response = download::serve(&storage, asset, headers).await?;
    if mp4 {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("video/mp4"),
        );
        response.headers_mut().insert(
            header::CONTENT_DISPOSITION,
            header::HeaderValue::from_static("inline"),
        );
    }
    Ok(response)
}

async fn issue_media_grant(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    Extension(enabled): Extension<MediaGrantsEnabled>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
    body: Result<Json<grants::Input>, JsonRejection>,
) -> Result<(StatusCode, Json<IssuedGrant>), Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    let Json(input) = body.map_err(json_error)?;
    let grant = grants::issue(&pool, enabled.0, principal, id, input).await?;
    Ok((StatusCode::CREATED, Json(grant)))
}

async fn begin_replacement(
    State(pool): State<PgPool>,
    Extension(storage): Extension<Storage>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
    headers: HeaderMap,
    body: Result<Json<AssetInput>, JsonRejection>,
) -> Result<Response, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    let Json(input) = body.map_err(json_error)?;
    let key = idempotency_key(&headers)?.ok_or(Error::Invalid(
        "Idempotency-Key is required for replacements",
    ))?;
    let outcome = asset_revisions::create(&pool, &storage, principal, id, input, key).await?;
    Ok(asset_response(outcome))
}

async fn list_asset_revisions(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
    query: Result<Query<PageQuery<AssetId>>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page<Asset, AssetId>>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    let Query(page) = query.map_err(|_| Error::Invalid("invalid revision page query"))?;
    asset_revisions::list(&pool, principal, id, page)
        .await
        .map(Json)
}

async fn revoke_media_grant(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<MediaGrantId>, axum::extract::rejection::PathRejection>,
) -> Result<StatusCode, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid media grant ID"))?;
    grants::revoke(&pool, principal, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn media_preflight() -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn shared_media_response(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (
            header::HeaderName::from_static("referrer-policy"),
            "no-referrer",
        ),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS"),
        (header::ACCESS_CONTROL_ALLOW_HEADERS, "Range"),
        (
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Accept-Ranges, Content-Range",
        ),
    ] {
        response
            .headers_mut()
            .insert(name, header::HeaderValue::from_static(value));
    }
    response
}

async fn granted_content(
    State(pool): State<PgPool>,
    Extension(storage): Extension<Storage>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let Path(token) = path.map_err(|_| Error::Unauthenticated)?;
    let grant = grants::resolve(&pool, &token).await?;
    match grant.kind {
        Kind::Thumbnail => {
            let jpeg = thumbnails::read(&pool, &storage, grant.principal, grant.asset_id).await?;
            Ok(thumbnail_response(jpeg))
        }
        Kind::Audio => audio::read(&pool, &storage, grant.principal, grant.asset_id, headers).await,
        Kind::Video => Err(Error::Unauthenticated),
    }
}

async fn granted_master(
    State(pool): State<PgPool>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
) -> Result<Response, Error> {
    let Path(token) = path.map_err(|_| Error::Unauthenticated)?;
    let grant = grants::resolve(&pool, &token).await?;
    if grant.kind != Kind::Video {
        return Err(Error::Unauthenticated);
    }
    video::master(&pool, grant.principal, grant.asset_id).await
}

async fn granted_video_part(
    State(pool): State<PgPool>,
    Extension(storage): Extension<Storage>,
    path: Result<Path<(String, VideoVariantId, String)>, axum::extract::rejection::PathRejection>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let Path((token, variant, part)) = path.map_err(|_| Error::Unauthenticated)?;
    let grant = grants::resolve(&pool, &token).await?;
    if grant.kind != Kind::Video {
        return Err(Error::Unauthenticated);
    }
    video::read(
        &pool,
        &storage,
        grant.principal,
        grant.asset_id,
        variant,
        &part,
        headers,
    )
    .await
}

async fn authenticate(
    State(pool): State<PgPool>,
    Extension(oauth): Extension<Option<OAuth>>,
    apple: Option<Extension<AppleSignIn>>,
    mut request: Request,
    next: Next,
) -> Response {
    let header = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let bearer = header
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token);
    let authentication = match (bearer, apple, oauth.as_ref()) {
        (Some(token), Some(Extension(provider)), _)
            if token.starts_with(personal::ACCESS_PREFIX) =>
        {
            provider.accounts().authenticate(&pool, token).await
        }
        (Some(token), _, Some(oauth)) if !token.starts_with("stowpot_") => {
            oauth.authenticate(&pool, header).await
        }
        _ => credentials::authenticate(&pool, header).await,
    };
    let mut response = match authentication {
        Ok(principal) => {
            request.extensions_mut().insert(principal);
            next.run(request).await
        }
        Err(error) => error.into_response(),
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if response.status() == StatusCode::UNAUTHORIZED
        && let Some(oauth) = oauth
    {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, oauth.challenge());
    }
    response
}

async fn trace_request(request: Request, next: Next) -> Response {
    let matched = request.extensions().get::<MatchedPath>().cloned();
    let metrics = request.extensions().get::<HttpMetrics>().cloned();
    let route = matched
        .as_ref()
        .map(MatchedPath::as_str)
        .unwrap_or("<unmatched>");
    let request_id = Uuid::now_v7();
    let span = tracing::info_span!("http_request", method = %request.method(), route, %request_id);
    async move {
        let start = Instant::now();
        let response = next.run(request).await;
        let status = response.status();
        let seconds = start.elapsed().as_secs_f64();
        let elapsed_ms = seconds * 1_000.0;
        if let Some(metrics) = metrics {
            metrics.observe(
                matched
                    .as_ref()
                    .map(MatchedPath::as_str)
                    .unwrap_or("<unmatched>"),
                status.as_u16(),
                seconds,
            );
        }
        if status.is_server_error() {
            tracing::error!(status = status.as_u16(), elapsed_ms, "request failed");
        } else {
            tracing::debug!(status = status.as_u16(), elapsed_ms, "request completed");
        }
        response
    }
    .instrument(span)
    .await
}

async fn get_metrics(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    Extension(storage): Extension<Storage>,
    Extension(metrics): Extension<HttpMetrics>,
) -> Result<Response, Error> {
    let body = metrics::render(&pool, principal, &storage, &metrics).await?;
    Ok((
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response())
}

async fn list_audit(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    query: Result<Query<PageQuery<AuditEventId>>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page<AuditEvent, AuditEventId>>, Error> {
    let Query(page) = query.map_err(|_| Error::Invalid("invalid audit page query"))?;
    lifecycle::list_audit(&pool, principal, page)
        .await
        .map(Json)
}

async fn health(State(pool): State<PgPool>) -> impl IntoResponse {
    match sqlx::query("SELECT 1").execute(&pool).await {
        Ok(_) => (StatusCode::OK, Json(json!({ "status": "ready" }))),
        Err(error) => {
            Error::Database(error).report();
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "status": "unavailable" })),
            )
        }
    }
}

async fn openapi() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/yaml")],
        include_str!("../docs/openapi.yaml"),
    )
}

async fn create_item(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: Result<Json<ItemInput>, JsonRejection>,
) -> Result<Response, Error> {
    let Json(input) = body.map_err(json_error)?;
    let idempotency_key = idempotency_key(&headers)?;
    let outcome = items::create(&pool, principal, input, idempotency_key).await?;
    Ok(create_response(outcome, |item| {
        format!("/v1/items/{}", item.id)
    }))
}

fn asset_response(outcome: CreateOutcome<Asset>) -> Response {
    create_response(outcome, |asset| format!("/v1/assets/{}", asset.id))
}

fn create_response<T: Serialize>(
    outcome: CreateOutcome<T>,
    location: impl FnOnce(&T) -> String,
) -> Response {
    match outcome {
        CreateOutcome::Created(value) => (
            StatusCode::CREATED,
            [(header::LOCATION, location(&value))],
            Json(value),
        )
            .into_response(),
        CreateOutcome::Replayed(value) => Json(value).into_response(),
    }
}

fn idempotency_key(headers: &HeaderMap) -> Result<Option<&str>, Error> {
    headers
        .get(IDEMPOTENCY_KEY)
        .map(|value| {
            value
                .to_str()
                .map_err(|_| Error::Invalid("invalid Idempotency-Key header"))
        })
        .transpose()
}

async fn create_asset(
    State(pool): State<PgPool>,
    Extension(storage): Extension<Storage>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<ItemId>, axum::extract::rejection::PathRejection>,
    headers: HeaderMap,
    body: Result<Json<AssetInput>, JsonRejection>,
) -> Result<Response, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid item ID"))?;
    let Json(input) = body.map_err(json_error)?;
    let outcome = assets::create(
        &pool,
        &storage,
        principal,
        id,
        input,
        idempotency_key(&headers)?,
    )
    .await?;
    Ok(asset_response(outcome))
}

async fn get_asset(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Asset>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    assets::get(&pool, principal, id).await.map(Json)
}

async fn download_asset(
    State(pool): State<PgPool>,
    Extension(storage): Extension<Storage>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    let asset = assets::get(&pool, principal, id).await?;
    download::serve(&storage, asset, headers).await
}

async fn get_audio(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Audio>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    audio::get(&pool, principal, id).await.map(Json)
}

async fn archive_item(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<ItemId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Item>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid item ID"))?;
    lifecycle::set_archive(&pool, principal, id, Archive::Archive)
        .await
        .map(Json)
}

async fn restore_item(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<ItemId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Item>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid item ID"))?;
    lifecycle::set_archive(&pool, principal, id, Archive::Restore)
        .await
        .map(Json)
}

async fn trash_asset(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<TrashedAsset>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    lifecycle::trash(&pool, principal, id).await.map(Json)
}

async fn restore_asset(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Asset>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    lifecycle::restore(&pool, principal, id).await.map(Json)
}

async fn purge_asset(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<StatusCode, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    lifecycle::request_purge(&pool, principal, id).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn list_trash(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    query: Result<Query<PageQuery<AssetId>>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page<TrashedAsset, AssetId>>, Error> {
    let Query(page) = query.map_err(|_| Error::Invalid("invalid trash page query"))?;
    lifecycle::list_trash(&pool, principal, page)
        .await
        .map(Json)
}

async fn get_retention(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Retention>, Error> {
    lifecycle::retention(&pool, principal).await.map(Json)
}

async fn set_retention(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    body: Result<Json<Retention>, JsonRejection>,
) -> Result<Json<Retention>, Error> {
    let Json(retention) = body.map_err(json_error)?;
    lifecycle::set_retention(&pool, principal, retention)
        .await
        .map(Json)
}

async fn read_audio(
    State(pool): State<PgPool>,
    Extension(storage): Extension<Storage>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    audio::read(&pool, &storage, principal, id, headers).await
}

async fn get_video(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Video>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    video::get(&pool, principal, id).await.map(Json)
}

async fn get_video_master(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Response, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    video::master(&pool, principal, id).await
}

async fn read_video_part(
    State(pool): State<PgPool>,
    Extension(storage): Extension<Storage>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<(AssetId, VideoVariantId, String)>, axum::extract::rejection::PathRejection>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let Path((asset, variant, part)) =
        path.map_err(|_| Error::Invalid("invalid video part path"))?;
    video::read(&pool, &storage, principal, asset, variant, &part, headers).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtractionQuery {
    #[serde(default)]
    include_text: bool,
}

async fn get_extraction(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
    query: Result<Query<ExtractionQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Extraction>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    let Query(query) = query.map_err(|_| Error::Invalid("invalid extraction query"))?;
    extraction::get(&pool, principal, id, query.include_text)
        .await
        .map(Json)
}

async fn get_image_enrichment(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Enrichment>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    image_enrichment::get(&pool, principal, id).await.map(Json)
}

async fn review_image_enrichment(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
    body: Result<Json<Suggestions>, JsonRejection>,
) -> Result<Json<Enrichment>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    let Json(suggestions) = body.map_err(json_error)?;
    image_enrichment::review(&pool, principal, id, suggestions)
        .await
        .map(Json)
}

async fn remove_image_enrichment(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<StatusCode, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    image_enrichment::remove(&pool, principal, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn retry_image_enrichment(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Enrichment>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    image_enrichment::retry(&pool, principal, id)
        .await
        .map(Json)
}

async fn get_thumbnail(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Thumbnail>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    thumbnails::get(&pool, principal, id).await.map(Json)
}

async fn read_thumbnail(
    State(pool): State<PgPool>,
    Extension(storage): Extension<Storage>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Response, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    let jpeg = thumbnails::read(&pool, &storage, principal, id).await?;
    Ok(thumbnail_response(jpeg))
}

fn thumbnail_response(jpeg: Vec<u8>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        jpeg,
    )
        .into_response()
}

async fn retry_asset_scan(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Asset>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    assets::retry_scan(&pool, principal, id).await.map(Json)
}

async fn list_assets(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<ItemId>, axum::extract::rejection::PathRejection>,
    query: Result<Query<PageQuery<AssetId>>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page<Asset, AssetId>>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid item ID"))?;
    let Query(page) = query.map_err(|_| Error::Invalid("invalid cursor or limit"))?;
    assets::list(&pool, principal, id, page).await.map(Json)
}

async fn open_import(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
) -> Result<StatusCode, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid import ID"))?;
    imports::open(&pool, principal, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn register_import_file(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    body: Result<Json<ImportFileInput>, JsonRejection>,
) -> Result<StatusCode, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid import ID"))?;
    let Json(input) = body.map_err(json_error)?;
    imports::register_file(&pool, principal, id, input).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_import(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
) -> Result<Json<ImportSummary>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid import ID"))?;
    imports::get(&pool, principal, id).await.map(Json)
}

async fn list_import_files(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    query: Result<Query<PageQuery<AssetId>>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page<ImportFile, AssetId>>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid import ID"))?;
    let Query(page) = query.map_err(|_| Error::Invalid("invalid cursor or limit"))?;
    imports::list_files(&pool, principal, id, page)
        .await
        .map(Json)
}

async fn list_storage_locations(Extension(storage): Extension<Storage>) -> Json<Locations> {
    Json(storage.list())
}

async fn upload_chunk(
    State(pool): State<PgPool>,
    Extension(storage): Extension<Storage>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
    request: Request,
) -> Result<Response, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    let headers = request.headers();
    let is_binary = headers.get(header::CONTENT_TYPE).is_some_and(|kind| {
        kind.as_bytes()
            .eq_ignore_ascii_case(b"application/octet-stream")
    });
    if !is_binary {
        return Err(Error::UnsupportedMediaType("application/octet-stream"));
    }
    let offset = headers
        .get("upload-offset")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|offset| *offset >= 0)
        .ok_or(Error::Invalid(
            "Upload-Offset must be a nonnegative byte offset",
        ))?;
    let sha256 = headers
        .get("upload-sha256")
        .map(|value| {
            let mut digest = [0; 32];
            hex::decode_to_slice(value.as_bytes(), &mut digest)
                .map(|_| digest)
                .map_err(|_| {
                    Error::Invalid("Upload-SHA256 must be a 64-digit hexadecimal SHA-256 digest")
                })
        })
        .transpose()?;
    let class = match headers
        .get("stowpot-upload-class")
        .map(|value| value.as_bytes())
    {
        Some(b"bulk") => UploadClass::Bulk,
        None | Some(b"interactive") => UploadClass::Interactive,
        Some(_) => {
            return Err(Error::Invalid(
                "Stowpot-Upload-Class must be bulk or interactive",
            ));
        }
    };
    let chunk = UploadChunk {
        offset,
        sha256,
        class,
        body: request.into_body(),
    };
    let asset = assets::upload(&pool, &storage, principal, id, chunk).await?;
    Ok((
        [("upload-offset", asset.uploaded_bytes.to_string())],
        Json(asset),
    )
        .into_response())
}

async fn list_items(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    query: Result<Query<ListInput>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<ItemPage>, Error> {
    let Query(query) =
        query.map_err(|_| Error::Invalid("invalid cursor, limit, or search parameters"))?;
    items::list(&pool, principal, query).await.map(Json)
}

async fn get_item(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<ItemId>, axum::extract::rejection::PathRejection>,
    query: Result<Query<ItemRevisionQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Item>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid item ID"))?;
    let Query(query) = query.map_err(|_| Error::Invalid("invalid item revision"))?;
    items::get(&pool, principal, id, query.revision)
        .await
        .map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemRevisionQuery {
    revision: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviseBody {
    expected_revision: i32,
    item: ItemInput,
}

async fn revise_item(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<ItemId>, axum::extract::rejection::PathRejection>,
    body: Result<Json<ReviseBody>, JsonRejection>,
) -> Result<Json<Item>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid item ID"))?;
    let Json(input) = body.map_err(json_error)?;
    items::revise(&pool, principal, id, input.expected_revision, input.item)
        .await
        .map(Json)
}

async fn create_type(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    body: Result<Json<TypeInput>, JsonRejection>,
) -> Result<Response, Error> {
    let Json(input) = body.map_err(json_error)?;
    let content_type = content_types::create(&pool, principal, input).await?;
    let location = format!("/v1/content-types/{}", content_type.id);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(content_type),
    )
        .into_response())
}

async fn get_type(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<ContentTypeId>, axum::extract::rejection::PathRejection>,
    query: Result<Query<TypeVersionQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<ContentType>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid content type ID"))?;
    let Query(query) = query.map_err(|_| Error::Invalid("invalid schema version"))?;
    content_types::get(&pool, principal, id, query.version)
        .await
        .map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TypeVersionQuery {
    version: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviseTypeBody {
    expected_version: i32,
    schema: TypeInput,
}

async fn revise_type(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<ContentTypeId>, axum::extract::rejection::PathRejection>,
    body: Result<Json<ReviseTypeBody>, JsonRejection>,
) -> Result<Json<ContentType>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid content type ID"))?;
    let Json(input) = body.map_err(json_error)?;
    content_types::revise(&pool, principal, id, input.expected_version, input.schema)
        .await
        .map(Json)
}

async fn list_types(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    query: Result<Query<PageQuery<ContentTypeId>>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page<TypeSummary, ContentTypeId>>, Error> {
    let Query(page) = query.map_err(|_| Error::Invalid("invalid cursor or limit"))?;
    content_types::list(&pool, principal, page).await.map(Json)
}

async fn create_user(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    body: Result<Json<NewUser>, JsonRejection>,
) -> Result<Response, Error> {
    let Json(input) = body.map_err(json_error)?;
    let user = users::create(&pool, principal, input).await?;
    let location = format!("/v1/users/{}", user.id);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(user),
    )
        .into_response())
}

async fn list_users(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    query: Result<Query<PageQuery<UserId>>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Page<User, UserId>>, Error> {
    let Query(page) = query.map_err(|_| Error::Invalid("invalid cursor or limit"))?;
    users::list(&pool, principal, page).await.map(Json)
}

async fn get_user(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<UserId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<User>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid user ID"))?;
    users::get(&pool, principal, id).await.map(Json)
}

async fn update_user_access(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<UserId>, axum::extract::rejection::PathRejection>,
    body: Result<Json<UserAccess>, JsonRejection>,
) -> Result<Json<User>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid user ID"))?;
    let Json(access) = body.map_err(json_error)?;
    users::update_access(&pool, principal, id, access)
        .await
        .map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueTokenBody {
    scope: credentials::Scope,
}

async fn issue_token(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<UserId>, axum::extract::rejection::PathRejection>,
    body: Result<Json<IssueTokenBody>, JsonRejection>,
) -> Result<(StatusCode, Json<credentials::IssuedToken>), Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid user ID"))?;
    let Json(input) = body.map_err(json_error)?;
    let issued = credentials::issue_for_user(&pool, principal, id, input.scope).await?;
    Ok((StatusCode::CREATED, Json(issued)))
}

async fn revoke_token(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<TokenId>, axum::extract::rejection::PathRejection>,
) -> Result<StatusCode, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid token ID"))?;
    credentials::revoke_as_admin(&pool, principal, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn json_error(rejection: JsonRejection) -> Error {
    match rejection.status() {
        StatusCode::PAYLOAD_TOO_LARGE => Error::TooLarge,
        StatusCode::UNSUPPORTED_MEDIA_TYPE => Error::UnsupportedMediaType("application/json"),
        _ => Error::Invalid("invalid JSON request body"),
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        self.report();
        let status = match self {
            Self::Invalid(_) | Self::InvalidField { .. } => StatusCode::BAD_REQUEST,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::UnsupportedMediaType(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::Unauthenticated => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound
            | Self::UserNotFound
            | Self::TypeNotFound
            | Self::AssetNotFound
            | Self::ImportNotFound
            | Self::TokenNotFound => StatusCode::NOT_FOUND,
            Self::Conflict(_) | Self::UploadOffset(_) => StatusCode::CONFLICT,
            Self::RangeNotSatisfiable(_) => StatusCode::RANGE_NOT_SATISFIABLE,
            Self::UploadBody => StatusCode::BAD_REQUEST,
            Self::UploadTimeout => StatusCode::REQUEST_TIMEOUT,
            Self::PairingBusy => StatusCode::TOO_MANY_REQUESTS,
            Self::UploadBusy | Self::StorageUnavailable | Self::IdentityProviderUnavailable => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::StorageFull | Self::QuotaExceeded => StatusCode::INSUFFICIENT_STORAGE,
            Self::StorageInconsistent | Self::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Database(_) | Self::Serialization(_) | Self::Entropy => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        let mut response = (status, Json(self.public_body())).into_response();
        if status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                header::HeaderValue::from_static("Bearer"),
            );
        }
        if let Self::RangeNotSatisfiable(size) = self
            && let Ok(value) = format!("bytes */{size}").parse()
        {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
        response
    }
}

async fn oauth_metadata(Extension(oauth): Extension<Option<OAuth>>) -> Response {
    oauth.map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |oauth| Json(oauth.metadata()).into_response(),
    )
}

async fn issue_oauth_invitation(
    State(pool): State<PgPool>,
    Extension(oauth): Extension<Option<OAuth>>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<UserId>, axum::extract::rejection::PathRejection>,
    body: Result<Json<oauth::InvitationInput>, JsonRejection>,
) -> Result<(StatusCode, Json<oauth::Invitation>), Error> {
    let oauth = oauth.ok_or(Error::Forbidden("OAuth is disabled"))?;
    let Path(id) = path.map_err(|_| Error::Invalid("invalid user ID"))?;
    let Json(input) = body.map_err(json_error)?;
    let invitation = oauth::invite(&pool, principal, id, &input.subject, oauth.issuer()).await?;
    Ok((StatusCode::CREATED, Json(invitation)))
}

async fn redeem_oauth_invitation(
    State(pool): State<PgPool>,
    Extension(oauth): Extension<Option<OAuth>>,
    headers: HeaderMap,
    body: Result<Json<oauth::RedeemInput>, JsonRejection>,
) -> Result<Response, Error> {
    let oauth = oauth.ok_or(Error::NotFound)?;
    let Json(input) = body.map_err(json_error)?;
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|token| token.to_str().ok());
    let mut response = match oauth.redeem(&pool, token, &input.code).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => error.into_response(),
    };
    if response.status() == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, oauth.challenge());
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn apple_sign_in(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
    body: Result<Json<apple::SignIn>, JsonRejection>,
) -> Result<Json<personal::Session>, Error> {
    apple
        .sign_in(&pool, body.map_err(json_error)?.0)
        .await
        .map(Json)
}

async fn refresh_session(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
    body: Result<Json<personal::Refresh>, JsonRejection>,
) -> Result<Json<personal::Session>, Error> {
    let input = body.map_err(json_error)?.0;
    let accounts = apple.accounts();
    if input
        .refresh_token
        .starts_with(crate::households::devices::REFRESH_PREFIX)
    {
        return crate::households::devices::refresh(
            &pool,
            &accounts.client_id,
            &input.refresh_token,
        )
        .await
        .map(Json);
    }
    accounts.refresh(&pool, input).await.map(Json)
}

async fn sign_out(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
    body: Result<Json<personal::Refresh>, JsonRejection>,
) -> Result<StatusCode, Error> {
    let input = body.map_err(json_error)?.0;
    let accounts = apple.accounts();
    if input
        .refresh_token
        .starts_with(crate::households::devices::REFRESH_PREFIX)
    {
        crate::households::devices::logout(&pool, &accounts.client_id, &input.refresh_token)
            .await?;
    } else {
        accounts.sign_out(&pool, input).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_account(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
    Extension(principal): Extension<Principal>,
    body: Result<Json<apple::DeleteAccount>, JsonRejection>,
) -> Result<StatusCode, Error> {
    apple
        .delete_account(&pool, principal, body.map_err(json_error)?.0)
        .await?;
    Ok(StatusCode::ACCEPTED)
}
