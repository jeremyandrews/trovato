//! MCP server implementation for Trovato CMS.
//!
//! Implements the [`rmcp::ServerHandler`] trait to expose Trovato content,
//! schema, and search capabilities via the Model Context Protocol.
//!
//! `tools/list` and `tools/call` (B419a) are projections of the kernel's one
//! tool registry (`trovato_kernel::tools`): this file no longer declares a
//! tool or a parameter type of its own. A tool this server did not know about
//! yesterday — one the kernel JSON API already serves at
//! `/api/v1/tools/{name}` — is available here as soon as it is registered,
//! with no code in this crate to change.

use std::sync::Arc;

use rmcp::ErrorData as McpError;
use rmcp::model::*;
use rmcp::{RoleServer, ServerHandler};

use trovato_kernel::state::AppState;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tools::{self, Channel, Effect, InvokeMode, InvokeOutcome, ToolDef, ToolError};

use crate::resources;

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
    /// User context with pre-loaded permissions: the principal every tool
    /// call runs as.
    ///
    /// Permissions are loaded once at session start and cached for the
    /// session lifetime. Revalidation checks token validity and user
    /// active status but does **not** refresh permissions — an admin
    /// must revoke the API token itself for immediate effect.
    user_ctx: Arc<UserContext>,
    /// When the session was last validated against the database.
    validated_at: Arc<std::sync::Mutex<std::time::Instant>>,
}

impl std::fmt::Debug for TrovatoMcpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrovatoMcpServer")
            .field("user_id", &self.user_ctx.id)
            .finish_non_exhaustive()
    }
}

impl TrovatoMcpServer {
    /// Create a new MCP server instance.
    ///
    /// `user_ctx` must be built from the same `user` via
    /// [`crate::auth::build_user_context`] so that the kernel's services have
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

    /// Every tool this server's user may call: its name and the kernel's own
    /// `input_schema` for it. `list_tools` builds [`Tool`] from these; the
    /// tool-parity tests (`tests/tools_parity_test.rs`) read this directly to
    /// compare against the kernel registry.
    pub async fn registered_tools(&self) -> Vec<(String, serde_json::Value)> {
        tools::registry()
            .visible_to(&self.user_ctx)
            .into_iter()
            .map(|def| (def.name().to_string(), def.input_schema().clone()))
            .collect()
    }

    /// Call one registered tool through [`tools::invoke`], exactly as
    /// `call_tool` does — the one path a real `tools/call` request and this
    /// server's own tests both run through.
    pub async fn call_registered_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        self.revalidate_session().await?;
        match tools::invoke(
            &self.state,
            &self.user_ctx,
            Channel::Mcp,
            name,
            arguments,
            InvokeMode::Normal,
        )
        .await
        {
            Ok(InvokeOutcome::Ok(output)) => Ok(output),
            Err(e) => Err(mcp_error_for(e)),
        }
    }
}

/// How this surface maps [`ToolError`] (design §2: every surface maps it
/// exactly once). The JSON API's own mapping is
/// `trovato_kernel::routes::tools_api::app_error_for`.
fn mcp_error_for(e: ToolError) -> McpError {
    match e {
        ToolError::NotFound => McpError::invalid_params("no such tool".to_string(), None),
        ToolError::InvalidInput { pointer, message } => {
            McpError::invalid_params(format!("invalid input at {pointer}: {message}"), None)
        }
        ToolError::Unauthenticated => {
            McpError::invalid_request("authentication required".to_string(), None)
        }
        ToolError::Forbidden { permission } => {
            McpError::invalid_request(format!("permission denied: {permission}"), None)
        }
        ToolError::OutOfScope => {
            McpError::invalid_request("out of scope for this credential".to_string(), None)
        }
        ToolError::Conflict => McpError::invalid_request("conflict".to_string(), None),
        ToolError::RateLimited => McpError::invalid_request("rate limited".to_string(), None),
        ToolError::ProposalRequired => McpError::invalid_request(
            "this write must be proposed, not run directly".to_string(),
            None,
        ),
        ToolError::Internal => McpError::internal_error("internal error".to_string(), None),
    }
}

/// The `ToolAnnotations` MCP clients use to decide whether a tool needs
/// confirmation before running: `readOnlyHint`, `destructiveHint`,
/// `idempotentHint` (design §6), straight from the tool's own declaration.
fn annotations_for(def: &ToolDef) -> ToolAnnotations {
    ToolAnnotations {
        title: Some(def.title().to_string()),
        read_only_hint: Some(matches!(def.effect(), Effect::Read)),
        destructive_hint: Some(matches!(def.effect(), Effect::Destructive)),
        idempotent_hint: Some(def.idempotent()),
        open_world_hint: None,
    }
}

/// A JSON Schema `Value` as the `Arc<JsonObject>` MCP's `Tool` publishes, or
/// an empty object in the unreachable case that a kernel-generated schema is
/// not itself a JSON object.
fn as_json_object(schema: &serde_json::Value) -> Arc<JsonObject> {
    match schema {
        serde_json::Value::Object(map) => Arc::new(map.clone()),
        _ => Arc::new(JsonObject::new()),
    }
}

/// One registered tool, as MCP's `tools/list` publishes it.
fn tool_for(def: &Arc<ToolDef>) -> Tool {
    Tool {
        name: def.name().into(),
        title: Some(def.title().to_string()),
        description: Some(def.description().into()),
        input_schema: as_json_object(def.input_schema()),
        output_schema: Some(as_json_object(def.output_schema())),
        annotations: Some(annotations_for(def)),
        icons: None,
        meta: None,
    }
}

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

    fn get_tool(&self, name: &str) -> Option<Tool> {
        tools::registry()
            .get(name)
            .filter(|def| self.user_ctx.can(def.permission()))
            .map(tool_for)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        self.revalidate_session().await?;
        let tools = tools::registry()
            .visible_to(&self.user_ctx)
            .into_iter()
            .map(tool_for)
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let arguments = request
            .arguments
            .map(serde_json::Value::Object)
            .unwrap_or_else(|| serde_json::json!({}));
        let output = self.call_registered_tool(&request.name, arguments).await?;
        let text = serde_json::to_string_pretty(&output).unwrap_or_else(|_| output.to_string());
        let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
        result.structured_content = Some(output);
        Ok(result.into())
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

    #[test]
    fn session_revalidation_interval_is_five_minutes() {
        assert_eq!(SESSION_REVALIDATION_SECS, 300);
    }
}
