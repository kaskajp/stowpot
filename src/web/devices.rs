use super::{AppleSignIn, MAX_REQUEST_BYTES, json_error, no_store};
use crate::{
    error::Error,
    households::{Actor, Household, Role, devices},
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
        .nest(
            "/v1/device/household",
            super::households::membership_routes(),
        )
        .route("/v1/device/pairing", post(start))
        .route("/v1/device/adult-pairing", post(start_adult))
        .route("/v1/device/approval", post(preview))
        .route("/v1/device/claim", post(claim))
        .route("/v1/device/household", get(lookup))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .layer(middleware::from_fn(no_store))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(untagged)]
pub(super) enum Approval {
    Child {
        code: String,
        child_name: String,
        person_id: Option<Uuid>,
    },
    Adult {
        code: String,
        adult_name: String,
        person_id: Option<Uuid>,
    },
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
    let (code, name, role, person_id) = match input {
        Approval::Child {
            code,
            child_name,
            person_id,
        } => (code, child_name, Role::Child, person_id),
        Approval::Adult {
            code,
            adult_name,
            person_id,
        } => (code, adult_name, Role::Adult, person_id),
    };
    devices::approve(
        &pool,
        actor,
        membership,
        &apple.accounts().client_id,
        &code,
        devices::Assignment {
            name,
            role,
            person_id,
        },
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
        .map(|home| {
            Json(if headers.contains_key("homepoint-people") {
                home
            } else {
                home.legacy_roster()
            })
        })
}
