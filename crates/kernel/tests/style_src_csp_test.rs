#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BL-68: `style-src` carries no `'unsafe-inline'`, so a browser ignores
//! every `style=` attribute and every `<style>` element without the
//! response's nonce (today, none: no response varies its CSS per request).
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

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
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

/// What a browser enforcing `style-src` with no `'unsafe-inline'` actually
/// drops: a `style=` attribute, and a `<style>` element with no `nonce=`
/// matching the response's own CSP (none of the pages here carry one, so any
/// `<style>` at all fails this).
fn assert_no_blocked_style(page: &str, html: &str) {
    assert!(
        !html.contains("style=\""),
        "{page}: carries a style= attribute a browser's CSP would ignore"
    );
    for (start, _) in html.match_indices("<style") {
        let tag_end = html[start..]
            .find('>')
            .map(|i| start + i)
            .unwrap_or(html.len());
        let tag = &html[start..tag_end];
        assert!(
            tag.contains("nonce=\""),
            "{page}: carries a <style> with no nonce, which this CSP blocks: {tag}"
        );
    }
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
        // The defect is the policy itself: a stock page that is clean is no
        // use if the header still lets a `style=` through.
        let csp = response
            .headers()
            .get("content-security-policy")
            .expect("the front page carries an enforcing policy")
            .to_str()
            .expect("the policy is ASCII")
            .to_string();
        let style_src = csp
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("style-src"))
            .expect("the policy has a style-src directive");
        assert!(!style_src.contains("'unsafe-inline'"), "{style_src}");
        assert!(!style_src.contains("unsafe-hashes"), "{style_src}");
        assert_no_blocked_style("/", &body_of(response).await);
    });
}

#[test]
fn the_login_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let response = get(app, "/user/login", "10.80.1.2").await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/login");
        assert_no_blocked_style("/user/login", &body_of(response).await);
    });
}

#[test]
fn the_recovery_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let response = get(app, "/user/recover", "10.80.1.3").await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/recover");
        assert_no_blocked_style("/user/recover", &body_of(response).await);
    });
}

#[test]
fn the_profile_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("style_csp_profile");
        let cookies = app
            .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let response = get_with(app, "/user/profile", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/profile");
        assert_no_blocked_style("/user/profile", &body_of(response).await);
    });
}

#[test]
fn the_sessions_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("style_csp_sessions");
        let cookies = app
            .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        // The session index is written on the request after login, so this
        // fetch both indexes the current session and is the one checked.
        let response = get_with(app, "/user/sessions", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/sessions");
        assert_no_blocked_style("/user/sessions", &body_of(response).await);
    });
}

#[test]
fn the_tokens_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("style_csp_tokens");
        let cookies = app
            .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let response = get_with(app, "/user/tokens", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/tokens");
        assert_no_blocked_style("/user/tokens", &body_of(response).await);
    });
}

#[test]
fn the_passkeys_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("style_csp_passkeys");
        let cookies = app
            .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let response = get_with(app, "/user/passkeys", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/passkeys");
        assert_no_blocked_style("/user/passkeys", &body_of(response).await);
    });
}

#[test]
fn an_item_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_items().await;
        let name = common::username("style_csp_item");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;

        let (id,): (Uuid,) =
            sqlx::query_as("SELECT id FROM item WHERE type = 'conference' LIMIT 1")
                .fetch_one(&app.db)
                .await
                .expect("a seeded conference item");

        let path = format!("/item/{id}");
        let response = get_with(app, &path, &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET {path}");
        assert_no_blocked_style(&path, &body_of(response).await);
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
            let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
                .bind(&cleanup_id)
                .execute(&pool)
                .await;
        });

        let path = format!("/gather/{query_id}");
        let response = get(app, &path, "10.80.1.9").await;
        assert_eq!(response.status(), StatusCode::OK, "GET {path}");
        assert_no_blocked_style(&path, &body_of(response).await);
    });
}

#[test]
fn the_admin_dashboard_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("style_csp_dash");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let response = get_with(app, "/admin", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET /admin");
        assert_no_blocked_style("/admin", &body_of(response).await);
    });
}

#[test]
fn the_ai_assistant_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        app.state
            .ai_assistant()
            .save_config(&trovato_kernel::services::ai_assistant::AssistantConfig::default())
            .await
            .expect("save a default assistant config");
        let name = common::username("style_csp_assist");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let response = get_with(app, "/admin/system/ai-assistant", &cookies).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "GET /admin/system/ai-assistant"
        );
        assert_no_blocked_style("/admin/system/ai-assistant", &body_of(response).await);
    });
}

#[test]
fn a_plugin_page_carries_no_blocked_style() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;
        let response = get(app, "/topics", "10.80.1.10").await;
        assert_eq!(response.status(), StatusCode::OK, "GET /topics");
        assert_no_blocked_style("/topics (trovato_categories)", &body_of(response).await);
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
        std::thread::spawn(move || handle.block_on(build_pb_app()))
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

        let name = common::username("style_csp_pb");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let path = format!("/item/{id}");
        let response = get_with(app, &path, &cookies).await;
        assert_eq!(response.status(), StatusCode::OK, "GET {path}");
        assert_no_blocked_style(&path, &body_of(response).await);
    });
}
