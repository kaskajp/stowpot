use super::{AppleSignIn, MAX_REQUEST_BYTES, json_error, no_store};
use crate::{
    error::Error,
    households::{Actor, Edit, Household, Planner, Role, devices},
    personal::Session,
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .nest("/v1/device/household", super::households::administration())
        .route("/v1/device/pairing", post(start))
        .route("/v1/device/adult-pairing", post(start_adult))
        .route("/v1/device/approval", post(preview))
        .route("/v1/device/claim", post(claim))
        .route("/v1/device/household", get(lookup))
        .route(
            "/v1/device/household/{membership}/planner",
            get(read).put(write),
        )
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .layer(middleware::from_fn(no_store))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(untagged)]
pub(super) enum Approval {
    Child { code: String, child_name: String },
    Adult { code: String, adult_name: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    device_secret: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    device_secret: String,
    approval_id: Uuid,
}

async fn start(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
) -> Result<Json<devices::Challenge>, Error> {
    devices::start(&pool, &apple.accounts().client_id, Role::Child)
        .await
        .map(Json)
}

async fn start_adult(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
) -> Result<Json<devices::Challenge>, Error> {
    devices::start(&pool, &apple.accounts().client_id, Role::Adult)
        .await
        .map(Json)
}

pub(super) async fn approve(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
    actor: Actor,
    Path(membership): Path<Uuid>,
    body: Result<Json<Approval>, JsonRejection>,
) -> Result<StatusCode, Error> {
    let Json(input) = body.map_err(json_error)?;
    let (code, name, role) = match input {
        Approval::Child { code, child_name } => (code, child_name, Role::Child),
        Approval::Adult { code, adult_name } => (code, adult_name, Role::Adult),
    };
    devices::approve(
        &pool,
        actor,
        membership,
        &apple.accounts().client_id,
        &code,
        &name,
        role,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn preview(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
    body: Result<Json<Proof>, JsonRejection>,
) -> Result<Response, Error> {
    let Json(input) = body.map_err(json_error)?;
    Ok(
        match devices::preview(&pool, &apple.accounts().client_id, &input.device_secret).await? {
            None => StatusCode::NO_CONTENT.into_response(),
            Some(approval) => Json(approval).into_response(),
        },
    )
}

async fn claim(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
    body: Result<Json<Claim>, JsonRejection>,
) -> Result<Json<Session>, Error> {
    let Json(input) = body.map_err(json_error)?;
    devices::claim(
        &pool,
        &apple.accounts().client_id,
        &input.device_secret,
        input.approval_id,
    )
    .await
    .map(Json)
}

pub(super) fn bearer(headers: &HeaderMap) -> Result<&str, Error> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token)
        .ok_or(Error::Unauthenticated)
}

async fn lookup(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
    headers: HeaderMap,
) -> Result<Json<Household>, Error> {
    devices::lookup(&pool, &apple.accounts().client_id, bearer(&headers)?)
        .await
        .map(Json)
}

async fn read(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
    Path(membership): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Planner>, Error> {
    devices::planner(
        &pool,
        &apple.accounts().client_id,
        bearer(&headers)?,
        membership,
        None,
    )
    .await
    .map(Json)
}

async fn write(
    State(pool): State<PgPool>,
    Extension(apple): Extension<AppleSignIn>,
    Path(membership): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<Edit>, JsonRejection>,
) -> Result<Json<Planner>, Error> {
    devices::planner(
        &pool,
        &apple.accounts().client_id,
        bearer(&headers)?,
        membership,
        Some(body.map_err(json_error)?.0),
    )
    .await
    .map(Json)
}
