#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The sign up link is offered only while sign up is open (B376, BL-112).
//!
//! Registration is closed by default and `GET /user/register` then answers
//! 403, so a page that links there sends a visitor to a refusal.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for};
use trovato_kernel::models::{RegistrationMode, SiteConfig};

/// The registration setting is one row shared by every test here, and by every
/// other test that changes it, in any process on the database.
static REGISTRATION: common::SiteLock = common::SiteLock::new("user_registration");

/// Put both registration settings back when the test ends. Called once, before
/// the test changes the mode: a second call would save the first change as the
/// original.
async fn restore_registration_on_exit(app: &TestApp) {
    let mut saved = Vec::new();
    for key in ["user_registration", "allow_user_registration"] {
        saved.push((
            key,
            SiteConfig::get(&app.db, key)
                .await
                .expect("read the registration setting before changing it"),
        ));
    }
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        for (key, value) in saved {
            match value {
                Some(value) => {
                    SiteConfig::set(&db, key, value)
                        .await
                        .expect("restore the registration setting");
                }
                None => {
                    SiteConfig::delete(&db, key)
                        .await
                        .expect("remove the registration setting");
                }
            }
        }
    });
}

/// A page as a visitor of its own: an address no other request, test or
/// process uses, so twenty runs of two copies at once never fill one
/// rate-limit bucket (the verify route is limited per address).
async fn page(app: &TestApp, path: &str) -> (StatusCode, String) {
    let response = app
        .request(
            Request::get(path)
                .header(header::ACCEPT, "text/html")
                .header(
                    "x-forwarded-for",
                    test_ip_for(&common::owned_name("b376-signup")),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    // Tera escapes a slash inside an attribute; compare the path as written.
    (
        status,
        String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
    )
}

#[test]
fn the_login_page_has_no_sign_up_link_while_registration_is_closed() {
    run_test(async {
        // Held until the cleanup has restored the setting, not just the body.
        REGISTRATION.hold().await;
        let app = shared_app().await;
        restore_registration_on_exit(app).await;
        RegistrationMode::AdminOnly.save(&app.db).await.unwrap();

        for path in ["/user/login", "/it/user/login"] {
            let (status, body) = page(app, path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(body.contains("login-card"), "{path} is the login page");
            assert!(
                !body.contains("/user/register"),
                "{path} links to a page that refuses: {body}"
            );
        }
        let (status, _) = page(app, "/user/register").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "the refusal itself stays");
    });
}

#[test]
fn the_login_page_links_to_sign_up_in_each_open_mode_with_the_language_prefix() {
    run_test(async {
        // Held until the cleanup has restored the setting, not just the body.
        REGISTRATION.hold().await;
        let app = shared_app().await;
        restore_registration_on_exit(app).await;
        for mode in [RegistrationMode::Open, RegistrationMode::Approval] {
            mode.save(&app.db).await.unwrap();
            let (status, body) = page(app, "/user/login").await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                body.contains("href=\"/user/register\""),
                "{mode:?}: link missing: {body}"
            );
            let (status, body) = page(app, "/it/user/login").await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                body.contains("href=\"/it/user/register\""),
                "{mode:?}: prefixed link missing: {body}"
            );
        }
    });
}

#[test]
fn a_failed_verification_offers_registering_again_only_while_sign_up_is_open() {
    run_test(async {
        // Held until the cleanup has restored the setting, not just the body.
        REGISTRATION.hold().await;
        let app = shared_app().await;
        restore_registration_on_exit(app).await;

        RegistrationMode::AdminOnly.save(&app.db).await.unwrap();
        let (_, body) = page(app, "/user/verify/b376-no-such-token").await;
        assert!(body.contains("Verification Failed"), "{body}");
        assert!(!body.contains("/user/register"), "{body}");

        for mode in [RegistrationMode::Open, RegistrationMode::Approval] {
            mode.save(&app.db).await.unwrap();
            for (path, href) in [
                ("/user/verify/b376-no-such-token", "href=\"/user/register\""),
                (
                    "/it/user/verify/b376-no-such-token",
                    "href=\"/it/user/register\"",
                ),
            ] {
                let (_, body) = page(app, path).await;
                assert!(body.contains("Verification Failed"), "{body}");
                assert!(body.contains(href), "{mode:?} {path}: {body}");
            }
        }
    });
}
