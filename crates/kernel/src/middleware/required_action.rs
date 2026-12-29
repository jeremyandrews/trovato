//! The session gate that forces a required action before anything else:
//! changing an expired password (B351), and setting up a second factor a role
//! requires (B353).
//!
//! `routes::sign_in` sets a flag in the session when it decides an action is
//! owed; this layer refuses every other request until the page that clears it
//! has. One more action is one more entry in `REQUIRED_ACTIONS` plus whatever
//! sets it, with this layer unchanged. It reads the session and nothing else:
//! what is owed was decided at sign in.
//!
//! The entries are in order. A session holding several flags is sent to the
//! first one it holds, and only that action's own pages are open to it;
//! once that flag clears, the next one it holds takes over. Exempting every
//! flagged action's pages from every other's check instead would send a
//! session holding two from each clearing page to the other, forever.
//!
//! A flag that cannot be read (the session store failed, or the value does
//! not decode) counts as set: the gate never opens because it could not
//! tell whether it should be shut.
//!
//! Sits after the session layer and both authentication layers
//! (`authenticate_bearer_token`, `authenticate_api_token`), so it reads the
//! session the handler will run on. A request a token authenticated (an API
//! token or an OAuth one), with no signed-in cookie session, runs on an
//! ephemeral session built fresh for it, which never carries a flag, so such a
//! request is not gated. A request carrying a signed-in cookie session (with
//! or without a token beside it) is gated by that session's flags.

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

/// Session key: a role the signed in account holds requires a second factor
/// and it has none that works here (B353). Set by `routes::sign_in`; cleared
/// once the account has set one up.
pub const SESSION_SECOND_FACTOR_REQUIRED: &str = "second_factor_required";

/// The code of the refusal a session held for a second factor gets, which a
/// client can act on.
pub const SECOND_FACTOR_SETUP_REQUIRED: &str = "second_factor_setup_required";

/// One required action: a session flag, the pages that may still be `GET`
/// (the ones that show its forms; a browser elsewhere is sent to the first)
/// and the addresses that may still be `POST` (what the forms submit to).
///
/// Exempting a *page* rather than a *path* matters here: `/user/profile` is
/// also the full profile editor (name, mail, timezone), reachable by `POST`.
/// Exempting that `POST` too would let a flagged session go on changing
/// everything else about the account while never clearing the flag, so only
/// the `GET` of `/user/profile` is let through; the `POST` that actually
/// clears the flag goes to the different address `/user/password`.
struct RequiredAction {
    key: &'static str,
    /// The `code` of the 403 a client that is no browser gets.
    code: &'static str,
    /// Where a browser elsewhere is sent, and one of the pages it may view.
    home: &'static str,
    /// The other pages it may view.
    also_view: &'static [&'static str],
    submit: &'static [&'static str],
    message: &'static str,
}

/// Every required action this layer enforces, the first owed first: a password
/// is changed before a factor is set up.
///
/// The second factor's pages are the ones that add a factor and no more:
/// turning one off, renaming or removing a passkey and removing the password
/// stay shut.
const REQUIRED_ACTIONS: &[RequiredAction] = &[
    RequiredAction {
        key: SESSION_PASSWORD_CHANGE_REQUIRED,
        code: "forbidden",
        home: "/user/profile",
        also_view: &[],
        submit: &["/user/password"],
        message: "Your password has expired and must be changed before you can continue.",
    },
    RequiredAction {
        key: SESSION_SECOND_FACTOR_REQUIRED,
        code: SECOND_FACTOR_SETUP_REQUIRED,
        home: "/user/two-factor",
        also_view: &["/user/passkeys"],
        submit: &[
            "/user/two-factor/setup",
            "/user/two-factor/confirm",
            "/user/webauthn/register/start",
            "/user/webauthn/register/finish",
        ],
        message: "One of your roles requires a second factor. Set one up at /user/two-factor \
                  before you continue.",
    },
];

/// Requests no required action ever blocks: signing out, and reading a
/// static asset. The static router serves `GET /static/{*path}` (and so
/// `HEAD`); nothing else under that prefix, and no other method, is an asset.
fn always_exempt(path: &str, method: &Method) -> bool {
    (method == Method::POST
        && (path == "/user/logout" || crate::routes::inbound::is_intake_path(path)))
        || ((method == Method::GET || method == Method::HEAD)
            && (path.starts_with("/static/")
                || crate::routes::theme_sheet::is_public_sheet_path(path)))
}

