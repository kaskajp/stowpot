use crate::{
    assets::{self, Asset, AssetInput},
    content_types::{self, ContentType, TypeInput, TypeSummary},
    credentials::Principal,
    error::Error,
    ids::{AssetId, ContentTypeId, ItemId},
    items,
    pagination::{Page, PageQuery},
    storage::{Locations, Storage},
};
use axum::http::request::Parts;
use rmcp::{
    ServerHandler,
    handler::server::{
        router::tool::ToolRouter,
        wrapper::{Json, Parameters},
    },
    model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig},
    service::{RequestContext, RoleServer},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use sqlx::PgPool;

#[derive(Clone)]
pub(crate) struct CmsTools {
    pool: PgPool,
    storage: Storage,
    tool_router: ToolRouter<Self>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AssetUploadInput {
    item_id: ItemId,
    file: AssetInput,
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AssetInputId {
    id: AssetId,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListAssetsInput {
    item_id: ItemId,
    cursor: Option<AssetId>,
    limit: Option<u16>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CaptureInput {
    item: items::ItemInput,
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetItemInput {
    id: ItemId,
    revision: Option<i32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetTypeInput {
    id: ContentTypeId,
    version: Option<i32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReviseTypeInput {
    id: ContentTypeId,
    expected_version: i32,
    schema: TypeInput,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReviseInput {
    id: ItemId,
    expected_revision: i32,
    item: items::ItemInput,
}

#[tool_router]
impl CmsTools {
    pub(crate) fn new(pool: PgPool, storage: Storage) -> Self {
        Self {
            pool,
            storage,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "List configured storage names for asset uploads.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_storage_locations(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Locations>, CallToolResult> {
        principal(&context).map_err(tool_error)?;
        Ok(Json(self.storage.list()))
    }

    #[tool(
        description = "Begin a file upload for an item. Send file bytes through PATCH /v1/assets/{id} using Upload-Offset.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn create_asset_upload(
        &self,
        Parameters(input): Parameters<AssetUploadInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Asset>, CallToolResult> {
        let result = assets::create(
            &self.pool,
            &self.storage,
            principal(&context).map_err(tool_error)?,
            input.item_id,
            input.file,
            input.idempotency_key.as_deref(),
        )
        .await
        .map_err(tool_error)?;
        Ok(Json(result.into_asset()))
    }

    #[tool(
        description = "Read asset metadata and its current upload offset or quarantine status.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_asset(
        &self,
        Parameters(input): Parameters<AssetInputId>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Asset>, CallToolResult> {
        assets::get(
            &self.pool,
            principal(&context).map_err(tool_error)?,
            input.id,
        )
        .await
        .map(Json)
        .map_err(tool_error)
    }

    #[tool(
        description = "List the assets associated with an item.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_item_assets(
        &self,
        Parameters(input): Parameters<ListAssetsInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Page<Asset, AssetId>>, CallToolResult> {
        let page = PageQuery {
            cursor: input.cursor,
            limit: input.limit,
        };
        assets::list(
            &self.pool,
            principal(&context).map_err(tool_error)?,
            input.item_id,
            page,
        )
        .await
        .map(Json)
        .map_err(tool_error)
    }

    #[tool(
        description = "Capture a Markdown note, untyped JSON, or a JSON item pinned to a content type and schema version.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn capture_item(
        &self,
        Parameters(input): Parameters<CaptureInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<items::Item>, CallToolResult> {
        let principal = principal(&context).map_err(tool_error)?;
        let outcome = items::create(
            &self.pool,
            principal,
            input.item,
            input.idempotency_key.as_deref(),
        )
        .await
        .map_err(tool_error)?;
        Ok(Json(outcome.into_item()))
    }

    #[tool(
        description = "Fetch an item by ID, optionally reading a specific revision.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_item(
        &self,
        Parameters(input): Parameters<GetItemInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<items::Item>, CallToolResult> {
        items::get(
            &self.pool,
            principal(&context).map_err(tool_error)?,
            input.id,
            input.revision,
        )
        .await
        .map(Json)
        .map_err(tool_error)
    }

    #[tool(
        description = "List shared item summaries, optionally filtering by content type or searching titles, tags, and content.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_items(
        &self,
        Parameters(input): Parameters<items::ListInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<items::ItemPage>, CallToolResult> {
        items::list(&self.pool, principal(&context).map_err(tool_error)?, input)
            .await
            .map(Json)
            .map_err(tool_error)
    }

    #[tool(
        description = "Write a new item revision or apply a content type. Use the current revision from get_item. Omit content_type to preserve the type or set it to null to clear it.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn revise_item(
        &self,
        Parameters(input): Parameters<ReviseInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<items::Item>, CallToolResult> {
        items::revise(
            &self.pool,
            principal(&context).map_err(tool_error)?,
            input.id,
            input.expected_revision,
            input.item,
        )
        .await
        .map(Json)
        .map_err(tool_error)
    }

    #[tool(
        description = "Define a content type and its first field schema. Requires content type management permission.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn create_content_type(
        &self,
        Parameters(input): Parameters<TypeInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ContentType>, CallToolResult> {
        content_types::create(&self.pool, principal(&context).map_err(tool_error)?, input)
            .await
            .map(Json)
            .map_err(tool_error)
    }

    #[tool(
        description = "Fetch a content type's current schema or a specific schema version.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_content_type(
        &self,
        Parameters(input): Parameters<GetTypeInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ContentType>, CallToolResult> {
        content_types::get(
            &self.pool,
            principal(&context).map_err(tool_error)?,
            input.id,
            input.version,
        )
        .await
        .map(Json)
        .map_err(tool_error)
    }

    #[tool(
        description = "List the shared CMS content types.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_content_types(
        &self,
        Parameters(input): Parameters<PageQuery<ContentTypeId>>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Page<TypeSummary, ContentTypeId>>, CallToolResult> {
        content_types::list(&self.pool, principal(&context).map_err(tool_error)?, input)
            .await
            .map(Json)
            .map_err(tool_error)
    }

    #[tool(
        description = "Create a new schema version without changing existing items. Requires content type management permission.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn revise_content_type(
        &self,
        Parameters(input): Parameters<ReviseTypeInput>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ContentType>, CallToolResult> {
        content_types::revise(
            &self.pool,
            principal(&context).map_err(tool_error)?,
            input.id,
            input.expected_version,
            input.schema,
        )
        .await
        .map(Json)
        .map_err(tool_error)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for CmsTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("stowpot", env!("CARGO_PKG_VERSION")))
    }
}

fn principal(context: &RequestContext<RoleServer>) -> Result<Principal, Error> {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<Principal>())
        .copied()
        .ok_or(Error::Unauthenticated)
}

fn tool_error(error: Error) -> CallToolResult {
    error.report();
    CallToolResult::structured_error(error.public_body())
}
