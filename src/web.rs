use crate::{
    assets::{self, Asset, AssetInput, UploadChunk},
    content_types::{self, ContentType, TypeInput, TypeSummary},
    credentials::{self, Principal},
    error::Error,
    ids::{AssetId, ContentTypeId, ItemId, TokenId, UserId},
    items::{self, CreateOutcome, Item, ItemInput, ItemPage, ListInput},
    mcp::CmsTools,
    pagination::{Page, PageQuery},
    storage::{Locations, Storage},
    users::{self, NewUser, User, UserAccess},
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
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::time::Instant;
use tracing::Instrument;
use uuid::Uuid;

const MAX_REQUEST_BYTES: usize = 96 * 1024;
const IDEMPOTENCY_KEY: &str = "idempotency-key";

pub fn router(pool: PgPool, storage: Storage) -> Router {
    let mcp_pool = pool.clone();
    let mcp_storage = storage.clone();
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MAX_REQUEST_BYTES)
        .enforce_origin_validation();
    let mcp = StreamableHttpService::new(
        move || Ok(CmsTools::new(mcp_pool.clone(), mcp_storage.clone())),
        LocalSessionManager::default().into(),
        config,
    );

    let protected = Router::new()
        .route("/v1/items", get(list_items).post(create_item))
        .route("/v1/items/{id}", get(get_item).put(revise_item))
        .route("/v1/items/{id}/assets", get(list_assets).post(create_asset))
        .route("/v1/assets/{id}", get(get_asset).patch(upload_chunk))
        .route("/v1/storage-locations", get(list_storage_locations))
        .route("/v1/content-types", get(list_types).post(create_type))
        .route("/v1/content-types/{id}", get(get_type).put(revise_type))
        .route("/v1/users", get(list_users).post(create_user))
        .route("/v1/users/{id}", get(get_user))
        .route("/v1/users/{id}/access", put(update_user_access))
        .route("/v1/users/{id}/tokens", post(issue_token))
        .route("/v1/tokens/{id}", delete(revoke_token))
        .route_service("/mcp", mcp)
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .route_layer(middleware::from_fn_with_state(pool.clone(), authenticate));

    Router::new()
        .route("/healthz", get(health))
        .route("/openapi.yaml", get(openapi))
        .merge(protected)
        .layer(Extension(storage))
        .layer(middleware::from_fn(trace_request))
        .with_state(pool)
}

async fn authenticate(State(pool): State<PgPool>, mut request: Request, next: Next) -> Response {
    let header = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let mut response = match credentials::authenticate(&pool, header).await {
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
    response
}

async fn trace_request(request: Request, next: Next) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
        .unwrap_or("<unmatched>");
    let request_id = Uuid::now_v7();
    let span = tracing::info_span!("http_request", method = %request.method(), route, %request_id);
    async move {
        let start = Instant::now();
        let response = next.run(request).await;
        let status = response.status();
        let elapsed_ms = start.elapsed().as_secs_f64() * 1_000.0;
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
    let response = match items::create(&pool, principal, input, idempotency_key).await? {
        CreateOutcome::Created(item) => {
            let location = format!("/v1/items/{}", item.id);
            (
                StatusCode::CREATED,
                [(header::LOCATION, location)],
                Json(item),
            )
                .into_response()
        }
        CreateOutcome::Replayed(item) => Json(item).into_response(),
    };
    Ok(response)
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
    Ok(match outcome {
        assets::CreateOutcome::Created(asset) => {
            let location = format!("/v1/assets/{}", asset.id);
            (
                StatusCode::CREATED,
                [(header::LOCATION, location)],
                Json(asset),
            )
                .into_response()
        }
        assets::CreateOutcome::Replayed(asset) => Json(asset).into_response(),
    })
}

async fn get_asset(
    State(pool): State<PgPool>,
    Extension(principal): Extension<Principal>,
    path: Result<Path<AssetId>, axum::extract::rejection::PathRejection>,
) -> Result<Json<Asset>, Error> {
    let Path(id) = path.map_err(|_| Error::Invalid("invalid asset ID"))?;
    assets::get(&pool, principal, id).await.map(Json)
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
    let chunk = UploadChunk {
        offset,
        sha256,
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
            | Self::TokenNotFound => StatusCode::NOT_FOUND,
            Self::Conflict(_) | Self::UploadOffset(_) => StatusCode::CONFLICT,
            Self::UploadBody => StatusCode::BAD_REQUEST,
            Self::UploadTimeout => StatusCode::REQUEST_TIMEOUT,
            Self::UploadBusy | Self::StorageUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::Storage(ref error) if error.kind() == std::io::ErrorKind::StorageFull => {
                StatusCode::INSUFFICIENT_STORAGE
            }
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
        response
    }
}
