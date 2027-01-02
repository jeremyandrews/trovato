#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BL-68: `style-src` carries no `'unsafe-inline'`, so a browser ignores
//! every `style=` attribute and every `<style>` element without the
//! response's nonce (none today: no response varies its CSS per request).
//!
//! This renders the pages the stock templates and the stock JavaScript are
//! most likely to regress — the front page, login, account recovery,
//! profile, sessions, tokens, passkeys, an item page, a page-builder page
//! using every standard component, a gather listing, the admin dashboard,
//! the AI assistant page and a plugin's own page — and fails if any of them
//! carries a `style=` attribute or an un-nonced `<style>` element. A failure
//! here means a browser enforcing the policy would silently drop that
//! declaration: the page keeps rendering, just not as intended, with nothing
//! in a manual check more thorough than a glance to notice.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

#[path = "../src/style_src_scan.rs"]
mod style_src_scan;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::content::page_builder::ResolvedReferences;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

async fn body_of(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// What a browser enforcing the response's own `style-src` drops: a `style=`
/// attribute, and a `<style>` element whose `nonce` is not the one that
/// header authorizes. The default policy authorizes none, so any `<style>`
/// fails. Returns the body for further assertions.
async fn assert_no_blocked_style(page: &str, response: axum::response::Response) -> String {
    let csp = response
        .headers()
        .get("content-security-policy")
        .unwrap_or_else(|| panic!("{page}: no enforcing Content-Security-Policy header"))
        .to_str()
        .expect("the policy is ASCII")
        .to_string();
    let style_src = csp
        .split(';')
        .map(str::trim)
        .find(|d| d.starts_with("style-src"))
        .unwrap_or_else(|| panic!("{page}: the policy has no style-src directive"));
    assert!(
        !style_src.contains("'unsafe-inline'") && !style_src.contains("unsafe-hashes"),
        "{page}: {style_src}"
    );
    let nonce = style_src_scan::style_src_nonce(&csp);
    let html = body_of(response).await;
    let findings = style_src_scan::blocked_style(
        &html,
        &style_src_scan::NonceContext::LiveResponse(nonce.as_deref()),
    );
    assert!(
        findings.is_empty(),
        "{page}: a browser enforcing `{style_src}` drops: {findings:?}"
    );
    html
}

/// An account for one test, removed when the test ends.
async fn login(app: &TestApp, prefix: &str, admin: bool) -> String {
    let name = common::username(prefix);
    let email = format!("{name}@example.com");
    let cookies = if admin {
        app.create_and_login_admin(&name, "test-password-123", &email)
            .await
    } else {
        app.create_and_login_user(&name, "test-password-123", &email)
            .await
    };
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&name)
            .execute(&pool)
            .await;
    });
    cookies
}

async fn get(app: &TestApp, path: &str, ip: &str) -> axum::response::Response {
    app.request(
        Request::get(path)
            .header("x-forwarded-for", ip)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

async fn get_with(app: &TestApp, path: &str, cookies: &str) -> axum::response::Response {
    app.request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await
}

#[test]
fn the_front_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let response = get(app, "/", "10.80.1.1").await;
        assert_eq!(response.status(), StatusCode::OK, "GET /");
        assert_no_blocked_style("/", response).await;
    });
}

#[test]
fn the_login_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let response = get(app, "/user/login", "10.80.1.2").await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/login");
        assert_no_blocked_style("/user/login", response).await;
    });
}

#[test]
fn the_recovery_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let response = get(app, "/user/recover", "10.80.1.3").await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/recover");
        assert_no_blocked_style("/user/recover", response).await;
    });
}

#[test]
fn the_profile_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let cookies = login(app, "style_csp_profile", false).await;
        let response = get_with(app, "/user/profile", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/profile");
        assert_no_blocked_style("/user/profile", response).await;
    });
}

#[test]
fn the_sessions_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let cookies = login(app, "style_csp_sessions", false).await;
        // The session index is written on the request after login, so this
        // fetch both indexes the current session and is the one checked.
        let response = get_with(app, "/user/sessions", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/sessions");
        assert_no_blocked_style("/user/sessions", response).await;
    });
}

#[test]
fn the_tokens_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let cookies = login(app, "style_csp_tokens", false).await;
        let response = get_with(app, "/user/tokens", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/tokens");
        assert_no_blocked_style("/user/tokens", response).await;
    });
}

#[test]
fn the_passkeys_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let cookies = login(app, "style_csp_passkeys", false).await;
        let response = get_with(app, "/user/passkeys", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/passkeys");
        assert_no_blocked_style("/user/passkeys", response).await;
    });
}

#[test]
fn an_item_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_items().await;
        let cookies = login(app, "style_csp_item", true).await;

        let (id,): (Uuid,) =
            sqlx::query_as("SELECT id FROM item WHERE type = 'conference' LIMIT 1")
                .fetch_one(&app.db)
                .await
                .expect("a seeded conference item");

        let path = format!("/item/{id}");
        let response = get_with(app, &path, &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET {path}");
        assert_no_blocked_style(&path, response).await;
    });
}

