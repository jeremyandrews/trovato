//! `/mcp`: the site's MCP server over Streamable HTTP (B419f).
//!
//! The route does four things before rmcp sees a request, in this order:
//!
//! 1. Answers 404 when the site setting [`crate::mcp::SETTING_KEY`] is off.
//! 2. Refuses a request whose `Origin` is not one of the site's own hosts
//!    (DNS rebinding: a page on another origin must not drive a visitor's
//!    local or private MCP endpoint). A request with no `Origin`, which is what
//!    every non browser client sends, passes.
//! 3. Authenticates `Authorization: Bearer <token>`, an API token or an OAuth
//!    access token, through the one token resolver
//!    ([`crate::services::api_token::resolve`]), on every request. Without a
//!    valid credential the answer is 401 with a `WWW-Authenticate: Bearer` that
//!    says where the site's authorization is described
//!    ([`super::oauth::challenge`]). The resolved [`TokenHolder`] rides in the request's extensions to
//!    the handler, which acts as that user with that token's grant.
//! 4. Hands the request to rmcp's service, which owns the protocol and the
//!    sessions (kept in Redis, [`crate::mcp::session_store`]).
//!
//! No cookie is read, set or trusted here, so there is nothing for a CSRF token
//! to protect: a browser attaches no bearer token on its own.

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};

use crate::mcp::McpService;
use crate::services::api_token::{self, TokenHolder};
use crate::state::AppState;

/// The route.
pub fn router(state: &AppState) -> Router<AppState> {
    let service: Arc<McpService> = Arc::new(crate::mcp::service(state));
    Router::new().route(
        "/mcp",
        any(move |State(state): State<AppState>, request: Request| {
            let service = service.clone();
            async move { handle(state, service, request).await }
        }),
    )
}

/// The path the route serves.
pub const PATH: &str = "/mcp";

async fn handle(state: AppState, service: Arc<McpService>, mut request: Request) -> Response {
    if !crate::mcp::enabled(&state).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Some(origin) = request.headers().get(header::ORIGIN)
        && !origin_allowed(&state, origin)
    {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    let Some(raw) = bearer_of(&request) else {
        return unauthorized(&state, false);
    };
    let holder: TokenHolder = match api_token::resolve(&state, &raw).await {
        Ok(Some(holder)) => holder,
        Ok(None) => return unauthorized(&state, true),
        Err(e) => {
            tracing::error!(error = %e, "failed to look up an API token for /mcp");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    // The per user HTTP allowance the session middleware charges a cookie user
    // is charged to the token owner here, whatever address the call comes from.
    {
        use crate::middleware::rate_limit::{RateLimitCaller, categorize_path_with};
        let category = categorize_path_with(
            PATH,
            request.method().as_str(),
            state.rate_limiter().static_prefixes(),
        );
        let roles = state
            .permissions()
            .user_role_names(holder.user.id)
            .await
            .unwrap_or_default();
        let key = format!("user:{}", holder.user.id);
        if let Err(retry_after) = state
            .rate_limiter()
            .check_as(category, &key, RateLimitCaller::User(&roles))
            .await
        {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, retry_after.to_string())],
                "rate limit exceeded",
            )
                .into_response();
        }
    }
    request.extensions_mut().insert(holder);
    request
        .extensions_mut()
        .insert(crate::mcp::RequestScope(crate::tenant_scope::current()));
    let response = service.handle(request).await;
    let (parts, body) = response.into_parts();
    let mut response = Response::from_parts(parts, Body::new(body));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The bearer token the request carries.
fn bearer_of(request: &Request) -> Option<String> {
    let value = request
        .headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty())
        .then(|| token.trim().to_string())
}

/// 401, naming the scheme a client must use and where to get authorized.
/// `presented` when the request did carry a token.
fn unauthorized(state: &AppState, presented: bool) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [
            (
                header::WWW_AUTHENTICATE,
                super::oauth::challenge(state, presented),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        "a valid access token is required",
    )
        .into_response()
}

/// The host of an origin or URL, lowercased, without scheme, userinfo or port.
fn host_of(origin: &str) -> Option<String> {
    let (scheme, rest) = origin.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, after) = bracketed.split_once(']')?;
        if !host
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return None;
        }
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':')?),
        };
        (host, port)
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let host_ok = !host.is_empty()
        && (host.contains(':')
            || host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'));
    let port_ok = port.is_none_or(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    (host_ok && port_ok).then(|| host.to_ascii_lowercase())
}

/// Whether `origin` is the site itself: the host of `SITE_URL`, or the address
/// of a hosted site. The port is not compared, so a development client on
/// another port of the same host is the same site.
fn origin_allowed(state: &AppState, origin: &HeaderValue) -> bool {
    let Some(host) = origin.to_str().ok().and_then(host_of) else {
        return false;
    };
    host_of(&state.runtime().site_url).is_some_and(|site| site == host)
        || state.tenant_domains().contains(&host)
}

#[cfg(test)]
mod tests {
    use super::host_of;

    #[test]
    fn hosts_are_read_from_origins() {
        assert_eq!(
            host_of("https://Example.com").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            host_of("http://localhost:3000").as_deref(),
            Some("localhost")
        );
        assert_eq!(host_of("http://[::1]:8080").as_deref(), Some("::1"));
        assert_eq!(
            host_of("https://a.example/x?y").as_deref(),
            Some("a.example")
        );
        assert_eq!(host_of("null"), None);
        assert_eq!(host_of("ftp://example.com"), None);
        assert_eq!(host_of("https://evil@example.com"), None);
        assert_eq!(host_of("https://example.com:x"), None);
        assert_eq!(host_of("https://exa mple.com"), None);
        assert_eq!(host_of("http://[::1"), None);
        assert_eq!(host_of("https://"), None);
    }
}