/// The middleware. See the module documentation for where it sits.
pub async fn enforce_required_actions(
    session: Session,
    request: Request<Body>,
    next: Next,
) -> Response {
    if always_exempt(request.uri().path(), request.method()) {
        return next.run(request).await;
    }

    // A session signed in on another tenant's host owes nothing here.
    let own_session = match session
        .get::<uuid::Uuid>(crate::routes::auth::SESSION_TENANT_ID)
        .await
    {
        Ok(Some(tenant)) => tenant == crate::tenant_scope::write_tenant(),
        _ => true,
    };
    if !own_session {
        return next.run(request).await;
    }

    if let Some(action) = first_flagged(REQUIRED_ACTIONS, &session).await {
        let path = request.uri().path();
        if !own_page(action, request.method(), path) {
            return refusal(path, request.headers(), action);
        }
    }

    next.run(request).await
}

/// Whether the session carries the flag `key`. A read that fails counts as
/// set (see the module documentation).
async fn flag_set(session: &Session, key: &str) -> bool {
    match session.get::<bool>(key).await {
        Ok(flag) => flag.unwrap_or(false),
        Err(e) => {
            tracing::error!(error = %e, key, "failed to read a required action flag");
            true
        }
    }
}

/// Whether this session owes a password change, as the gate itself would
/// answer: a flag that cannot be read counts as owed.
pub async fn password_change_required(session: &Session) -> bool {
    flag_set(session, SESSION_PASSWORD_CHANGE_REQUIRED).await
}

/// Whether this session is held until its account has a second factor, as the
/// gate itself would answer: a flag that cannot be read counts as held.
pub async fn second_factor_required(session: &Session) -> bool {
    flag_set(session, SESSION_SECOND_FACTOR_REQUIRED).await
}

/// The first of `actions` (in order) whose flag the session holds, reading
/// no flag past it.
async fn first_flagged<'a>(
    actions: &'a [RequiredAction],
    session: &Session,
) -> Option<&'a RequiredAction> {
    for action in actions {
        if flag_set(session, action.key).await {
            return Some(action);
        }
    }
    None
}

/// Whether the request is one of `action`'s own pages, the ones that clear
/// it, which are all a session flagged for it may reach (besides
/// [`always_exempt`]).
fn own_page(action: &RequiredAction, method: &Method, path: &str) -> bool {
    (method == Method::GET && (path == action.home || action.also_view.contains(&path)))
        || (method == Method::POST && action.submit.contains(&path))
}

/// `303` to the page that would clear the action, for a browser; `403` for
/// everyone else, including every `/api` caller whatever it sent as `Accept`.
fn refusal(path: &str, headers: &HeaderMap, action: &RequiredAction) -> Response {
    if !is_api(path) && wants_html(headers) {
        Redirect::to(action.home).into_response()
    } else {
        AppError::action_required(action.code, action.message).into_response()
    }
}

