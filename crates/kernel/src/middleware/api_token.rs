//! API token authentication middleware.
//!
//! Checks for `Authorization: Bearer <token>` headers and, if valid,
//! authenticates the request as the token's user **for this request only**.
//!
//! # Stateless by construction
//!
//! A token is a credential the client sends on every request, so a token
//! request must leave nothing behind: no cookie, no server-side session, no
//! entry in the per-user session index. Handlers, though, find the current user
//! by reading `SESSION_USER_ID` from the request's `Session`, and there are
//! dozens of those readers. Rather than teach each of them about tokens, the
//! middleware replaces the request's `Session` extension with an *ephemeral*
//! session backed by a throwaway [`MemoryStore`] that holds the token's user.
//! Every existing reader works unchanged, and nothing it writes goes anywhere.
//!
//! This relies on how `tower-sessions` (0.14) saves: `SessionManager` keeps its
//! own clone of the session it created, inserts another clone into the request
//! extensions, and after the inner service returns it inspects and saves only
//! its own clone. Replacing the extension therefore cannot cause a save, a
//! `Set-Cookie` or a Redis record: the manager's session is never touched, and
//! the ephemeral one is never saved by anyone.

use crate::error::AppError;
use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use tower_sessions::{MemoryStore, Session};
use uuid::Uuid;

use crate::routes::auth::SESSION_USER_ID;
use crate::state::AppState;
use crate::tools::Credential;

/// Middleware that authenticates via Bearer token.
///
/// If an `Authorization: Bearer <token>` header is present:
/// - Valid token (decided by [`crate::services::api_token::resolve`], the one
///   resolver the MCP server shares) -> the rest of this request sees an
///   ephemeral session holding the token's user (see the module docs), and
///   [`ApiTokenAuth`] is inserted
/// - Invalid/expired, or the token's user is blocked -> returns 401 JSON error
/// - No header -> passes through (session auth may still work)
///
/// If the session already contains a user_id (cookie auth), that takes precedence
/// and the Bearer token is ignored. This avoids overwriting an existing cookie
/// session with a potentially different token user.
///
/// An OAuth access token is judged the same way by the layer outside this one,
/// [`crate::middleware::authenticate_bearer_token`], which leaves everything
/// that is not one to this.
pub async fn authenticate_api_token(
    State(state): State<AppState>,
    session: Session,
    request: Request<Body>,
    next: Next,
) -> Response {
    let raw = match bearer_token(&state, &request) {
        // One the OAuth layer has judged already.
        Some(raw) if !is_oauth_token(&state, raw) => raw.to_string(),
        _ => return next.run(request).await,
    };
    authenticate(state, session, request, next, &raw).await
}

/// Whether `raw` is the OAuth layer's to judge: it looks like an access token
/// and this site issues them.
pub(super) fn is_oauth_token(state: &AppState, raw: &str) -> bool {
    crate::services::oauth::looks_like_token(raw) && state.oauth().is_some()
}

