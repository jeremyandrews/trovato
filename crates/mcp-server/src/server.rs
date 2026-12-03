//! MCP server implementation for Trovato CMS.
//!
//! Implements the [`rmcp::ServerHandler`] trait to expose Trovato content,
//! schema, and search capabilities via the Model Context Protocol.

use std::collections::HashMap;
use std::sync::Arc;

use rmcp::ErrorData as McpError;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::*;
use rmcp::{RoleServer, ServerHandler, tool, tool_handler, tool_router};
use serde::Deserialize;

use trovato_kernel::state::AppState;
use trovato_kernel::tap::UserContext;

use crate::resources;
use crate::tools;

// =============================================================================
// Parameter types (schemars derives JSON Schema for MCP tool descriptions)
// =============================================================================

/// Parameters for listing items.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListItemsParams {
    /// Filter by content type machine name (e.g. "article", "page").
    pub content_type: Option<String>,
    /// Filter by status: 1 = published, 0 = unpublished.
    pub status: Option<i16>,
    /// Filter by author user ID.
    pub author_id: Option<String>,
    /// Page number (1-indexed, default: 1).
    pub page: Option<u32>,
    /// Items per page (max 100, default: 20).
    pub per_page: Option<u32>,
    /// Alias of `per_page`.
    pub limit: Option<u32>,
    /// Items to skip; alias of `page`.
    pub offset: Option<u32>,
}

/// Parameters for getting a single item.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetItemParams {
    /// The UUID of the item to retrieve.
    pub id: String,
}

/// Parameters for creating a new item.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CreateItemParams {
    /// Content type machine name (e.g. "article").
    pub content_type: String,
    /// Item title.
    pub title: String,
    /// Status: 1 = published (default), 0 = unpublished.
    pub status: Option<i16>,
    /// Dynamic fields as a JSON object (content-type specific).
    pub fields: Option<serde_json::Value>,
}

/// Parameters for updating an existing item.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct UpdateItemParams {
    /// The UUID of the item to update.
    pub id: String,
    /// New title (optional).
    pub title: Option<String>,
    /// New status (optional): 1 = published, 0 = unpublished.
    pub status: Option<i16>,
    /// Updated dynamic fields as a JSON object (optional).
    pub fields: Option<serde_json::Value>,
    /// Revision log message describing the change (optional).
    pub log: Option<String>,
}

/// Parameters for deleting an item.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DeleteItemParams {
    /// The UUID of the item to delete.
    pub id: String,
}

/// Parameters for full-text search.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchParams {
    /// Search query string (max 1000 characters).
    #[schemars(length(max = 1000))]
    pub query: String,
    /// Page number (1-indexed, default: 1).
    pub page: Option<u32>,
    /// Results per page (default: 20, max: 100).
    pub per_page: Option<u32>,
    /// Alias of `per_page`.
    pub limit: Option<u32>,
    /// Results to skip; alias of `page`.
    pub offset: Option<u32>,
}

/// Parameters for listing tags in a category.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListTagsParams {
    /// Category machine name (e.g. "topics").
    pub category_id: String,
}

/// Parameters for executing a named Gather query.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RunGatherParams {
    /// Gather query machine name.
    pub query_id: String,
    /// Page number (1-indexed, default: 1).
    pub page: Option<u32>,
    /// Exposed filter values as key-value pairs (optional).
    pub filters: Option<HashMap<String, serde_json::Value>>,
}

/// Parameters for reviewing a stage.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ReviewStageParams {
    /// The stage, by machine name or UUID.
    pub stage: String,
    /// Conflicts to plan with Overwrite, as `type:id` (the review's
    /// `entity_key`). Every other conflict is skipped.
    pub overwrite: Option<Vec<String>>,
    /// Plan to publish nothing if there is any conflict.
    pub cancel_on_conflict: Option<bool>,
}

/// Parameters for publishing a stage as reviewed.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct PublishStageParams {
    /// The stage, by machine name or UUID.
    pub stage: String,
    /// The `fingerprint` of the review being published.
    pub fingerprint: String,
    /// The same `overwrite` list the review was asked with.
    pub overwrite: Option<Vec<String>>,
    /// The same `cancel_on_conflict` the review was asked with.
    pub cancel_on_conflict: Option<bool>,
}

/// Parameters for discarding one entry from a stage.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DiscardFromStageParams {
    /// The stage, by machine name or UUID.
    pub stage: String,
    /// The entry's key: `item:<id>`, `url_alias:<id or path>`,
    /// `menu_link:<id>` or `deletion:<type>:<id>`.
    pub entity: String,
}