/// Whether `path` is in the API namespace: `/api` itself or under `/api/`,
/// not a page whose address merely begins with those letters.
fn is_api(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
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
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tower_sessions::session::{Id, Record};
    use tower_sessions::session_store::{self, SessionStore};

    #[test]
    fn logging_out_and_static_assets_are_always_exempt() {
        assert!(always_exempt("/user/logout", &Method::POST));
        assert!(always_exempt("/static/css/admin.css", &Method::GET));
        assert!(always_exempt("/static/css/admin.css", &Method::HEAD));
        assert!(!always_exempt("/user/logout", &Method::GET));
        assert!(!always_exempt("/admin", &Method::GET));
        // The preview routes are an owner's pages, not stylesheets.
        assert!(always_exempt(
            &format!("/_theme/{}.css", "a".repeat(64)),
            &Method::GET
        ));
        assert!(!always_exempt("/_theme/preview", &Method::GET));
        assert!(!always_exempt("/_theme/preview.css", &Method::GET));
    }

    #[test]
    fn only_reading_a_static_asset_is_exempt() {
        // Paths that merely begin with the same letters are pages, not assets.
        assert!(!always_exempt("/static-example", &Method::GET));
        assert!(!always_exempt("/statistics", &Method::GET));
        assert!(!always_exempt("/static", &Method::GET));
        // The static router answers `GET` (and so `HEAD`) only.
        assert!(!always_exempt("/static/css/admin.css", &Method::POST));
        assert!(!always_exempt("/static/css/admin.css", &Method::DELETE));
    }

    const FIRST: RequiredAction = RequiredAction {
        key: "first",
        code: "first",
        home: "/first",
        also_view: &[],
        submit: &["/first/submit"],
        message: "first",
    };
    const SECOND: RequiredAction = RequiredAction {
        key: "second",
        code: "second",
        home: "/second",
        also_view: &["/second/too"],
        submit: &["/second/submit", "/second/too/submit"],
        message: "second",
    };

    #[tokio::test]
    async fn a_session_holding_two_flags_is_sent_to_the_first_and_can_clear_it() {
        let actions = [FIRST, SECOND];
        let session = Session::new(None, Arc::new(tower_sessions::MemoryStore::default()), None);
        assert!(first_flagged(&actions, &session).await.is_none());

        session.insert("first", true).await.unwrap();
        session.insert("second", true).await.unwrap();
        let first = first_flagged(&actions, &session).await.unwrap();
        assert_eq!(first.key, "first");
        // The first action's own pages are open, so it can be cleared; the
        // second action's are not until it is.
        assert!(own_page(first, &Method::GET, "/first"));
        assert!(own_page(first, &Method::POST, "/first/submit"));
        assert!(!own_page(first, &Method::GET, "/second"));
        assert!(!own_page(first, &Method::POST, "/first"));

        // Once the first is cleared, the second takes over.
        session.remove::<bool>("first").await.unwrap();
        let second = first_flagged(&actions, &session).await.unwrap();
        assert_eq!(second.key, "second");
        assert!(own_page(second, &Method::GET, "/second"));
        assert!(!own_page(second, &Method::GET, "/first"));
        // An action with several pages opens each, by its own method and by
        // its exact address.
        assert!(own_page(second, &Method::GET, "/second/too"));
        assert!(own_page(second, &Method::POST, "/second/submit"));
        assert!(own_page(second, &Method::POST, "/second/too/submit"));
        assert!(!own_page(second, &Method::POST, "/second/too"));
        assert!(!own_page(second, &Method::GET, "/second/submit"));
        assert!(!own_page(second, &Method::PUT, "/second/submit"));
        assert!(!own_page(second, &Method::GET, "/second/too/"));
        assert!(!own_page(second, &Method::GET, "/second/too/more"));
    }

    fn browser() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, "text/html".parse().unwrap());
        headers
    }

    #[test]
    fn only_the_api_namespace_is_refused_rather_than_redirected() {
        let action = &REQUIRED_ACTIONS[0];
        for page in ["/apiary", "/api-docs", "/apis"] {
            assert_eq!(
                refusal(page, &browser(), action).status(),
                axum::http::StatusCode::SEE_OTHER,
                "{page} is a page, not the API"
            );
        }
        for api in ["/api", "/api/v1/items"] {
            assert_eq!(
                refusal(api, &browser(), action).status(),
                axum::http::StatusCode::FORBIDDEN,
                "{api}"
            );
        }
    }

    /// A session store that is down: every read and write fails.
    #[derive(Debug)]
    struct DownStore;

    #[async_trait::async_trait]
    impl SessionStore for DownStore {
        async fn save(&self, _: &Record) -> session_store::Result<()> {
            Err(session_store::Error::Backend("down".into()))
        }
        async fn load(&self, _: &Id) -> session_store::Result<Option<Record>> {
            Err(session_store::Error::Backend("down".into()))
        }
        async fn delete(&self, _: &Id) -> session_store::Result<()> {
            Err(session_store::Error::Backend("down".into()))
        }
    }

    #[tokio::test]
    async fn a_flag_that_cannot_be_read_counts_as_set() {
        let session = Session::new(Some(Id::default()), Arc::new(DownStore), None);
        assert!(flag_set(&session, SESSION_PASSWORD_CHANGE_REQUIRED).await);
    }
}
