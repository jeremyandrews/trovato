//! MCP server implementation for Trovato CMS.
//!
//! Implements the [`rmcp::ServerHandler`] trait. The tools are not declared
//! here: `tools/list` projects the kernel's tool registry for the
//! authenticated user, and `tools/call` goes through the kernel's invoker
//! ([`trovato_kernel::tools::invoke`]), which validates the input, checks the
//! permission, runs the tool and writes the audit row. The resources stay.

use std::sync::Arc;

use rmcp::ErrorData as McpError;
use rmcp::model::*;
use rmcp::{RoleServer, ServerHandler};

use trovato_kernel::state::AppState;
use trovato_kernel::tools::{Channel, Effect, Invoked, Mode, Principal, ToolError};

use crate::resources;

/// Trovato MCP server exposing CMS content and schema to AI tools.
#[derive(Clone)]
pub struct TrovatoMcpServer {
    /// Kernel application state (DB, services, etc.).
    state: AppState,
    /// The raw API token. Nothing about it is remembered: every call resolves
    /// it again (revoked, expired, owner blocked) and the invoker loads the
    /// token's grant and the user's roles again, so a change takes effect on
    /// the next call.
    raw_token: Arc<String>,
}

impl std::fmt::Debug for TrovatoMcpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrovatoMcpServer").finish_non_exhaustive()
    }
}

/// The MCP error for a tool error: each [`ToolError`] mapped once.
///
/// `Internal` carries nothing; the detail is in the log.
pub fn to_mcp_error(error: &ToolError) -> McpError {
    match error {
        ToolError::NotFound { message } => McpError::invalid_params(message.clone(), None),
        ToolError::InvalidInput { pointer, message } => McpError::invalid_params(
            format!("invalid input at {pointer:?} ({pointer}): {message}"),
            None,
        ),
        ToolError::Unauthenticated => McpError::invalid_request("authentication required", None),
        ToolError::Forbidden { permission } => {
            McpError::invalid_request(format!("permission denied: {permission}"), None)
        }
        ToolError::OutOfScope => {
            McpError::invalid_request("outside the credential's scope".to_string(), None)
        }
        ToolError::Conflict { message, detail } => {
            McpError::invalid_request(message.clone(), detail.clone())
        }
        ToolError::RateLimited { retry_after_secs } => McpError::invalid_request(
            format!("rate limit exceeded: retry after {retry_after_secs} seconds"),
            None,
        ),
        ToolError::ProposalRequired => {
            McpError::invalid_request("a person must apply this change".to_string(), None)
        }
        ToolError::Internal => McpError::internal_error("internal error".to_string(), None),
    }
}

impl TrovatoMcpServer {
    /// Create a new MCP server instance acting through the API token `raw_token`.
    pub fn new(state: AppState, raw_token: String) -> Self {
        Self {
            state,
            raw_token: Arc::new(raw_token),
        }
    }