/// The bearer value the token layers must judge, or `None` when `request` has
/// none or its handler judges it itself.
pub(super) fn bearer_token<'r>(state: &AppState, request: &'r Request<Body>) -> Option<&'r str> {
    let path = request.uri().path();
    // A probe or a scrape carries an operator's token, not a user's.
    if crate::routes::health::carries_operator_token(request.method(), path) {
        return None;
    }
    // `/mcp` authenticates its own bearer token (B419f): a 401 there carries
    // `WWW-Authenticate: Bearer`, and no cookie session may stand in for it.
    // The endpoints a client calls to get a token take none: a client that
    // sends its old one along must not be refused the new one for it.
    if path == crate::routes::mcp::PATH
        || (state.oauth().is_some() && crate::routes::oauth::is_client_endpoint(path))
    {
        return None;
    }
    request
        .headers()
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// Run the rest of `request` as the account the bearer token `raw` acts as, or
/// refuse it. The one path both kinds of token take.
pub(super) async fn authenticate(
    state: AppState,
    session: Session,
    request: Request<Body>,
    next: Next,
    raw_token: &str,
) -> Response {
    // If session already has a user (cookie auth), let it take precedence.
    // Identity alone is correct (B419c): the cookie user keeps their own rights
    // and the token is ignored, so no grant applies.
    if crate::routes::auth::session_user_id_in_scope(&session)
        .await
        .is_some()
    {
        return next.run(request).await;
    }

    let token = match crate::services::api_token::resolve(&state, raw_token).await {
        Ok(Some(holder)) => holder,
        Ok(None) => return invalid_token(&state, raw_token),
        Err(e) => {
            tracing::error!(error = %e, "failed to look up a bearer token");
            return AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error",
            )
            .into_response();
        }
    };
    let user_id = token.user.id;
    // Judged on the path with any language prefix removed (`/it/user/password`
    // is the password form too); an alias rewrite is judged again where it
    // happens (`path_alias_fallback`), on the path it rewrites to.
    let (judged, _) = crate::middleware::path_alias::strip_language_prefix(
        request.uri().path(),
        &state.known_languages(),
    );
    let auth = ApiTokenAuth {
        user_id,
        credential: token.credential,
        grant: token.grant,
    };
    if let Some(refusal) = auth.refusal(request.method(), &judged) {
        return refusal;
    }

    // An ephemeral session for the rest of this request, holding the token's
    // user, in place of the cookie session the session layer created. The
    // layer's own session object is left untouched, so it is not saved and no
    // cookie is sent.
    let ephemeral = Session::new(None, Arc::new(MemoryStore::default()), None);
    // The grant rides in the same ephemeral session, resolved just now from the
    // database: the web helpers read it back to intersect the user's rights
    // with it (`auth_scope::effective_rights`). A cookie session never holds it.
    if let Err(e) = ephemeral.insert(SESSION_USER_ID, user_id).await {
        tracing::error!(error = %e, "failed to build the request session for an API token");
        return AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
            .into_response();
    }
    if let Err(e) = ephemeral
        .insert(crate::auth_scope::SESSION_TOKEN_GRANT, &auth.grant)
        .await
    {
        tracing::error!(error = %e, "failed to build the request session for an API token");
        return AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
            .into_response();
    }

    // Mark the request as bearer-authenticated so a downstream handler can tell
    // "this caller presented a token" from "this caller had a session cookie".
    // The two differ for CSRF: a cookie is *ambient* credentials a browser
    // attaches to a cross-site request by itself, which is the whole attack CSRF
    // tokens exist to stop; a bearer token is not attached by any browser
    // automatically, so a request authenticated by one carries no CSRF exposure.
    // See `routes::plugin_api` (G-CSRF-NO-BEARER-BYPASS).
    let mut request = request;
    request.extensions_mut().insert(ephemeral);
    request.extensions_mut().insert(auth);

    // The same fact, for code that only has the session and the headers to go
    // on (`routes::helpers::require_csrf_header`). A task-local rather than a
    // session key: it exists only while this request's future runs, only this
    // middleware can set it, and no cookie session can ever carry it.
    TOKEN_AUTHENTICATED.scope((), next.run(request)).await
}

/// Whether `path` is account management: a token without `full` is refused it.
///
/// Everything under `/user` (password, email, profile, sessions, passkeys,
/// recovery codes, account deletion, the token form), the token API, and
/// `/oauth/authorize`, which no token may use because only a person in a
/// browser consents. A GET of another user's public page `/user/<id>` is a read
/// and stays open. Refusing by prefix means a route added under `/user` later
/// is refused to a narrow token unless it is listed here as open.
fn account_refusal(
    method: &axum::http::Method,
    path: &str,
    grant: &crate::auth_scope::TokenGrant,
) -> Option<Response> {
    let path = path.trim_end_matches('/');
    if path == "/oauth/authorize" {
        return Some(
            AppError::forbidden(
                "/oauth/authorize needs a person in a browser; no token may consent",
            )
            .into_response(),
        );
    }
    if grant.is_full() {
        return None;
    }
    let public_profile = method == axum::http::Method::GET
        && path
            .strip_prefix("/user/")
            .is_some_and(|id| Uuid::parse_str(id).is_ok());
    // Every administration page: a token without `full` is never an
    // administrator, and a role of its owner that happens to hold a content
    // permission an admin screen asks for does not open the screen.
    let admin = path == "/admin" || path.starts_with("/admin/");
    let account = admin
        || path == "/user"
        || path.starts_with("/user/")
        || path == "/api/tokens"
        || path.starts_with("/api/tokens/")
        || path == "/api/v1/tokens"
        || path.starts_with("/api/v1/tokens/");
    (account && !public_profile).then(|| {
        AppError::forbidden(
            "Account management and administration need a token with the `full` scope",
        )
        .into_response()
    })
}

