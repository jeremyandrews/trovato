//! The session gate that forces a required action before anything else
//! (B351): today, changing an expired password.
//!
//! A route sets a flag in the session when it decides an action is owed
//! (`routes::auth::flag_password_change_if_expired` for the one flag that
//! exists); this layer refuses every other request until the page that
//! clears it is visited. One flag today; a second (say, enrolling a second
//! factor) is one more entry in `REQUIRED_ACTIONS` plus whatever sets it,
//! with this layer unchanged.
//!
//! Each action's own view and submit page are exempt only from that
//! action's own check, so two actions flagged at once need one that clears
//! before the other's pages open up; with one flag today that never arises.
//!
//! Sits after the session layer and both authentication layers
//! (`authenticate_bearer_token`, `authenticate_api_token`): a request a
//! token authenticated runs on an ephemeral session those layers build
//! fresh for it, which never carries a flag this layer set on a cookie
//! session, so a token request is never gated.

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use tower_sessions::Session;

use crate::error::AppError;

/// Session key: the signed-in account's password is past the site's maximum
/// age ([`crate::models::PasswordPolicy`]) and must be changed before
/// anything else. Set by `routes::auth` right after a password login finds
/// the account expired; cleared once the password change succeeds.
pub const SESSION_PASSWORD_CHANGE_REQUIRED: &str = "password_change_required";

/// One required action: a session flag, the one page that may still be
/// `GET` (the page that shows the form, also where a browser elsewhere is
/// sent) and the one that may still be `POST` (what the form submits to).
///
/// Exempting a *page* rather than a *path* matters here: `/user/profile` is
/// also the full profile editor (name, mail, timezone), reachable by `POST`.
/// Exempting that `POST` too would let a flagged session go on changing
/// everything else about the account while never clearing the flag, so only
/// the `GET` of `/user/profile` is let through; the `POST` that actually
/// clears the flag goes to the different address `/user/password`.
struct RequiredAction {
    key: &'static str,
    view_page: &'static str,
    submit_page: &'static str,
    message: &'static str,
}

/// Every required action this layer enforces.
const REQUIRED_ACTIONS: &[RequiredAction] = &[RequiredAction {
    key: SESSION_PASSWORD_CHANGE_REQUIRED,
    view_page: "/user/profile",
    submit_page: "/user/password",
    message: "Your password has expired and must be changed before you can continue.",
}];

/// Requests no required action ever blocks: signing out, and static assets.
fn always_exempt(path: &str, method: &Method) -> bool {
    (method == Method::POST && path == "/user/logout") || path.starts_with("/static")
}

/// The middleware. See the module documentation for where it sits.
pub async fn enforce_required_actions(
    session: Session,
    request: Request<Body>,
    next: Next,
) -> Response {
    let path = request.uri().path().to_string();
    let method = request.method().clone();

    if always_exempt(&path, &method) {
        return next.run(request).await;
    }

    for action in REQUIRED_ACTIONS {
        let set: bool = session
            .get::<bool>(action.key)
            .await
            .ok()
            .flatten()
            .unwrap_or(false);
        let exempt = (method == Method::GET && path == action.view_page)
            || (method == Method::POST && path == action.submit_page);
        if set && !exempt {
            return refusal(&path, request.headers(), action);
        }
    }

    next.run(request).await
}

/// `303` to the page that would clear the action, for a browser; `403` for
/// everyone else, including every `/api` caller whatever it sent as `Accept`.
fn refusal(path: &str, headers: &HeaderMap, action: &RequiredAction) -> Response {
    if !path.starts_with("/api") && wants_html(headers) {
        Redirect::to(action.view_page).into_response()
    } else {
        AppError::forbidden(action.message).into_response()
    }
}

/// Whether the request's `Accept` names `text/html`, a browser, as
/// `middleware::error_page` asks the same question.
fn wants_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| accept.contains("text/html"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logging_out_and_static_assets_are_always_exempt() {
        assert!(always_exempt("/user/logout", &Method::POST));
        assert!(always_exempt("/static/css/admin.css", &Method::GET));
        assert!(!always_exempt("/user/logout", &Method::GET));
        assert!(!always_exempt("/admin", &Method::GET));
    }
}
