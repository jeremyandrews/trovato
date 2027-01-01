//! The MCP server handler: the kernel's tool registry and a few resources,
//! served to one authenticated caller per request.
//!
//! Implements [`rmcp::ServerHandler`]. The tools are not declared here:
//! `tools/list` projects the kernel's tool registry for the authenticated
//! user, and `tools/call` goes through the kernel's invoker
//! ([`crate::tools::invoke`]), which validates the input, checks the
//! permission, runs the tool and writes the audit row.
//!
//! # Who is calling
//!
//! The handler holds no credential. The `/mcp` route authenticates every HTTP
//! request ([`crate::routes::mcp`]) and leaves the resolved [`TokenHolder`] in
//! the request's extensions, which rmcp hands the handler as
//! [`axum::http::request::Parts`]. A session therefore remembers nothing about who
//! opened it: each call acts as whoever the token on *that* request resolves
//! to, with the grant and roles the database holds now, so a revoked token or a
//! changed role takes effect on the next call, and a session restored on
//! another instance needs nothing from this one.

use std::sync::Arc;
use std::time::Duration;

use rmcp::ErrorData as McpError;
use rmcp::model::*;
use rmcp::service::NotificationContext;
use rmcp::{RoleServer, ServerHandler};

use crate::services::api_token::TokenHolder;
use crate::state::AppState;
use crate::tools::{Channel, Effect, Invoked, Mode, Principal, ToolError};

use super::resources;

/// How often a session checks whether the plugin set changed.
const REGISTRY_POLL: Duration = Duration::from_millis(500);
/// How many polls pass between looks at what the user may call (a role change
/// is not announced by the registry's counter, so it is compared by content).
const RIGHTS_EVERY: u32 = 4;

/// Trovato MCP server exposing CMS content and schema to AI tools.
#[derive(Clone)]
pub struct TrovatoMcpServer {
    /// Kernel application state (DB, services, etc.).
    state: AppState,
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
        ToolError::Unavailable { message } => McpError::internal_error(message.clone(), None),
        ToolError::Internal => McpError::internal_error("internal error".to_string(), None),
    }
}

/// Run `future` in the tenant scope of the HTTP request the handler serves.
pub async fn scoped<F: std::future::Future>(extensions: &Extensions, future: F) -> F::Output {
    let scope = extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<super::RequestScope>())
        .and_then(|s| s.0);
    match scope {
        Some(scope) => crate::tenant_scope::scope(scope, future).await,
        None => future.await,
    }
}

/// The token holder the `/mcp` route authenticated for this request.
fn holder_of(extensions: &Extensions) -> Option<TokenHolder> {
    extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<TokenHolder>())
        .cloned()
}

impl TrovatoMcpServer {
    /// Create a new MCP server instance.
    pub fn new(state: AppState) -> Self {
        Self { state }
    }

    /// Who is calling, from the request's authenticated token, once the site's
    /// switch for external agents has been checked.
    async fn principal(&self, extensions: &Extensions) -> Result<Principal, McpError> {
        self.state
            .ai_providers()
            .ai_allowed(crate::services::ai_switch::AiFeature::ExternalAgents)
            .await
            .map_err(|e| McpError::invalid_request(e.to_string(), None))?;
        let holder = holder_of(extensions)
            .ok_or_else(|| McpError::invalid_request("authentication required", None))?;
        Ok(holder.principal())
    }

    /// The tools `principal` may call, as MCP tools with `annotations` and
    /// `outputSchema`. The same list, with the same schemas, `GET
    /// /api/v1/tools` serves.
    async fn tool_models(&self, principal: &Principal) -> Result<Vec<Tool>, McpError> {
        let descriptors = crate::tools::catalog(&self.state, principal)
            .await
            .map_err(|e| to_mcp_error(&e))?;
        Ok(descriptors
            .into_iter()
            .map(|d| {
                let input = object_of(d.input_schema);
                // A write on MCP stores a new proposal on every call, so only a
                // read keeps the tool's own idempotence. Nothing here reaches
                // outside the site, so `openWorldHint` is false.
                let annotations = ToolAnnotations::new()
                    .read_only(d.effect == Effect::Read)
                    .destructive(d.effect == Effect::Destructive)
                    .idempotent(d.effect == Effect::Read && d.idempotent)
                    .open_world(false);
                // Every write on MCP becomes a proposal, so what a write tool
                // returns here is the receipt, never the tool's own output.
                let output = if d.effect == Effect::Read {
                    d.output_schema
                } else {
                    crate::tools::proposals::receipt_schema()
                };
                Tool::new(d.name, d.description, input)
                    .with_title(d.title)
                    .with_raw_output_schema(Arc::new(object_of(output)))
                    .with_annotations(annotations)
            })
            .collect())
    }

