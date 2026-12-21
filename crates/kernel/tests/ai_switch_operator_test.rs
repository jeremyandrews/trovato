#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The AI switch page when the server's operator setting (`TROVATO_AI=off`)
//! has turned AI off (B409b): the page says so and why it cannot be changed
//! here, offers no switch, and refuses a crafted change.
//!
//! The setting is read once per process, so this file builds its own app with
//! the operator setting in its `Config` rather than in the environment, which
//! would reach every other test in the binary.
//!
//! Requires Postgres and Redis.

mod common;

/// The site-wide AI rows (`ai_providers`, `ai_defaults`, `ai_switch`), under the name
/// every file that writes them takes.
static AI_SETTINGS: common::SiteLock = common::SiteLock::new("ai_settings");

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test};
use trovato_kernel::models::SiteConfig;

static APP: tokio::sync::OnceCell<TestApp> = tokio::sync::OnceCell::const_new();

async fn app() -> &'static TestApp {
    APP.get_or_init(|| async {
        TestApp::with_config(|config| config.ai_operator = "off".to_string()).await
    })
    .await
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8_000_000)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

#[test]
fn with_the_environment_off_the_page_shows_the_operator_message_and_refuses_changes() {
    run_test(async {
        // The AI providers, defaults and switch are site-wide rows: one turn at them,
        // in this process and the other copy.
        AI_SETTINGS.hold().await;
        let app = app().await;
        let name = common::username("aisw_operator");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let id = common::user_id_of(app, &name).await;
        common::grant_via_role(app, id, &["configure ai", "access administration pages"]).await;
        let cookies = app.login(&name, "test-password-123").await;
        let before = SiteConfig::get(&app.db, "ai_switch").await.unwrap();

        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_string(response).await;
        assert!(
            html.contains("TROVATO_AI"),
            "the page names the operator setting: {html:.2000}"
        );
        assert!(
            html.contains("turned off where this site is deployed"),
            "the page says where it can be changed"
        );
        assert!(
            !html.contains("<form id=\"ai_switch_"),
            "no switch is offered while the operator has AI off"
        );

        // The page's own CSRF token, so only the operator setting can refuse.
        let marker = "name=\"csrf-token\" content=\"";
        let start = html.find(marker).expect("a CSRF meta tag") + marker.len();
        let token = &html[start..start + html[start..].find('"').unwrap()];
        for path in [
            "/admin/system/ai/off",
            "/admin/system/ai/off/confirm",
            "/admin/system/ai/on",
            "/admin/system/ai/feature/search/off",
            "/admin/system/ai/feature/search/on",
        ] {
            let response = app
                .request_with_cookies(
                    Request::post(path)
                        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                        .body(Body::from(format!(
                            "_token={}&reason=crafted",
                            urlencoding::encode(token)
                        )))
                        .unwrap(),
                    &cookies,
                )
                .await;
            assert_eq!(response.status(), StatusCode::CONFLICT, "{path}");
        }
        assert_eq!(
            SiteConfig::get(&app.db, "ai_switch").await.unwrap(),
            before,
            "a refused change writes nothing"
        );
    });
}
