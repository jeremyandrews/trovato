//! `POST /_in/{endpoint}`: where a provider posts its events.
//!
//! **No session and no CSRF token, on purpose**: the provider sends neither.
//! The request is authenticated by the endpoint's scheme over the raw bytes
//! (`crate::inbound`), and the path is exempt from the layers that serve
//! people (redirects, the installation check, language prefixes, the required
//! action gate, session tracking). The body is capped at 1 MB and read before
//! anything is verified. Answers: 200 stored, duplicate or unrouted; 400 not
//! verified; 404 unknown or disabled endpoint; 413 too large; 429 rate limited
//! or a `none` endpoint's queue is full; 503 so the provider retries.

use crate::routes::routing::post;
use axum::Extension;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};

use crate::inbound::intake::{self, Refused};
use crate::middleware::RequestedPath;
use crate::state::AppState;

/// The prefix every endpoint lives under.
pub const PREFIX: &str = "/_in";

/// Largest body accepted, in bytes.
const MAX_BODY: usize = 1024 * 1024;

/// Whether `path` is under `/_in/`, never a sibling such as `/_inbox`.
pub fn is_intake_path(path: &str) -> bool {
    path.strip_prefix(PREFIX)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether a request is a provider event: a `POST` under `/_in/`.
pub fn is_intake(method: &Method, path: &str) -> bool {
    *method == Method::POST && is_intake_path(path)
}

/// The intake route.
pub fn router() -> Router<AppState> {
    Router::new().route("/_in/{endpoint_id}", post(receive))
}

/// A language prefix is stripped before routing, after the host and rate limit
/// checks looked at the original path, so a prefixed address is refused here.
async fn receive(
    State(state): State<AppState>,
    asked: Option<Extension<RequestedPath>>,
    Path(endpoint_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> StatusCode {
    if asked.is_some_and(|Extension(asked)| !is_intake_path(&asked.0)) {
        return StatusCode::NOT_FOUND;
    }
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return StatusCode::PAYLOAD_TOO_LARGE;
    };
    match intake::receive(state.db(), &endpoint_id, &headers, &body).await {
        Ok(()) => StatusCode::OK,
        Err(Refused::NotFound) => StatusCode::NOT_FOUND,
        Err(Refused::Bad) => StatusCode::BAD_REQUEST,
        Err(Refused::Limited) => StatusCode::TOO_MANY_REQUESTS,
        Err(Refused::Unavailable) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_post_under_the_prefix_is_an_event() {
        assert!(is_intake(&Method::POST, "/_in/abc"));
        assert!(!is_intake(&Method::GET, "/_in/abc"));
        assert!(!is_intake(&Method::POST, "/_in"));
        assert!(!is_intake(&Method::POST, "/_inbox/abc"));
    }
}
