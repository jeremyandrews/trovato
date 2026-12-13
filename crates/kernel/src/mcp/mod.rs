//! MCP, served by the kernel (B419f).
//!
//! The site speaks the Model Context Protocol itself, over Streamable HTTP at
//! `/mcp` ([`crate::routes::mcp`]). There is no separate server to run and no
//! database credential to hand a client: a client holds an API token, and every
//! tool call goes through the invoker as that token's user with the token's
//! grant, on channel `mcp`, so a write is a proposal whatever the grant.
//!
//! - [`server`]: the handler, a projection of the tool registry and a few
//!   resources.
//! - [`session_store`]: sessions in Redis, so any instance serves any request.
//! - [`resources`]: site information and content types.
//!
//! The protocol revision is the newest rmcp 3.10 implements, `2026-07-28`,
//! which has no sessions and is served statelessly; clients that negotiate an
//! older revision (down to `2024-11-05`) get an `Mcp-Session-Id` session.

pub mod resources;
pub mod server;
pub mod session_store;
pub mod support;

use std::sync::Arc;

use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

use crate::models::SiteConfig;
use crate::state::AppState;

/// The site setting (`site_config`) that turns `/mcp` on or off: a boolean,
/// on when absent.
pub const SETTING_KEY: &str = "mcp_enabled";

/// The rmcp service `/mcp` forwards authenticated requests to.
pub type McpService = StreamableHttpService<server::TrovatoMcpServer, LocalSessionManager>;

/// Whether the site serves `/mcp`. Read on every request, so a change takes
/// effect at once on every instance. A setting that cannot be read leaves MCP
/// off: the safe side.
pub async fn enabled(state: &AppState) -> bool {
    match SiteConfig::get(state.db(), SETTING_KEY).await {
        Ok(Some(value)) => value.as_bool().unwrap_or(true),
        Ok(None) => true,
        Err(e) => {
            tracing::error!(error = %e, "could not read the mcp_enabled setting");
            false
        }
    }
}

/// Build the service for `state`.
///
/// Origin and host checking are the route's job (the hosts are the site's, and
/// they change at runtime), so rmcp's own lists are switched off here.
pub fn service(state: &AppState) -> McpService {
    let mut config = StreamableHttpServerConfig::default()
        .disable_allowed_hosts()
        .disable_allowed_origins();
    config.session_store = Some(Arc::new(session_store::RedisSessionStore::new(
        state.redis().clone(),
    )));
    let handler_state = state.clone();
    StreamableHttpService::new(
        move || Ok(server::TrovatoMcpServer::new(handler_state.clone())),
        Arc::new(LocalSessionManager::default()),
        config,
    )
}

/// The tenant scope of the HTTP request, carried in its extensions because
/// rmcp runs a session's handlers on tasks of its own, outside the request's
/// task local scope. Handlers re-enter it with [`server::scoped`].
#[derive(Debug, Clone, Copy)]
pub struct RequestScope(pub Option<crate::tenant_scope::Scope>);
