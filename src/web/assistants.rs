use super::{MAX_REQUEST_BYTES, devices::bearer, json_error, no_store};
use crate::{
    error::Error,
    households::{
        Actor, Edit, PlannerEvents,
        assistants::{self, Connection, Context, Redemption, Request},
    },
    personal::digest,
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    middleware,
    routing::{delete, get, post},
};
use sqlx::PgPool;
use uuid::Uuid;

fn gateway_key() -> Option<Vec<u8>> {
    std::env::var("STOWPOT_HOMEPOINT_GATEWAY_KEY")
        .ok()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|s| digest(&s))
}

pub(super) fn management() -> Router<PgPool> {
    if gateway_key().is_none() {
        return Router::new();
    }
    Router::new()
        .route("/{membership}/assistants", get(list).post(issue))
        .route("/{membership}/assistants/{id}", delete(revoke))
        .layer(middleware::from_fn(no_store))
}

pub(super) fn gateway() -> Router<PgPool> {
    let Some(key) = gateway_key() else {
        return Router::new();
    };
    Router::new()
        .route("/v1/homepoint/redeem", post(redeem))
        .route(
            "/v1/homepoint/connections/{grant}/inventory",
            axum::routing::put(inventory).layer(DefaultBodyLimit::max(12 * 1024 * 1024)),
        )
        .route(
            "/v1/homepoint/connections/{grant}/files",
            axum::routing::put(files).layer(DefaultBodyLimit::max(12 * 1024 * 1024)),
        )
        .route(
            "/v1/homepoint/connections/{grant}/emergency",
            axum::routing::put(emergency),
        )
        .route(
            "/v1/homepoint/connections/{grant}/cars",
            axum::routing::put(cars),
        )
        .route("/v1/homepoint/connections/{grant}", get(read).put(write))
        .route_layer(middleware::from_fn(
            move |headers: HeaderMap, request: axum::extract::Request, next: middleware::Next| {
                let key = key.clone();
                async move {
                    let host = headers.get("host").and_then(|value| value.to_str().ok());
                    if !host.is_some_and(|h| {
                        h == "stowpot:8080"
                            || h.strip_prefix("127.0.0.1:")
                                .is_some_and(|port| port.parse::<u16>().is_ok())
                    }) || headers.contains_key("forwarded")
                        || headers.contains_key("x-forwarded-for")
                    {
                        return Err(Error::NotFound);
                    }
                    if headers.get_all("authorization").iter().count() != 1
                        || digest(bearer(&headers)?) != key
                    {
                        return Err(Error::Unauthenticated);
                    }
                    Ok(next.run(request).await)
                }
            },
        ))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .layer(middleware::from_fn(no_store))
}

async fn list(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
) -> Result<Json<Vec<Connection>>, Error> {
    assistants::list(&pool, actor, membership).await.map(Json)
}

async fn issue(
    State(pool): State<PgPool>,
    actor: Actor,
    Path(membership): Path<Uuid>,
    body: Result<Json<Request>, JsonRejection>,
) -> Result<Json<Connection>, Error> {
    assistants::issue(&pool, actor, membership, body.map_err(json_error)?.0)
        .await
        .map(Json)
}

async fn revoke(
    State(pool): State<PgPool>,
    actor: Actor,
    Path((membership, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, Error> {
    assistants::revoke(&pool, actor, membership, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn redeem(
    State(pool): State<PgPool>,
    body: Result<Json<Redemption>, JsonRejection>,
) -> Result<Json<Uuid>, Error> {
    assistants::redeem(&pool, body.map_err(json_error)?.0)
        .await
        .map(Json)
}

async fn read(State(pool): State<PgPool>, Path(grant): Path<Uuid>) -> Result<Json<Context>, Error> {
    assistants::planner(&pool, grant, None).await.map(Json)
}

async fn write(
    State(pool): State<PgPool>,
    Extension(events): Extension<PlannerEvents>,
    Path(grant): Path<Uuid>,
    body: Result<Json<Edit>, JsonRejection>,
) -> Result<Json<Context>, Error> {
    assistants::planner(&pool, grant, Some((body.map_err(json_error)?.0, &events)))
        .await
        .map(Json)
}

async fn emergency(
    State(pool): State<PgPool>,
    Path(grant): Path<Uuid>,
    body: Result<Json<crate::households::emergency::Command>, JsonRejection>,
) -> Result<Json<serde_json::Value>, Error> {
    assistants::emergency(&pool, grant, body.map_err(json_error)?.0)
        .await
        .map(Json)
}

async fn cars(
    State(pool): State<PgPool>,
    Extension(events): Extension<PlannerEvents>,
    Path(grant): Path<Uuid>,
    body: Result<Json<crate::households::cars::Command>, JsonRejection>,
) -> Result<Json<serde_json::Value>, Error> {
    assistants::cars(&pool, grant, body.map_err(json_error)?.0, &events)
        .await
        .map(Json)
}

async fn inventory(
    State(pool): State<PgPool>,
    Path(grant): Path<Uuid>,
    body: Result<Json<crate::households::inventory::Command>, JsonRejection>,
) -> Result<Json<serde_json::Value>, Error> {
    assistants::inventory(&pool, grant, body.map_err(json_error)?.0)
        .await
        .map(Json)
}

async fn files(
    State(pool): State<PgPool>,
    Path(grant): Path<Uuid>,
    body: Result<Json<crate::households::files::Command>, JsonRejection>,
) -> Result<Json<serde_json::Value>, Error> {
    assistants::files(&pool, grant, body.map_err(json_error)?.0)
        .await
        .map(Json)
}