// =============================================================================
// MCP Server
// =============================================================================

/// How often to re-validate the API token and user status (in seconds).
///
/// During a long-running STDIO session, the API token may be revoked or the
/// user account deactivated. This interval controls how often the server
/// re-checks against the database.
const SESSION_REVALIDATION_SECS: u64 = 300;

/// Trovato MCP server exposing CMS content and schema to AI tools.
#[derive(Clone)]
pub struct TrovatoMcpServer {
    /// Kernel application state (DB, services, etc.).
    state: AppState,
    /// Raw API token for periodic session revalidation.
    raw_token: Arc<String>,
    /// User context with pre-loaded permissions (for `ItemService` calls).
    ///
    /// Permissions are loaded once at session start and cached for the
    /// session lifetime. Revalidation checks token validity and user
    /// active status but does **not** refresh permissions — an admin
    /// must revoke the API token itself for immediate effect.
    user_ctx: Arc<UserContext>,
    /// When the session was last validated against the database.
    validated_at: Arc<std::sync::Mutex<std::time::Instant>>,
    /// Tool router generated by `#[tool_router]`.
    tool_router: ToolRouter<Self>,
}

impl std::fmt::Debug for TrovatoMcpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrovatoMcpServer")
            .field("user_id", &self.user_ctx.id)
            .finish_non_exhaustive()
    }
}

/// The input schema a tool publishes for its parameter type `T`, generated the
/// way the server has always published it.
///
/// rmcp 0.16 generated tool input schemas as JSON Schema 2020-12 with schemars'
/// `AddNullable` transform, so an `Option<T>` parameter is `"type": "T",
/// "nullable": true`, and it kept the parameter type's `title` and doc comment
/// at the schema root. rmcp 3 dropped the transform (an optional parameter
/// becomes `"type": ["T", "null"]`) and strips the root title and description.
/// Both describe the same accepted input, but clients see the schema itself,
/// so every parameterized tool passes this to `#[tool(input_schema = ...)]`
/// and the published schemas stay byte-for-byte what they were. Moving to
/// rmcp's own form is a separate, deliberate change to the tool contract.
fn published_input_schema<T: schemars::JsonSchema>() -> Arc<JsonObject> {
    let mut settings = schemars::generate::SchemaSettings::draft2020_12();
    settings.transforms = vec![Box::new(schemars::transform::AddNullable::default())];
    let schema = settings.into_generator().into_root_schema_for::<T>();
    match serde_json::to_value(schema) {
        Ok(serde_json::Value::Object(object)) => Arc::new(object),
        // A derived `JsonSchema` for a struct always serializes to an object;
        // anything else would be a schemars bug, and an empty schema is the
        // least surprising thing to publish if it ever happens.
        _ => Arc::new(JsonObject::new()),
    }
}

#[tool_router]
impl TrovatoMcpServer {
    /// Create a new MCP server instance.
    ///
    /// `user_ctx` must be built from the same `user` via
    /// [`crate::auth::build_user_context`] so that the `ItemService` has
    /// the correct permissions for tap-based access control.
    ///
    /// `raw_token` is stored for periodic session revalidation — the server
    /// re-checks that the token is still valid and the user is still active
    /// every `SESSION_REVALIDATION_SECS` seconds.
    pub fn new(state: AppState, raw_token: String, user_ctx: UserContext) -> Self {
        Self {
            state,
            raw_token: Arc::new(raw_token),
            user_ctx: Arc::new(user_ctx),
            validated_at: Arc::new(std::sync::Mutex::new(std::time::Instant::now())),
            tool_router: Self::tool_router(),
        }
    }