#[test]
fn a_gather_listing_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_items().await;

        let query_id = "style_csp_conferences".to_string();
        let query: trovato_kernel::gather::types::GatherQuery =
            serde_json::from_value(serde_json::json!({
                "query_id": query_id,
                "label": "Style CSP test listing",
                "definition": {
                    "base_table": "item",
                    "item_type": "conference",
                    "filters": [],
                    "sorts": [{ "field": "title", "direction": "asc", "nulls": null }]
                },
                "display": { "format": "table", "items_per_page": 10, "routes": [] },
                "plugin": "core"
            }))
            .expect("gather deserializes");
        app.state
            .gather()
            .register_query(query)
            .await
            .expect("register gather");
        let pool = app.db.clone();
        let cleanup_id = query_id.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM site_gather_query WHERE query_id = $1")
                .bind(&cleanup_id)
                .execute(&pool)
                .await;
        });

        let path = format!("/gather/{query_id}");
        let response = get(app, &path, "10.80.1.9").await;
        assert_eq!(response.status(), StatusCode::OK, "GET {path}");
        assert_no_blocked_style(&path, response).await;
    });
}

#[test]
fn the_admin_dashboard_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let cookies = login(app, "style_csp_dash", true).await;
        let response = get_with(app, "/admin", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET /admin");
        assert_no_blocked_style("/admin", response).await;
    });
}

#[test]
fn the_ai_assistant_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let cookies = login(app, "style_csp_assist", true).await;
        let response = get_with(app, "/admin/system/ai-assistant", &cookies).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "GET /admin/system/ai-assistant"
        );
        assert_no_blocked_style("/admin/system/ai-assistant", response).await;
    });
}

#[test]
fn a_plugin_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;
        let response = get(app, "/topics", "10.80.1.10").await;
        assert_eq!(response.status(), StatusCode::OK, "GET /topics");
        assert_no_blocked_style("/topics (trovato_categories)", response).await;
    });
}

// =============================================================================
// A page-builder page using every standard component.
//
// Needs its own TestApp: `test_page_builder_components` (whose install
// creates the `pb_landing` content type with a page-builder field) must be
// enabled before `AppState` builds the component registry, the same
// constraint `page_builder_components_test.rs` works around.
// =============================================================================

const PB_PLUGIN: &str = "test_page_builder_components";
const PB_TYPE: &str = "pb_landing";

static PB_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn pb_app() -> &'static TestApp {
    PB_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &[PB_PLUGIN],
                build_pb_app(),
            ))
        })
        .join()
        .expect("page builder app init thread panicked")
    })
}

async fn build_pb_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::PgPool::connect(&database_url).await.expect("connect");
    trovato_kernel::plugin::status::install_plugin(&pool, PB_PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{PB_PLUGIN}': {e:#}"));
    sqlx::query("UPDATE plugin_status SET status = 1 WHERE name = $1")
        .bind(PB_PLUGIN)
        .execute(&pool)
        .await
        .expect("enable the fixture");
    let app = TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await;
    sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
        .bind(PB_PLUGIN)
        .execute(&pool)
        .await
        .expect("disable the fixture");
    pool.close().await;
    app.cleanup_content_type_on_exit(PB_TYPE);
    app
}

fn pb_fixture() -> serde_json::Value {
    let path = common::project_root()
        .join("crates/kernel/tests/fixtures/page_builder/standard-page-pre-registry.json");
    let raw =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&raw).expect("the fixture is valid JSON")
}

#[test]
fn a_page_builder_page_using_every_standard_component_carries_no_blocked_style() {
    run_test(async {
        let app = pb_app();
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
        let page = pb_fixture();

        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: PB_TYPE.to_string(),
                    title: format!("Style CSP landing {}", Uuid::now_v7()),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({ "field_layout": page })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("style-src CSP test".to_string()),
                },
                &admin,
            )
            .await
            .expect("the standard-components page saves");
        let id = item.id;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });

        let cookies = login(app, "style_csp_pb", true).await;
        let path = format!("/item/{id}");
        let response = get_with(app, &path, &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET {path}");
        let html = assert_no_blocked_style(&path, response).await;

        // The components really rendered: the item page carries the HTML the
        // committed snapshot holds, so suppressing any component fails here.
        let rendered = app
            .state
            .theme()
            .render_page_builder_content(&page, &ResolvedReferences::default(), false)
            .expect("render");
        let expected = std::fs::read_to_string(
            common::project_root()
                .join("crates/kernel/tests/fixtures/page_builder/standard-page-pre-registry.html"),
        )
        .expect("the snapshot");
        assert_eq!(rendered.html, expected, "the snapshot is the page's render");
        // With the anchors every item page gives its headings (BG46b).
        let (anchored, _) = trovato_kernel::content::headings::anchor_headings(&rendered.html);
        assert!(
            html.contains(&anchored),
            "{path}: the item page omits a component"
        );
    });
}