    /// Who is calling, resolved from the database now: a token that was revoked,
    /// has expired or whose owner is blocked is refused.
    async fn principal(&self) -> Result<Principal, McpError> {
        self.state
            .ai_providers()
            .ai_allowed(trovato_kernel::services::ai_switch::AiFeature::ExternalAgents)
            .await
            .map_err(|e| McpError::invalid_request(e.to_string(), None))?;
        let holder = crate::auth::resolve_holder(&self.state, &self.raw_token)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "MCP token resolution failed");
                McpError::invalid_request(
                    "session expired: token invalid or user inactive".to_string(),
                    None,
                )
            })?;
        Ok(Principal::api_token(holder.user.id, holder.token_id))
    }

    /// `tools/list`: the registry's tools this user may call, as MCP tools,
    /// with `annotations` and `outputSchema`. The same list, with the same
    /// schemas, `GET /api/v1/tools` serves.
    ///
    /// # Errors
    ///
    /// A revoked token or a user who is gone.
    pub async fn list_tool_models(&self) -> Result<Vec<Tool>, McpError> {
        let principal = self.principal().await?;
        let descriptors = trovato_kernel::tools::catalog(&self.state, &principal)
            .await
            .map_err(|e| to_mcp_error(&e))?;
        Ok(descriptors
            .into_iter()
            .map(|d| {
                let input = object_of(d.input_schema);
                // A write on MCP stores a new proposal on every call, so only a
                // read keeps the tool's own idempotence.
                let annotations = ToolAnnotations::new()
                    .read_only(d.effect == Effect::Read)
                    .destructive(d.effect == Effect::Destructive)
                    .idempotent(d.effect == Effect::Read && d.idempotent);
                // Every write on MCP becomes a proposal, so what a write tool
                // returns here is the receipt, never the tool's own output.
                let output = if d.effect == Effect::Read {
                    d.output_schema
                } else {
                    trovato_kernel::tools::proposals::receipt_schema()
                };
                Tool::new(d.name, d.description, input)
                    .with_title(d.title)
                    .with_raw_output_schema(Arc::new(object_of(output)))
                    .with_annotations(annotations)
            })
            .collect())
    }

    /// `resources/list`: static metadata, but a revoked or expired token is
    /// refused here as it is everywhere else.
    ///
    /// # Errors
    ///
    /// A revoked or expired token, or a user who is gone.
    pub async fn list_resource_models(&self) -> Result<ListResourcesResult, McpError> {
        self.principal().await?;
        resources::list_resources()
    }

    /// `resources/templates/list`, refused to a dead token as
    /// [`list_resource_models`](Self::list_resource_models) is.
    ///
    /// # Errors
    ///
    /// A revoked or expired token, or a user who is gone.
    pub async fn list_resource_template_models(
        &self,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        self.principal().await?;
        resources::list_resource_templates()
    }

    /// `tools/call`: run tool `name` through the kernel's invoker.
    ///
    /// # Errors
    ///
    /// The [`ToolError`] the invoker answered with, mapped by
    /// [`to_mcp_error`].
    pub async fn call_named(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal().await?;
        let invoked = trovato_kernel::tools::invoke(
            &self.state,
            &principal,
            Channel::Mcp,
            name,
            arguments,
            Mode::Execute,
        )
        .await
        .map_err(|e| to_mcp_error(&e))?;
        match invoked {
            Invoked::Output(value) => Ok(CallToolResult::structured(value)),
            // A proposal, not the tool's output: a person applies it at the
            // receipt's `review_url`, and `proposal_get` tells how it ended.
            Invoked::Proposal(receipt) => Ok(CallToolResult::structured(
                serde_json::to_value(receipt)
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?,
            )),
            Invoked::Description(_) => {
                Err(McpError::internal_error("internal error".to_string(), None))
            }
        }
    }
}

/// A JSON Schema value as the object MCP carries.
fn object_of(schema: serde_json::Value) -> rmcp::model::JsonObject {
    match schema {
        serde_json::Value::Object(object) => object,
        _ => rmcp::model::JsonObject::new(),
    }
}

impl ServerHandler for TrovatoMcpServer {
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        self.revalidate_session().await?;
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }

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
             All operations respect the authenticated user's permissions, and \
             every call is recorded.",
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(
            self.list_tool_models().await?,
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let arguments = serde_json::Value::Object(request.arguments.unwrap_or_default());
        self.call_named(&request.name, arguments)
            .await
            .map(Into::into)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        self.list_resource_models().await
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        self.list_resource_template_models().await
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let principal = self.principal().await?;
        let user_ctx = trovato_kernel::tools::user_context(&self.state, &principal)
            .await
            .map_err(|e| to_mcp_error(&e))?;
        resources::read_resource(&self.state, &user_ctx, request)
            .await
            .map(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::ErrorCode;

    #[test]
    fn internal_errors_carry_no_detail() {
        let err = to_mcp_error(&ToolError::Internal);
        assert_eq!(err.code, ErrorCode::INTERNAL_ERROR);
        assert_eq!(err.message.as_ref(), "internal error");
    }

    #[test]
    fn a_denial_names_the_permission() {
        let err = to_mcp_error(&ToolError::forbidden("create content"));
        assert_eq!(err.code, ErrorCode::INVALID_REQUEST);
        assert!(err.message.contains("permission denied"));
        assert!(err.message.contains("create content"));
    }

    #[test]
    fn invalid_input_names_the_pointer() {
        let err = to_mcp_error(&ToolError::invalid("/id", "5 is not a string"));
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
        assert!(err.message.contains("/id"));
    }
}