    /// Re-validate the API token and user status if the revalidation
    /// interval has elapsed.
    ///
    /// This catches token revocation and user deactivation during
    /// long-running STDIO sessions.
    async fn revalidate_session(&self) -> Result<(), McpError> {
        let needs_check = self.validated_at.lock().ok().is_none_or(|v| {
            v.elapsed() >= std::time::Duration::from_secs(SESSION_REVALIDATION_SECS)
        });

        if !needs_check {
            return Ok(());
        }

        // Re-validate token against DB (checks expiry, user active status)
        crate::auth::resolve_token(&self.state, &self.raw_token)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "session revalidation failed");
                McpError::invalid_request(
                    "session expired: token invalid or user inactive".to_string(),
                    None,
                )
            })?;

        if let Ok(mut validated) = self.validated_at.lock() {
            *validated = std::time::Instant::now();
        }

        Ok(())
    }

    // =========================================================================
    // Content tools (AC #3)
    // =========================================================================

    /// List content items with optional filtering by type, status, and author.
    /// Returns paginated results.
    #[tool(
        description = "List content items with optional filtering by content type, status, and author. Returns paginated results with item ID, title, type, status, and timestamps.",
        input_schema = published_input_schema::<ListItemsParams>(),
    )]
    async fn list_items(
        &self,
        Parameters(params): Parameters<ListItemsParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::items::list_items(&self.state, &self.user_ctx, params).await
    }

    /// Get a single content item by its UUID, including all fields.
    #[tool(
        description = "Get a single content item by its UUID. Returns the full item including title, type, status, author, timestamps, and all dynamic fields.",
        input_schema = published_input_schema::<GetItemParams>(),
    )]
    async fn get_item(
        &self,
        Parameters(params): Parameters<GetItemParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::items::get_item(&self.state, &self.user_ctx, params).await
    }

    /// Create a new content item.
    #[tool(
        description = "Create a new content item. Requires specifying the content type and title. Dynamic fields depend on the content type schema. Returns the created item.",
        input_schema = published_input_schema::<CreateItemParams>(),
    )]
    async fn create_item(
        &self,
        Parameters(params): Parameters<CreateItemParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::items::create_item(&self.state, &self.user_ctx, params).await
    }

    /// Update an existing content item by UUID.
    #[tool(
        description = "Update an existing content item by UUID. All fields are optional — only provided fields will be changed. Returns the updated item.",
        input_schema = published_input_schema::<UpdateItemParams>(),
    )]
    async fn update_item(
        &self,
        Parameters(params): Parameters<UpdateItemParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::items::update_item(&self.state, &self.user_ctx, params).await
    }

    /// Delete a content item by UUID.
    #[tool(
        description = "Delete a content item by UUID. This is permanent and cannot be undone. Returns success or error.",
        input_schema = published_input_schema::<DeleteItemParams>(),
    )]
    async fn delete_item(
        &self,
        Parameters(params): Parameters<DeleteItemParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::items::delete_item(&self.state, &self.user_ctx, params).await
    }

    /// Full-text search across all published content.
    #[tool(
        description = "Full-text search across all published content. Returns matching items with relevance scores and text snippets highlighting matches.",
        input_schema = published_input_schema::<SearchParams>(),
    )]
    async fn search(
        &self,
        Parameters(params): Parameters<SearchParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::search::search(&self.state, &self.user_ctx, params).await
    }

    // =========================================================================
    // Schema & category tools (AC #4)
    // =========================================================================

    /// List all content type definitions with their field schemas.
    #[tool(
        description = "List all content type definitions. Returns each type's machine name, label, description, and field definitions including field name, type, label, and whether it's required."
    )]
    async fn list_content_types(&self) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::content_types::list_content_types(&self.state, &self.user_ctx).await
    }

    /// List all categories.
    #[tool(
        description = "List all categories. Returns each category's machine name, label, description, and hierarchy type."
    )]
    async fn list_categories(&self) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::categories::list_categories(&self.state, &self.user_ctx).await
    }

    /// List tags in a specific category.
    #[tool(
        description = "List all tags within a specific category. Provide the category machine name. Returns tag ID, label, description, and weight.",
        input_schema = published_input_schema::<ListTagsParams>(),
    )]
    async fn list_tags(
        &self,
        Parameters(params): Parameters<ListTagsParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::categories::list_tags(&self.state, &self.user_ctx, params).await
    }

    /// Execute a named Gather query.
    #[tool(
        description = "Execute a named Gather query definition. Gather queries are pre-defined content queries with filters, sorts, and pagination. Returns the query results as JSON.",
        input_schema = published_input_schema::<RunGatherParams>(),
    )]
    async fn run_gather(
        &self,
        Parameters(params): Parameters<RunGatherParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::gather::run_gather(&self.state, &self.user_ctx, params).await
    }

    // =========================================================================
    // Stage tools (B429)
    // =========================================================================

    /// List the stages.
    #[tool(
        description = "List the content stages with their machine name, label, and whether each has changes to publish. Needs `use stages`."
    )]
    async fn list_stages(&self) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::stages::list_stages(&self.state, &self.user_ctx).await
    }

    /// Review what publishing a stage would change.
    #[tool(
        description = "Review what publishing a stage would change: new, changed and deleted items, aliases, menu links, deletions with what they remove from Live, each conflict with what Skip keeps and what Overwrite loses, what is held back, and the fingerprint publish_stage needs. Writes nothing. Needs `publish stages`.",
        input_schema = published_input_schema::<ReviewStageParams>(),
    )]
    async fn review_stage(
        &self,
        Parameters(params): Parameters<ReviewStageParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::stages::review_stage(&self.state, &self.user_ctx, params).await
    }

    /// Publish a stage exactly as reviewed.
    #[tool(
        description = "Publish a stage exactly as reviewed: give the review's fingerprint and the same overwrite list. Unnamed conflicts are skipped. If the stage or Live changed since the review, nothing is published and the error carries the fresh review. Needs `publish stages`.",
        input_schema = published_input_schema::<PublishStageParams>(),
    )]
    async fn publish_stage(
        &self,
        Parameters(params): Parameters<PublishStageParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::stages::publish_stage(&self.state, &self.user_ctx, params).await
    }

    /// Discard one entry from a stage.
    #[tool(
        description = "Remove one entry from a stage, never touching Live: a staged item (with the stage's aliases and menu links to it), alias, menu link, or deletion. Needs `publish stages`.",
        input_schema = published_input_schema::<DiscardFromStageParams>(),
    )]
    async fn discard_from_stage(
        &self,
        Parameters(params): Parameters<DiscardFromStageParams>,
    ) -> Result<CallToolResult, McpError> {
        self.revalidate_session().await?;
        tools::stages::discard_from_stage(&self.state, &self.user_ctx, params).await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for TrovatoMcpServer {
    fn get_info(&self) -> ServerConfig {
        // server_info defaults to Implementation::from_build_env()
        // which uses CARGO_CRATE_NAME ("trovato_mcp") and CARGO_PKG_VERSION
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_instructions(
            "Trovato CMS MCP server. Provides tools for content management \
             (CRUD, search, categories) and resources for schema introspection. \
             All operations respect the authenticated user's permissions.",
        )
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        resources::list_resources()
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        resources::list_resource_templates()
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        resources::read_resource(&self.state, &self.user_ctx, request)
            .await
            .map(Into::into)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    // =========================================================================
    // ListItemsParams deserialization
    // =========================================================================

    #[test]
    fn list_items_params_deserialize_full() {
        let json = serde_json::json!({
            "content_type": "article",
            "status": 1,
            "author_id": "550e8400-e29b-41d4-a716-446655440000",
            "page": 2,
            "per_page": 50,
        });
        let params: ListItemsParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.content_type.as_deref(), Some("article"));
        assert_eq!(params.status, Some(1));
        assert_eq!(
            params.author_id.as_deref(),
            Some("550e8400-e29b-41d4-a716-446655440000")
        );
        assert_eq!(params.page, Some(2));
        assert_eq!(params.per_page, Some(50));
    }

    #[test]
    fn list_items_params_deserialize_minimal() {
        let json = serde_json::json!({});
        let params: ListItemsParams = serde_json::from_value(json).expect("should deserialize");
        assert!(params.content_type.is_none());
        assert!(params.status.is_none());
        assert!(params.author_id.is_none());
        assert!(params.page.is_none());
        assert!(params.per_page.is_none());
    }

    // =========================================================================
    // GetItemParams deserialization
    // =========================================================================

    #[test]
    fn get_item_params_deserialize() {
        let json = serde_json::json!({"id": "550e8400-e29b-41d4-a716-446655440000"});
        let params: GetItemParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.id, "550e8400-e29b-41d4-a716-446655440000");
    }

    #[test]
    fn get_item_params_requires_id() {
        let json = serde_json::json!({});
        let result = serde_json::from_value::<GetItemParams>(json);
        assert!(result.is_err(), "should require 'id' parameter");
    }

    // =========================================================================
    // CreateItemParams deserialization
    // =========================================================================

    #[test]
    fn create_item_params_deserialize_full() {
        let json = serde_json::json!({
            "content_type": "article",
            "title": "New Article",
            "status": 1,
            "fields": {"body": {"value": "<p>Hello</p>"}},
        });
        let params: CreateItemParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.content_type, "article");
        assert_eq!(params.title, "New Article");
        assert_eq!(params.status, Some(1));
        assert!(params.fields.is_some());
    }

    #[test]
    fn create_item_params_requires_content_type_and_title() {
        let json = serde_json::json!({"title": "Test"});
        assert!(serde_json::from_value::<CreateItemParams>(json).is_err());

        let json = serde_json::json!({"content_type": "page"});
        assert!(serde_json::from_value::<CreateItemParams>(json).is_err());
    }

    #[test]
    fn create_item_params_minimal() {
        let json = serde_json::json!({
            "content_type": "page",
            "title": "Minimal",
        });
        let params: CreateItemParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.content_type, "page");
        assert_eq!(params.title, "Minimal");
        assert!(params.status.is_none());
        assert!(params.fields.is_none());
    }

    // =========================================================================
    // UpdateItemParams deserialization
    // =========================================================================

    #[test]
    fn update_item_params_deserialize_full() {
        let json = serde_json::json!({
            "id": "550e8400-e29b-41d4-a716-446655440000",
            "title": "Updated",
            "status": 0,
            "fields": {"body": {"value": "new body"}},
            "log": "Updated via test",
        });
        let params: UpdateItemParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.id, "550e8400-e29b-41d4-a716-446655440000");
        assert_eq!(params.title.as_deref(), Some("Updated"));
        assert_eq!(params.status, Some(0));
        assert!(params.fields.is_some());
        assert_eq!(params.log.as_deref(), Some("Updated via test"));
    }

    #[test]
    fn update_item_params_requires_id() {
        let json = serde_json::json!({"title": "Updated"});
        assert!(serde_json::from_value::<UpdateItemParams>(json).is_err());
    }

    #[test]
    fn update_item_params_minimal() {
        let json = serde_json::json!({"id": "550e8400-e29b-41d4-a716-446655440000"});
        let params: UpdateItemParams = serde_json::from_value(json).expect("should deserialize");
        assert!(params.title.is_none());
        assert!(params.status.is_none());
        assert!(params.fields.is_none());
        assert!(params.log.is_none());
    }

    // =========================================================================
    // DeleteItemParams deserialization
    // =========================================================================

    #[test]
    fn delete_item_params_deserialize() {
        let json = serde_json::json!({"id": "550e8400-e29b-41d4-a716-446655440000"});
        let params: DeleteItemParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.id, "550e8400-e29b-41d4-a716-446655440000");
    }

    #[test]
    fn delete_item_params_requires_id() {
        let json = serde_json::json!({});
        assert!(serde_json::from_value::<DeleteItemParams>(json).is_err());
    }

    // =========================================================================
    // SearchParams deserialization
    // =========================================================================

    #[test]
    fn search_params_deserialize_full() {
        let json = serde_json::json!({
            "query": "rust conference",
            "limit": 10,
            "offset": 20,
        });
        let params: SearchParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.query, "rust conference");
        assert_eq!(params.limit, Some(10));
        assert_eq!(params.offset, Some(20));
    }

    #[test]
    fn search_params_requires_query() {
        let json = serde_json::json!({"limit": 10});
        assert!(serde_json::from_value::<SearchParams>(json).is_err());
    }

    #[test]
    fn search_params_minimal() {
        let json = serde_json::json!({"query": "test"});
        let params: SearchParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.query, "test");
        assert!(params.limit.is_none());
        assert!(params.offset.is_none());
    }

    // =========================================================================
    // ListTagsParams deserialization
    // =========================================================================

    #[test]
    fn list_tags_params_deserialize() {
        let json = serde_json::json!({"category_id": "topics"});
        let params: ListTagsParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.category_id, "topics");
    }

    #[test]
    fn list_tags_params_requires_category_id() {
        let json = serde_json::json!({});
        assert!(serde_json::from_value::<ListTagsParams>(json).is_err());
    }

    // =========================================================================
    // RunGatherParams deserialization
    // =========================================================================

    #[test]
    fn run_gather_params_deserialize_full() {
        let json = serde_json::json!({
            "query_id": "conferences_list",
            "page": 3,
            "filters": {"topic": "rust", "year": 2025},
        });
        let params: RunGatherParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.query_id, "conferences_list");
        assert_eq!(params.page, Some(3));
        let filters = params.filters.expect("should have filters");
        assert_eq!(filters.len(), 2);
        assert_eq!(filters["topic"], serde_json::json!("rust"));
        assert_eq!(filters["year"], serde_json::json!(2025));
    }

    #[test]
    fn run_gather_params_requires_query_id() {
        let json = serde_json::json!({"page": 1});
        assert!(serde_json::from_value::<RunGatherParams>(json).is_err());
    }

    #[test]
    fn run_gather_params_minimal() {
        let json = serde_json::json!({"query_id": "my_query"});
        let params: RunGatherParams = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(params.query_id, "my_query");
        assert!(params.page.is_none());
        assert!(params.filters.is_none());
    }

    // =========================================================================
    // SESSION_REVALIDATION_SECS
    // =========================================================================

    #[test]
    fn session_revalidation_interval_is_five_minutes() {
        assert_eq!(SESSION_REVALIDATION_SECS, 300);
    }
}
