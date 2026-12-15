use super::{Principal, json_error};
use crate::{
    error::Error,
    households::calendars::{self, Link},
    households::notifications::{Change, Preferences, preferences},
    households::{self, Actor, Edit, Household, Invitation, Planner, PlannerEvents, Role},
};
use axum::{
    Extension, Json, Router,
    extract::{FromRequestParts, Path, State, rejection::JsonRejection},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

pub(super) fn routes() -> Router<PgPool> {
    Router::new()
        .route("/v1/household", get(lookup).post(create))
        .route("/v1/household/join", post(join))
        .nest("/v1/household", membership_routes())
}

pub(super) fn membership_routes() -> Router<PgPool> {
    Router::new()
        .route(
            "/{membership}/notifications",
            get(notifications).put(change_notification),
        )
        .route(
            "/{membership}/calendar-links",
            get(links)
                .post(issue)
                .layer(axum::middleware::from_fn(super::no_store)),
        )
        .route("/{membership}/calendar-links/{id}", delete(revoke_link))
        .merge(super::assistants::management())
        .route(
            "/{membership}/inventory",
            put(inventory)
                .layer(axum::extract::DefaultBodyLimit::max(12 * 1024 * 1024))
                .layer(axum::middleware::from_fn(super::no_store)),
        )
        .route(
            "/{membership}/files",
            put(files)
                .layer(axum::extract::DefaultBodyLimit::max(12 * 1024 * 1024))
                .layer(axum::middleware::from_fn(super::no_store)),
        )
        .route(
            "/{membership}/emergency",
            put(emergency).layer(axum::middleware::from_fn(super::no_store)),
        )
        .route(
            "/{membership}/cars",
            put(cars).layer(axum::middleware::from_fn(super::no_store)),
        )
        .route("/{membership}/name", put(rename))
        .route("/{membership}/planner", get(read).put(write))
        .route("/{membership}/planner/changes/{revision}", get(changes))
        .route("/{membership}/invitations", post(invite))
        .route("/{membership}/pairings", post(super::devices::approve))
        .route("/{membership}/invitations/{id}", delete(cancel))
        .route("/{membership}/members/{id}", delete(revoke))
        .route("/{membership}/members/{id}/person", post(link_person))
}

impl<S: Send + Sync> FromRequestParts<S> for Actor {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Error> {
        if let Some(principal) = parts.extensions.get::<Principal>() {
            return Ok(Self::Account(*principal));
        }
        let apple = parts
            .extensions
            .get::<super::AppleSignIn>()
            .ok_or(Error::Unauthenticated)?;
        Ok(Self::Device {
            client: apple.accounts().client_id.clone(),
            token: super::devices::bearer(&parts.headers)?.to_owned(),
        })
    }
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    expected_name: String,
    name: String,
}

async fn rename(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
    body: Result<Json<Rename>, JsonRejection>,
) -> Result<Json<Household>, Error> {
    let Json(input) = body.map_err(json_error)?;
    households::rename(&pool, actor, membership, &input.expected_name, &input.name)
        .await
        .map(Json)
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
    actor: Actor,
    Path(membership): Path<Uuid>,
    body: Result<Json<Invite>, JsonRejection>,
) -> Result<(StatusCode, Json<Invitation>), Error> {
    let Json(input) = body.map_err(json_error)?;
    let result = households::invite(&pool, actor, membership, input.role).await?;
    Ok((StatusCode::CREATED, Json(result)))
}

async fn cancel(
    State(pool): State<PgPool>,
    actor: Actor,
    Path((membership, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, Error> {
    households::cancel(&pool, actor, membership, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonLink {
    person_id: Uuid,
}

async fn link_person(
    State(pool): State<PgPool>,
    Extension(events): Extension<PlannerEvents>,
    actor: Actor,
    Path((membership, device)): Path<(Uuid, Uuid)>,
    body: Result<Json<PersonLink>, JsonRejection>,
) -> Result<StatusCode, Error> {
    let Json(input) = body.map_err(json_error)?;
    households::people::link(&pool, actor, membership, device, input.person_id, &events).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn revoke(
    State(pool): State<PgPool>,
    actor: Actor,
    Path((membership, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, Error> {
    households::revoke(&pool, actor, membership, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn calendar(
    State(pool): State<PgPool>,
    Path(file): Path<String>,
) -> Result<Response, Error> {
    let data = calendars::read(&pool, &file).await?;
    Ok((
        [
            ("content-type", "text/calendar; charset=utf-8"),
            ("content-disposition", "attachment; filename=Homepoint.ics"),
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "no-referrer"),
            ("x-robots-tag", "noindex, nofollow"),
        ],
        data,
    )
        .into_response())
}

async fn links(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
) -> Result<Json<Vec<Link>>, Error> {
    calendars::list(&pool, actor, membership).await.map(Json)
}

async fn issue(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
) -> Result<(StatusCode, Json<Link>), Error> {
    Ok((
        StatusCode::CREATED,
        Json(calendars::issue(&pool, actor, membership).await?),
    ))
}

async fn revoke_link(
    State(pool): State<PgPool>,
    actor: Actor,
    Path((membership, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, Error> {
    calendars::revoke(&pool, actor, membership, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn read(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
) -> Result<Json<Planner>, Error> {
    households::planner(&pool, actor, membership, None)
        .await
        .map(Json)
}

async fn write(
    State(pool): State<PgPool>,
    Extension(events): Extension<PlannerEvents>,
    actor: Actor,
    Path(membership): Path<Uuid>,
    body: Result<Json<Edit>, JsonRejection>,
) -> Result<Json<Planner>, Error> {
    let Json(edit) = body.map_err(json_error)?;
    households::planner(&pool, actor, membership, Some((edit, &events)))
        .await
        .map(Json)
}

async fn changes(
    State(pool): State<PgPool>,
    Extension(events): Extension<PlannerEvents>,
    actor: Actor,
    Path((membership, revision)): Path<(Uuid, i64)>,
) -> Result<Response, Error> {
    Ok(
        match events.wait(&pool, actor, membership, revision).await? {
            Some(revision) => Json(serde_json::json!({"revision":revision})).into_response(),
            None => StatusCode::NO_CONTENT.into_response(),
        },
    )
}

async fn notifications(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
) -> Result<Json<Preferences>, Error> {
    preferences(&pool, actor, membership, None).await.map(Json)
}

async fn change_notification(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
    body: Result<Json<Change>, JsonRejection>,
) -> Result<Json<Preferences>, Error> {
    let Json(change) = body.map_err(json_error)?;
    preferences(&pool, actor, membership, Some(change))
        .await
        .map(Json)
}

async fn emergency(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
    body: Result<Json<crate::households::emergency::Command>, JsonRejection>,
) -> Result<Json<serde_json::Value>, Error> {
    households::emergency::execute(&pool, actor, membership, body.map_err(json_error)?.0)
        .await
        .map(Json)
}

async fn cars(
    State(pool): State<PgPool>,
    Extension(events): Extension<PlannerEvents>,
    actor: Actor,
    Path(membership): Path<Uuid>,
    body: Result<Json<crate::households::cars::Command>, JsonRejection>,
) -> Result<Json<serde_json::Value>, Error> {
    households::cars::execute(
        &pool,
        actor,
        membership,
        body.map_err(json_error)?.0,
        &events,
    )
    .await
    .map(Json)
}

async fn inventory(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
    body: Result<Json<households::inventory::Command>, JsonRejection>,
) -> Result<Json<serde_json::Value>, Error> {
    households::inventory::execute(&pool, actor, membership, body.map_err(json_error)?.0)
        .await
        .map(Json)
}

async fn files(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
    body: Result<Json<households::files::Command>, JsonRejection>,
) -> Result<Json<serde_json::Value>, Error> {
    households::files::execute(&pool, actor, membership, body.map_err(json_error)?.0)
        .await
        .map(Json)
}
