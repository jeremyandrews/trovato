#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The kernel has one notion of administrator (BL-33, then BG94).
//!
//! It used to have two. `require_admin` and `require_permission` read the
//! `users.is_admin` column (since BG94 an account is an administrator by
//! holding a role with `roles.is_admin`, and the column is gone); `UserContext::is_admin()` read the presence of an
//! `"administer site"` string in the context's permission list, and the context
//! builder pushed that string in for a column administrator. The two notions
//! disagreed in both directions, and each direction was a real defect:
//!
//! - a role granted `administer site` and nothing else passed
//!   `UserContext::is_admin()`, so it passed every bypass keyed on it —
//!   including the item routes — while still being refused by
//!   `require_permission` on the admin screens;
//! - a column administrator's context carried the marker, so a plugin asking
//!   `current-user-has-permission` got a literal answer from a list holding the
//!   marker and nothing the administrator's roles really granted.
//!
//! `administer site` is now an ordinary permission: it opens the structure and
//! configuration screens #92 gated on it, and nothing else. The role
//! property travels on the context as itself and `UserContext::can` is the one
//! bypass.
//!
//! The plugin half — an administrator passing a plugin's own
//! `current_user_has_permission` — is pinned in `ai_assistant_test.rs`, which
//! has the wasm fixture and the scripted provider to drive it.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app, test_ip_for, username};

/// Create a **non-superuser** holding exactly `permissions`, and log them in.
async fn user_holding(app: &TestApp, prefix: &str, permissions: &[&str]) -> String {
    common::user_holding(app, prefix, permissions).await.1
}

/// Create an administrator: an account holding the `administrator` role and
/// **no other** role, and log them in. Every pass they get is that role's
/// every permission property.
async fn superuser(app: &TestApp, prefix: &str) -> String {
    let name = username(prefix);
    app.create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    app.login(&name, "test-password-123").await
}

/// GET `path` as the holder of `cookies`, in that caller's own rate-limit
/// bucket. The suite shares one bucket per source address, so a test that does
/// not name its own gets a 403 from somewhere else entirely.
async fn get_as(app: &TestApp, path: &str, cookies: &str, bucket: &str) -> StatusCode {
    app.request_with_cookies(
        Request::get(path)
            .header("x-forwarded-for", test_ip_for(bucket))
            .body(Body::empty())
            .unwrap(),
        cookies,
    )
    .await
    .status()
}

/// GET `path` with no session at all.
async fn get_anonymous(app: &TestApp, path: &str, bucket: &str) -> StatusCode {
    app.request(
        Request::get(path)
            .header("x-forwarded-for", test_ip_for(bucket))
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .status()
}

/// The item route that asks for a permission of its own.
///
/// `/item/add/{type}` builds `create {type} content` from the path and checks
/// it against the viewer's context — the check that `UserContext::is_admin()`
/// used to short-circuit for anyone holding `administer site`.
const ADD_CONFERENCE: &str = "/item/add/conference";

/// The defect, stated as a test.
///
/// A role holding `administer site` and nothing else was an administrator to
/// every context-based check in the kernel (and a flag is not what makes one now). It is now a role holding one
/// ordinary permission, and that permission is not `create conference content`.
#[test]
fn administer_site_alone_does_not_open_an_item_route() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let cookies = user_holding(app, "onadmin-site-only", &["administer site"]).await;
        let status = get_as(app, ADD_CONFERENCE, &cookies, "onadmin-site-only").await;

        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "`administer site` is a permission, not the administrator property: a role \
             holding it and nothing else must not reach {ADD_CONFERENCE}, got {status}"
        );
    });
}

/// Nothing was weakened for the people the permission is for.
#[test]
fn the_named_permission_still_opens_the_item_route() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let cookies = user_holding(app, "onadmin-named", &["create conference content"]).await;
        let status = get_as(app, ADD_CONFERENCE, &cookies, "onadmin-named").await;

        assert_eq!(
            status,
            StatusCode::OK,
            "a non-administrator holding `create conference content` must reach \
             {ADD_CONFERENCE}, got {status}"
        );
    });
}

/// The administrator role is still the one bypass, on the route the permission
/// does not name.
#[test]
fn the_administrator_role_still_opens_the_item_route() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let cookies = superuser(app, "onadmin-super-item").await;
        let status = get_as(app, ADD_CONFERENCE, &cookies, "onadmin-super-item").await;

        assert_eq!(
            status,
            StatusCode::OK,
            "the administrator role must still reach {ADD_CONFERENCE} with no other \
             role granting it, got {status}"
        );
    });
}

/// What `administer site` is actually for, after #92: the structure and
/// configuration screens. Losing the item routes must not cost it these.
///
/// `/admin` itself is deliberately **not** in this list. It was, until #97 gave
/// the dashboard its own `access administration pages`, which a role granted
/// `administer site` afterwards does not get for free — an upgrading site's
/// roles were granted it once by migration, and that is the only automatic
/// grant. `access_administration_pages_test` covers the dashboard. The menus
/// went the same way in BG100: they ask for `administer menus`, which the
/// roles of an upgrading site were granted once.
#[test]
fn administer_site_still_opens_the_structure_and_configuration_screens() {
    run_test(async {
        let app = shared_app().await;

        let cookies = user_holding(app, "onadmin-structure", &["administer site"]).await;

        for path in ["/admin/structure/types", "/admin/structure/aliases"] {
            let status = get_as(app, path, &cookies, "onadmin-structure").await;
            assert_eq!(
                status,
                StatusCode::OK,
                "`administer site` must still open {path}, got {status}"
            );
        }
        let status = get_as(app, "/admin/structure/menus", &cookies, "onadmin-structure").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "menus have their own");
    });
}

/// The anonymous role is untouched: it never held the marker, so it can neither
/// gain nor lose anything here.
#[test]
fn the_anonymous_role_is_unaffected() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        // Still served the public page its role grants.
        let front = get_anonymous(app, "/", "onadmin-anon-front").await;
        assert_eq!(
            front,
            StatusCode::OK,
            "the anonymous role still grants the front page, got {front}"
        );

        // And still refused the route it has no permission for.
        let add = get_anonymous(app, ADD_CONFERENCE, "onadmin-anon-add").await;
        assert_eq!(
            add,
            StatusCode::UNAUTHORIZED,
            "anonymous must not reach {ADD_CONFERENCE}, got {add}"
        );

        // An anonymous context is not an administrator, whatever its role holds.
        let status = get_anonymous(app, "/admin/structure/types", "onadmin-anon-admin").await;
        assert_ne!(
            status,
            StatusCode::OK,
            "anonymous must not open the structure screens, got {status}"
        );
    });
}