/// Whether an OAuth token is refused `path`: everything outside the JSON API, and
/// on it everything but reading and calling a tool.
///
/// An OAuth client is a program the person never saw the inside of, so it gets
/// what the consent screen spoke of and no more, `full` included. A write goes
/// through `/api/v1/tools/{name}`, where the invoker turns it into a proposal;
/// the older JSON routes write directly, so none of them takes one. Its own
/// credentials would outlive the consent, so it neither lists nor makes any.
fn oauth_refusal(method: &axum::http::Method, path: &str) -> Option<Response> {
    use axum::http::Method;
    let path = path.trim_end_matches('/');
    let under = |prefix: &str| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let tokens = under("/api/tokens") || under("/api/v1/tokens");
    let open = under("/api")
        && !tokens
        && match *method {
            Method::GET | Method::HEAD => true,
            Method::POST => path
                .strip_prefix("/api/v1/tools/")
                .is_some_and(|name| !name.is_empty() && !name.contains('/')),
            _ => false,
        };
    (!open).then(|| {
        AppError::forbidden(
            "An OAuth token may use the MCP endpoint, read the JSON API and call its tools",
        )
        .into_response()
    })
}

/// The 401 for a token that does not authenticate anyone: unknown, expired,
/// revoked, or belonging to a blocked account.
fn invalid_token(state: &AppState, raw_token: &str) -> Response {
    let refusal = AppError::unauthorized("Invalid or expired API token").into_response();
    if !is_oauth_token(state, raw_token) {
        return refusal;
    }
    (
        [(
            axum::http::header::WWW_AUTHENTICATE,
            crate::routes::oauth::challenge(state, true),
        )],
        refusal,
    )
        .into_response()
}

tokio::task_local! {
    /// Set for the duration of a request this middleware authenticated.
    static TOKEN_AUTHENTICATED: ();
}

/// Whether the request currently being handled was authenticated by a bearer
/// token (and not by a session cookie).
///
/// True only inside a request that this module authenticated.
/// Code that spawns a task loses it, so the answer there is `false`, which is
/// the safe direction: a CSRF check falls back to requiring a token.
pub fn is_token_authenticated() -> bool {
    TOKEN_AUTHENTICATED.try_with(|_| ()).is_ok()
}

/// Marker inserted when an `Authorization: Bearer <token>` **authenticated**
/// this request, an API token or an OAuth access token.
///
/// Deliberately not inserted when a session cookie already identified the user:
/// in that case the bearer header was ignored and the request is cookie-
/// authenticated, so it is CSRF-exposed exactly as before.
#[derive(Debug, Clone)]
pub struct ApiTokenAuth {
    /// The user the token authenticated.
    pub user_id: Uuid,
    /// Which token it was, for the audit; never the token itself.
    pub credential: Credential,
    /// What the token may do, as resolved for this request.
    pub grant: crate::auth_scope::TokenGrant,
}

impl ApiTokenAuth {
    /// `user_id` calling through this token, as the tool invoker is told.
    pub(crate) fn principal(&self, user_id: Uuid) -> crate::tools::Principal {
        crate::tools::Principal {
            user_id: Some(user_id),
            credential: self.credential.clone(),
        }
    }

    /// The refusal of a request to `path` by this token, if the token may not go
    /// there whatever its user may do. Asked again for the path an alias is
    /// rewritten to.
    pub(crate) fn refusal(&self, method: &axum::http::Method, path: &str) -> Option<Response> {
        account_refusal(method, path, &self.grant).or_else(|| {
            matches!(self.credential, Credential::OAuth { .. })
                .then(|| oauth_refusal(method, path))
                .flatten()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::oauth_refusal;
    use axum::http::Method;

    #[test]
    fn an_oauth_token_reads_the_api_and_calls_its_tools() {
        for (method, path) in [
            (Method::GET, "/api/v1/items"),
            (Method::HEAD, "/api/v1/tools"),
            (Method::GET, "/api/v1/tools/item_get"),
            (Method::POST, "/api/v1/tools/item_create"),
        ] {
            assert!(oauth_refusal(&method, path).is_none(), "{method} {path}");
        }
        for (method, path) in [
            (Method::GET, "/"),
            (Method::GET, "/apiary"),
            (Method::GET, "/admin"),
            (Method::GET, "/user/profile"),
            (Method::GET, "/item/1"),
            (Method::GET, "/oauth/authorize"),
            (Method::GET, "/api/v1/tokens"),
            (Method::GET, "/api/tokens/"),
            (Method::DELETE, "/api/v1/tokens/1"),
            (Method::POST, "/api/v1/items"),
            (Method::PUT, "/api/v1/items/1"),
            (Method::POST, "/api/v1/tools"),
            (Method::POST, "/api/v1/tools/a/b"),
            (Method::DELETE, "/api/v1/tools/item_create"),
        ] {
            assert!(oauth_refusal(&method, path).is_some(), "{method} {path}");
        }
    }
}
