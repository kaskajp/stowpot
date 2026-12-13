use super::{Principal, json_error};
use crate::{
    error::Error,
    households::{self, Edit, Household, Invitation, Planner, Role},
};
use axum::{
    Extension, Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/v1/household", get(lookup).post(create))
        .route("/v1/household/join", post(join))
        .route("/v1/household/{membership}/invitations", post(invite))
        .route(
            "/v1/household/{membership}/pairings",
            post(super::devices::approve),
        )
        .route(
            "/v1/household/{membership}/invitations/{id}",
            delete(cancel),
        )
        .route("/v1/household/{membership}/members/{id}", delete(revoke))
        .route("/v1/household/{membership}/planner", get(read).put(write))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewHousehold {
    name: String,
    member_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Join {
    code: String,
    member_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invite {
    role: Role,
}

async fn lookup(
    State(pool): State<PgPool>,
    Extension(actor): Extension<Principal>,
) -> Result<Response, Error> {
    Ok(match households::lookup(&pool, actor).await? {
        Some(household) => Json(household).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

async fn create(
    State(pool): State<PgPool>,
    Extension(actor): Extension<Principal>,
    body: Result<Json<NewHousehold>, JsonRejection>,
) -> Result<(StatusCode, Json<Household>), Error> {
    let Json(input) = body.map_err(json_error)?;
    let result = households::create(&pool, actor, &input.name, &input.member_name).await?;
    Ok((StatusCode::CREATED, Json(result)))
}

async fn join(
    State(pool): State<PgPool>,
    Extension(actor): Extension<Principal>,
    body: Result<Json<Join>, JsonRejection>,
) -> Result<Json<Household>, Error> {
    let Json(input) = body.map_err(json_error)?;
    households::join(&pool, actor, &input.code, &input.member_name)
        .await
        .map(Json)
}

async fn invite(
    State(pool): State<PgPool>,
    Extension(actor): Extension<Principal>,
    Path(membership): Path<Uuid>,
    body: Result<Json<Invite>, JsonRejection>,
) -> Result<(StatusCode, Json<Invitation>), Error> {
    let Json(input) = body.map_err(json_error)?;
    let result = households::invite(&pool, actor, membership, input.role).await?;
    Ok((StatusCode::CREATED, Json(result)))
}

async fn cancel(
    State(pool): State<PgPool>,
    Extension(actor): Extension<Principal>,
    Path((membership, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, Error> {
    households::cancel(&pool, actor, membership, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn revoke(
    State(pool): State<PgPool>,
    Extension(actor): Extension<Principal>,
    Path((membership, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, Error> {
    households::revoke(&pool, actor, membership, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn read(
    State(pool): State<PgPool>,
    Extension(actor): Extension<Principal>,
    Path(membership): Path<Uuid>,
) -> Result<Json<Planner>, Error> {
    households::planner(&pool, actor, membership, None)
        .await
        .map(Json)
}

async fn write(
    State(pool): State<PgPool>,
    Extension(actor): Extension<Principal>,
    Path(membership): Path<Uuid>,
    body: Result<Json<Edit>, JsonRejection>,
) -> Result<Json<Planner>, Error> {
    let Json(edit) = body.map_err(json_error)?;
    households::planner(&pool, actor, membership, Some(edit))
        .await
        .map(Json)
}