    /// `tools/call`: run tool `name` through the kernel's invoker.
    async fn call_named(
        &self,
        principal: &Principal,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<CallToolResult, McpError> {
        let invoked = crate::tools::invoke(
            &self.state,
            principal,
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

    /// What the caller may see of the site: resources need `access content`,
    /// held through the token's grant.
    async fn may_read_resources(&self, principal: &Principal) -> Result<bool, McpError> {
        let user_ctx = crate::tools::user_context(&self.state, principal)
            .await
            .map_err(|e| to_mcp_error(&e))?;
        Ok(user_ctx.can("access content"))
    }
}

/// A JSON Schema value as the object MCP carries.
fn object_of(schema: serde_json::Value) -> rmcp::model::JsonObject {
    match schema {
        serde_json::Value::Object(object) => object,
        _ => rmcp::model::JsonObject::new(),
    }
}

/// What a caller may call, as a comparable value: the tool names the catalog
/// lists for them now. A role change shows up here and nowhere in the registry.
///
/// `Err(true)` means the credential no longer stands (the watcher ends),
/// `Err(false)` a failure that says nothing about what the caller may call.
async fn visible_tools(state: &AppState, principal: &Principal) -> Result<Vec<String>, bool> {
    crate::tools::catalog(state, principal)
        .await
        .map(|tools| tools.into_iter().map(|t| t.name).collect())
        .map_err(|e| matches!(e, ToolError::Unauthenticated))
}

/// Tell the client when the tools it may call change.
///
/// Runs for the life of the session. It ends when the transport closes, when
/// the token stops resolving (the next request would be refused anyway), or
/// when a notification cannot be sent.
async fn watch_tool_list(state: AppState, holder: TokenHolder, peer: rmcp::Peer<RoleServer>) {
    let principal = holder.principal();
    let mut registry = state.plugin_tools().change_count();
    let mut visible = visible_tools(&state, &principal).await.ok();
    let mut tick = 0u32;
    loop {
        tokio::time::sleep(REGISTRY_POLL).await;
        if peer.is_transport_closed() {
            return;
        }
        // Once the site turns `/mcp` or external agents off, nothing more is
        // announced.
        if !super::enabled(&state).await {
            return;
        }
        tick = tick.wrapping_add(1);
        let counter = state.plugin_tools().change_count();
        let mut changed = counter != registry;
        registry = counter;
        if changed || tick.is_multiple_of(RIGHTS_EVERY) {
            match visible_tools(&state, &principal).await {
                Ok(now) => {
                    changed |= visible.as_ref() != Some(&now);
                    visible = Some(now);
                }
                // A revoked or blocked credential ends the watch.
                Err(true) => return,
                // A transient failure announces nothing and keeps the last
                // known list.
                Err(false) => {}
            }
        }
        if changed && peer.notify_tool_list_changed().await.is_err() {
            return;
        }
    }
}

impl ServerHandler for TrovatoMcpServer {
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        // The credential was checked by the route. A session restored from
        // Redis replays this call without a request, so only the site's switch
        // is asked here.
        self.state
            .ai_providers()
            .ai_allowed(crate::services::ai_switch::AiFeature::ExternalAgents)
            .await
            .map_err(|e| McpError::invalid_request(e.to_string(), None))?;
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        if let Some(holder) = holder_of(&context.extensions) {
            let state = self.state.clone();
            let peer = context.peer;
            let scope = context
                .extensions
                .get::<axum::http::request::Parts>()
                .and_then(|parts| parts.extensions.get::<super::RequestScope>())
                .and_then(|s| s.0);
            tokio::spawn(async move {
                let watch = watch_tool_list(state, holder, peer);
                match scope {
                    Some(scope) => crate::tenant_scope::scope(scope, watch).await,
                    None => watch.await,
                }
            });
        }
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .enable_resources()
                .build(),
        )
        .with_instructions(
            "Trovato CMS MCP server. Provides tools for content management \
             (CRUD, search, categories) and resources for schema introspection. \
             All operations respect the authenticated user's permissions, and \
             every call is recorded. A change a tool would make is stored as a \
             proposal for a person to apply.",
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        scoped(&context.extensions, async {
            let principal = self.principal(&context.extensions).await?;
            Ok(ListToolsResult::with_all_items(
                self.tool_models(&principal).await?,
            ))
        })
        .await
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        scoped(&context.extensions, async {
            let principal = self.principal(&context.extensions).await?;
            let arguments = serde_json::Value::Object(request.arguments.unwrap_or_default());
            self.call_named(&principal, &request.name, arguments)
                .await
                .map(Into::into)
        })
        .await
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        scoped(&context.extensions, async {
            let principal = self.principal(&context.extensions).await?;
            if !self.may_read_resources(&principal).await? {
                return Ok(ListResourcesResult::with_all_items(Vec::new()));
            }
            resources::list_resources()
        })
        .await
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        scoped(&context.extensions, async {
            let principal = self.principal(&context.extensions).await?;
            if !self.may_read_resources(&principal).await? {
                return Ok(ListResourceTemplatesResult::with_all_items(Vec::new()));
            }
            resources::list_resource_templates()
        })
        .await
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        scoped(&context.extensions, async {
            let principal = self.principal(&context.extensions).await?;
            let user_ctx = crate::tools::user_context(&self.state, &principal)
                .await
                .map_err(|e| to_mcp_error(&e))?;
            resources::read_resource(&self.state, &user_ctx, request)
                .await
                .map(Into::into)
        })
        .await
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
