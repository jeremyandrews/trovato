//! The kernel's account routes: every route it serves under `/user` (B426).
//!
//! Each route module that serves a page under `/user` declares those routes
//! in one `ACCOUNT_ROUTES` table and builds its router from it with
//! `serve`. [`account_routes`] walks every such table, so the same
//! definition answers two questions with no second list to keep in step:
//!
//! - what the router serves under `/user`, and
//! - which paths no stored redirect may take over
//!   (`crate::middleware::redirect`) and no redirect may be written for
//!   (`crate::services::reserved_path`; an alias stays refused for all of
//!   `/user`, which alias resolution never serves).
//!
//! A path matches a route the way axum matches it: segment by segment, a
//! `{param}` segment taking any one non-empty segment, judged after
//! percent-decoding as axum's `Path` decodes it. A route whose
//! parameters the kernel only serves as UUIDs ([`Param::Uuid`]) matches
//! only when every parameter is one: `/user/{id}` is a profile for a UUID
//! and a 404 for a number, so a Drupal `/user/1` redirect is not a kernel
//! page and is served, while `/user/<uuid>` is never redirected away.
//!
//! `serve` refuses, at router build time, a route that is not in a table
//! [`account_routes`] walks, so a module cannot serve account routes the
//! protection does not know about. A route registered under `/user` some
//! other way (a plain `.route`, bypassing these tables) is protected only
//! partly: the middleware skips a direct request axum matched to a `/user`
//! pattern this module does not know, but a Drupal `/?q=` link to it and
//! every redirect writer see only these tables. Declare every `/user` route
//! here.

use axum::Router;
use axum::routing::MethodRouter;

use crate::state::AppState;

/// What a route's `{param}` segments must be for the kernel to serve them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Param {
    /// Any one non-empty segment: a token, a name, a device id.
    Any,
    /// A UUID; anything else answers 404 (or 400) from the route.
    Uuid,
}

impl Param {
    /// Whether the route serves `segment`, a raw (possibly percent-encoded)
    /// path segment. Judged on the decoded value, as the handler's `Path`
    /// extractor sees it: `/user/%30190...` is the same profile as
    /// `/user/0190...`. A segment that does not decode to UTF-8 is not
    /// served (`Path` refuses it).
    fn accepts(self, segment: &str) -> bool {
        let Ok(decoded) = urlencoding::decode(segment) else {
            return false;
        };
        !decoded.is_empty()
            && match self {
                Param::Any => true,
                Param::Uuid => uuid::Uuid::parse_str(&decoded).is_ok(),
            }
    }
}

/// One kernel route under `/user`.
pub struct AccountRoute {
    /// The axum route pattern, `{name}` for a parameter segment.
    pub path: &'static str,
    /// What the pattern's parameters must be for the kernel to serve them.
    pub param: Param,
    /// The handlers the router serves at `path`.
    pub(crate) methods: fn() -> MethodRouter<AppState>,
}

impl AccountRoute {
    /// Whether the kernel serves `path` (no query string) through this route.
    pub fn matches(&self, path: &str) -> bool {
        let mut want = self.path.split('/');
        let mut have = path.split('/');
        loop {
            match (want.next(), have.next()) {
                (None, None) => return true,
                (Some(w), Some(h)) => {
                    let ok = if w.starts_with('{') && w.ends_with('}') {
                        self.param.accepts(h)
                    } else {
                        w == h
                    };
                    if !ok {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }
}

/// Every module's account route table. A module that serves a route under
/// `/user` adds its table here once; `serve` refuses one that is missing.
const TABLES: &[&[AccountRoute]] = &[
    super::external_login::ACCOUNT_ROUTES,
    super::user_profile::ACCOUNT_ROUTES,
    super::auth::ACCOUNT_ROUTES,
    super::mail_preference::ACCOUNT_ROUTES,
    super::user_delete::ACCOUNT_ROUTES,
    super::password_reset::ACCOUNT_ROUTES,
    super::webauthn::ACCOUNT_ROUTES,
    super::two_factor::ACCOUNT_ROUTES,
    super::sign_in::ACCOUNT_ROUTES,
    super::sessions::ACCOUNT_ROUTES,
    super::recovery::ACCOUNT_ROUTES,
    super::api_token::ACCOUNT_ROUTES,
    super::oauth_pages::ACCOUNT_ROUTES,
    super::admin_user::ACCOUNT_ROUTES,
];

/// Every route the kernel serves under `/user`.
pub fn account_routes() -> impl Iterator<Item = &'static AccountRoute> {
    TABLES.iter().flat_map(|table| table.iter())
}

/// Whether `path` (no query string) is a page the kernel serves under
/// `/user`, which no stored redirect may take over.
pub fn is_account_route(path: &str) -> bool {
    (path == "/user" || path.starts_with("/user/")) && account_routes().any(|r| r.matches(path))
}

/// Whether `pattern` is one of the account route patterns, as axum's
/// `MatchedPath` reports a matched route.
pub fn is_account_pattern(pattern: &str) -> bool {
    account_routes().any(|r| r.path == pattern)
}

/// `router` with every route of `table` added.
///
/// # Panics
///
/// When a route of `table` is not in a table [`account_routes`] walks: it
/// would have no protection from stored redirects. Startup fails at once,
/// naming the route, rather than shipping that.
pub(crate) fn serve(router: Router<AppState>, table: &'static [AccountRoute]) -> Router<AppState> {
    if let Some(unknown) = table.iter().find(|r| !is_account_pattern(r.path)) {
        panic!(
            "account route {} is served from a table not listed in routes::account::TABLES",
            unknown.path
        );
    }
    table.iter().fold(router, |router, route| {
        router.route(route.path, (route.methods)())
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_account_route_is_under_user() {
        for route in account_routes() {
            assert!(
                route.path == "/user" || route.path.starts_with("/user/"),
                "{}",
                route.path
            );
        }
    }

    #[test]
    fn kernel_account_pages_match() {
        for path in [
            "/user",
            "/user/login",
            "/user/logout",
            "/user/register",
            "/user/profile",
            "/user/password-reset",
            "/user/password-reset/abc123",
            "/user/verify/abc123",
            "/user/0190a3c4-1b2c-7d3e-8f40-123456789abc",
            "/user/0190a3c4-1b2c-7d3e-8f40-123456789abc/cancel",
        ] {
            assert!(is_account_route(path), "{path}");
        }
    }

    #[test]
    fn a_percent_encoded_uuid_matches_as_the_handler_decodes_it() {
        // `%30` is `0`: the profile route serves the same account.
        for path in [
            "/user/%30190a3c4-1b2c-7d3e-8f40-123456789abc",
            "/user/0190a3c4-1b2c-7d3e-8f40-123456789ab%63",
            "/user/%30190a3c4-1b2c-7d3e-8f40-123456789abc/cancel",
            "/user/verify/%61bc",
        ] {
            assert!(is_account_route(path), "{path}");
        }
        assert!(!is_account_route("/user/%31"), "%31 is 1, not a UUID");
        assert!(!is_account_route("/user/verify/%FF"), "not UTF-8");
    }

    #[test]
    fn drupal_profile_paths_do_not_match() {
        for path in [
            "/user/1",
            "/user/1/track",
            "/user/1/track/feed",
            "/user/1/cancel",
            "/user/login/extra",
            "/user/verify/",
            "/user/",
            "/users",
            "/user-guide",
        ] {
            assert!(!is_account_route(path), "{path}");
        }
    }
}
