//! OAuth access token authentication.
//!
//! Two kinds of credential share the `Authorization: Bearer` header: OAuth
//! access tokens, which are JWTs, and API tokens, which are opaque. This layer
//! runs first and claims only the first kind; anything else, and any value at all
//! while OAuth is off, passes through untouched for
//! [`crate::middleware::authenticate_api_token`] to accept or refuse. Answering
//! 401 to those here is what once made every API token unusable in production.
//!
//! Which layer claims a token is all that differs. Who it acts as, what it may
//! do and which paths refuse it are decided in one place for both
//! ([`super::api_token`]).

use axum::{
    body::Body, extract::State, http::Request, middleware::Next, response::Response,
};
use tower_sessions::Session;

use crate::state::AppState;

/// Middleware that runs a request carrying an OAuth access token as the account
/// the token acts as, or answers 401. A request with none passes through.
pub async fn authenticate_bearer_token(
    State(state): State<AppState>,
    session: Session,
    request: Request<Body>,
    next: Next,
) -> Response {
    let raw = match super::api_token::bearer_token(&state, &request) {
        Some(raw) if super::api_token::is_oauth_token(&state, raw) => raw.to_string(),
        _ => return next.run(request).await,
    };
    super::api_token::authenticate(state, session, request, next, &raw).await
}
