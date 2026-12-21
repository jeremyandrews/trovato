#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The AI Assistant, driven through the real router (0.102).
//!
//! Everything here runs against the **real** `plugins/test_assistant_scope`
//! wasm, the real tap dispatcher and a real Postgres. The model is the one thing
//! that is not real: a scripted provider
//! ([`trovato_kernel::services::ai_tools::scripted_provider`]) stands in for it,
//! written straight into `site_config.ai_providers`, so a test can say "now the
//! model calls `read_widget`, then answers with text" and watch what the kernel
//! does about it.
//!
//! The provider's `base_url` is a loopback address, which both the admin form
//! and the send path refuse as SSRF prevention. The scripted provider allows its
//! own exact URL through the send path's test seam
//! (`allow_loopback_provider_for_tests`), so writing the config row directly
//! reaches the same code a real provider would; any other loopback URL is still
//! refused, which `the_tools_path_refuses_a_private_ip_literal_base_url` pins.
//!
//! `test_assistant_scope` is `default_enabled = false`, so this file installs it
//! and builds its **own** `TestApp`: `AppState` resolves the enabled plugin set,
//! and therefore the assistant scope registry, at construction.
//!
//! Requires Postgres + Redis and the fixture `.wasm` built into
//! `plugins/test_assistant_scope/`.

mod common;

use common::TestApp;

const PLUGIN: &str = "test_assistant_scope";
const SCOPE: &str = "test_widget";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("assistant fixture app init thread panicked")
    })
}

async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();

    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("failed to connect for fixture setup");
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
    pool.close().await;

    // Integration tests run with the crate directory as CWD, so `Config`'s
    // default `./plugins` resolves to nothing.
    TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await
}

// =============================================================================
// The registry, built at boot from the real plugin
// =============================================================================

#[test]
fn the_valid_scope_is_registered_and_carries_its_tools() {
    common::run_test(async {
        let app = app();
        let registry = app.state.assistant_scopes();

        let registered = registry
            .get(SCOPE)
            .expect("the fixture's valid scope must be registered");
        assert_eq!(registered.plugin, PLUGIN);
        assert_eq!(registered.scope.label, "Test widget");
        assert_eq!(registered.scope.permission, "configure test widget");
        assert_eq!(registered.scope.suggestions.len(), 2);
        assert!(registered.offers("test_assistant_scope_read_widget"));
        assert!(registered.offers("test_assistant_scope_set_widget_color"));
        assert!(registered.offers("test_assistant_scope_fail_loudly"));
        assert!(!registered.offers("test_assistant_scope_no_such_tool"));
    });
}

#[test]
fn the_invalid_scope_is_dropped_and_the_rejection_names_the_reason() {
    common::run_test(async {
        let app = app();
        let registry = app.state.assistant_scopes();

        // One bad declaration must not take the good one with it, and must not
        // stop the site booting — which it demonstrably did not, since this app
        // exists.
        assert!(
            registry.get("broken_widget").is_none(),
            "a scope naming a tool no plugin registered must be dropped"
        );

        let rejection = registry
            .rejections()
            .iter()
            .find(|r| r.scope == "broken_widget")
            .expect("the drop must be recorded, not silent");
        assert_eq!(rejection.plugin, PLUGIN);
        assert!(
            rejection
                .reason
                .contains("test_assistant_scope_no_such_tool"),
            "the reason must name the offending tool: {}",
            rejection.reason
        );
    });
}

// =============================================================================
// Fixtures
// =============================================================================

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use trovato_kernel::models::SiteConfig;
use trovato_kernel::services::ai_assistant::AssistantConfig;
use trovato_kernel::services::ai_tools::scripted_provider::{Recorder, Scripted, start};
use uuid::Uuid;

/// The scope permission the fixture declares.
const PERM: &str = "configure test widget";
/// The item-kind scope the fixture declares beside the string-kind one.
const ITEM_SCOPE: &str = "test_conference";

/// One site config, one assistant config, one `ai_defaults` row: every test in
/// this file writes all three, so they take turns.
///
/// A per-test provider port cannot be reconciled with a single site-wide
/// `ai_defaults` key any other way, and a test that read another test's
/// provider would consume its scripted responses. The turn is held across
/// processes, and shared by every test file that changes the AI settings
/// (`SiteLock` "ai_settings").
static SITE_LOCK: common::SiteLock = common::SiteLock::new("ai_settings");

/// Point the site at a fresh scripted provider and return its recorder.
///
/// The `base_url` is a loopback address, which the admin form refuses as SSRF
/// prevention; the scripted provider allows its exact URL past the send path's
/// own check. Writing the config row directly is therefore the seam that lets a
/// test drive the real outbound path.
async fn use_provider(app: &TestApp, protocol: &str) -> Recorder {
    let (base_url, recorder) = start().await;
    let providers = serde_json::json!([{
        "id": "scripted",
        "label": "Scripted",
        "protocol": protocol,
        "base_url": base_url,
        "api_key_env": "",
        "models": [{"operation": "chat", "model": "test-model"}],
        "rate_limit_rpm": 0,
        "enabled": true,
    }]);
    SiteConfig::set(&app.db, "ai_providers", providers)
        .await
        .expect("write ai_providers");
    SiteConfig::set(
        &app.db,
        "ai_defaults",
        serde_json::json!({"chat": "scripted"}),
    )
    .await
    .expect("write ai_defaults");
    recorder
}

/// The assistant configuration every test starts from: on, with generous limits.
fn base_config() -> AssistantConfig {
    AssistantConfig {
        enabled: true,
        rate_limit_per_hour: 0,
        ..AssistantConfig::default()
    }
}

async fn set_config(app: &TestApp, config: AssistantConfig) {
    app.state
        .ai_assistant()
        .save_config(&config)
        .await
        .expect("save assistant config");
}

/// A completion that only speaks.
fn says(text: &str) -> Scripted {
    Scripted::ok(serde_json::json!({
        "model": "test-model",
        "choices": [{
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14}
    }))
}

/// A completion that calls one tool.
fn calls(call_id: &str, tool: &str, arguments: &str) -> Scripted {
    Scripted::ok(serde_json::json!({
        "model": "test-model",
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": call_id,
                    "type": "function",
                    "function": {"name": tool, "arguments": arguments}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 5, "total_tokens": 25}
    }))
}

/// A completion that costs a lot, for the token-cap test.
fn says_expensively(text: &str, total: u32) -> Scripted {
    Scripted::ok(serde_json::json!({
        "model": "test-model",
        "choices": [{
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": total / 2, "completion_tokens": total / 2, "total_tokens": total}
    }))
}

/// The Anthropic shape of a text answer.
fn anthropic_says(text: &str) -> Scripted {
    Scripted::ok(serde_json::json!({
        "model": "test-model",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": 4}
    }))
}

/// The Anthropic shape of a tool call.
fn anthropic_calls(id: &str, tool: &str, input: serde_json::Value) -> Scripted {
    Scripted::ok(serde_json::json!({
        "model": "test-model",
        "content": [{"type": "tool_use", "id": id, "name": tool, "input": input}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 20, "output_tokens": 5}
    }))
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8_000_000)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn body_json(response: axum::response::Response) -> serde_json::Value {
    serde_json::from_str(&body_string(response).await).unwrap_or(serde_json::Value::Null)
}

/// A fresh CSRF token for a session. Tokens are single use, so every
/// state-changing request in these tests takes a new one.
async fn csrf_token(app: &TestApp, cookies: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get("/user/login").body(Body::empty()).unwrap(),
            cookies,
        )
        .await;
    let html = body_string(response).await;
    for needle in ["name=\"csrf_token\"", "name=\"_token\"", "name=\"token\""] {
        if let Some(pos) = html.find(needle)
            && let Some(rel) = html[pos..].find("value=\"")
        {
            let start = pos + rel + 7;
            let end = html[start..].find('"').map(|p| start + p).unwrap_or(start);
            if end > start {
                return html[start..end].to_string();
            }
        }
    }
    panic!("no CSRF token in the login page");
}

/// The `_token` and `_form_build_id` of the pipeline form `form_id` on the
/// page at `path`, url-encoded: what a browser posts back with that form.
async fn form_fields_on(app: &TestApp, cookies: &str, path: &str, form_id: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {path}");
    common::form_fields(&body_string(response).await, form_id)
}

async fn user_id_of(app: &TestApp, username: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(username)
        .fetch_one(&app.db)
        .await
        .expect("find the test user")
}

/// Grant one permission to one user, through a role of one.
async fn grant(app: &TestApp, user: Uuid, permission: &str) {
    let role = format!("assistant_role_{user}");
    let role_id = common::create_test_role(app, &role).await;
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
    )
    .bind(role_id)
    .bind(permission)
    .execute(&app.db)
    .await
    .expect("grant the permission");
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(user)
        .bind(role_id)
        .execute(&app.db)
        .await
        .expect("assign the role");
    app.state.permissions().invalidate_user(user);
}

/// A per-run suffix for every scope id these tests open.
///
/// The database outlives the test process: without this, a second `cargo test`
/// would find the first run's open conversation still there and append to its
/// transcript, and every "the transcript now has exactly these entries"
/// assertion would fail on the second run and pass on the first. That is the
/// worst kind of test.
static RUN: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| Uuid::now_v7().simple().to_string());

/// The scope id for a widget in this run.
fn widget_id(name: &str) -> String {
    format!("{name}-{}", *RUN)
}

/// An administrator who also literally holds the scope's permission.
///
/// A site that delegates this scope to a role grants the permission for real,
/// and that is what this builds. Since BL-33 an administrator no longer *needs*
/// the grant — `current_user_has_permission` answers the effective permission,
/// so the column alone is enough — which
/// [`an_administrator_alone_passes_the_plugins_own_check`] pins separately.
/// Holding both is still the ordinary case and is what most tests here want.
async fn admin_who_may_configure(app: &TestApp, name: &str) -> String {
    let cookies = app
        .create_and_login_admin(name, "Password123!", &format!("{name}@test.local"))
        .await;
    let user = user_id_of(app, name).await;
    grant(app, user, PERM).await;
    cookies
}

/// Open the fixture's string-kind scope and return `(cookies, conversation_id)`.
async fn open_conversation(app: &TestApp, cookies: &str, widget: &str) -> Uuid {
    let widget = widget_id(widget);
    let response = app
        .request_with_cookies(
            Request::get(format!("/ai/assistant/{SCOPE}/{widget}"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "the page must render");
    let html = body_string(response).await;
    let marker = "data-conversation-id=\"";
    let pos = html.find(marker).unwrap_or_else(|| {
        panic!(
            "no conversation id in the page: {}",
            &html[..html.len().min(400)]
        )
    });
    let start = pos + marker.len();
    let end = html[start..]
        .find('"')
        .map(|p| start + p)
        .expect("closed attribute");
    Uuid::parse_str(&html[start..end]).expect("a uuid")
}

/// Send one message and return the raw SSE body.
async fn send_message(app: &TestApp, cookies: &str, conversation: Uuid, message: &str) -> String {
    let token = csrf_token(app, cookies).await;
    let response = app
        .request_with_cookies(
            Request::post(format!("/api/v1/assistant/{conversation}/message"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-CSRF-Token", token)
                .body(Body::from(
                    serde_json::json!({"message": message}).to_string(),
                ))
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "sending a message should stream, not fail"
    );
    body_string(response).await
}

/// The `type` of every SSE event in a body, in order.
fn event_types(sse: &str) -> Vec<String> {
    sse_events(sse)
        .into_iter()
        .filter_map(|value| value["type"].as_str().map(str::to_string))
        .collect()
}

/// Every SSE event in a body, parsed.
fn sse_events(sse: &str) -> Vec<serde_json::Value> {
    sse.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|payload| serde_json::from_str(payload.trim()).ok())
        .collect()
}

/// The transcript entries of a conversation, straight from the row.
async fn transcript(app: &TestApp, conversation: Uuid) -> Vec<serde_json::Value> {
    let value: serde_json::Value =
        sqlx::query_scalar("SELECT transcript FROM ai_conversation WHERE id = $1")
            .bind(conversation)
            .fetch_one(&app.db)
            .await
            .expect("load the transcript");
    value.as_array().cloned().unwrap_or_default()
}

/// The `kind` of every transcript entry, in order.
async fn transcript_kinds(app: &TestApp, conversation: Uuid) -> Vec<String> {
    transcript(app, conversation)
        .await
        .into_iter()
        .filter_map(|entry| entry["kind"].as_str().map(str::to_string))
        .collect()
}

/// The key the `variables` host interface namespaces the widget's colour under.
const COLOR_KEY: &str = "plugin.test_assistant_scope.color";

/// The fixture plugin's widget colour, which its write tool sets.
async fn widget_color(app: &TestApp) -> Option<String> {
    SiteConfig::get(&app.db, COLOR_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|value| value.as_str().map(str::to_string))
}

/// Clear the widget colour so a test starts from a known state.
async fn clear_widget_color(app: &TestApp) {
    sqlx::query("DELETE FROM site_config WHERE key = $1")
        .bind(COLOR_KEY)
        .execute(&app.db)
        .await
        .ok();
}

// =============================================================================
// The page
// =============================================================================

#[test]
fn an_anonymous_visitor_is_sent_to_the_login_form() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;

        let response = app
            .request(
                Request::get(format!("/ai/assistant/{SCOPE}/w1"))
                    .header(header::ACCEPT, "text/html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        // The access-denied page with the login form, which returns here.
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response.headers().get(header::LOCATION).is_none());
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        let page = String::from_utf8_lossy(&bytes).replace("&#x2F;", "/");
        assert!(page.contains(r#"action="/user/login""#), "{page}");
        assert!(
            page.contains(&format!(
                r#"name="destination" value="/ai/assistant/{SCOPE}/w1""#
            )),
            "the form returns to the assistant: {page}"
        );
    });
}

#[test]
fn a_user_without_the_permission_is_refused_and_an_admin_is_not() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;

        let reader = common::owned_login(app, "asst_reader", false).await.1;
        let response = app
            .request_with_cookies(
                Request::get(format!("/ai/assistant/{SCOPE}/w1"))
                    .body(Body::empty())
                    .unwrap(),
                &reader,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "use ai, use ai assistant and the scope's own permission are all required"
        );

        let admin = common::owned_login(app, "asst_admin_page", true).await.1;
        let response = app
            .request_with_cookies(
                Request::get(format!("/ai/assistant/{SCOPE}/w1"))
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_string(response).await;
        assert!(
            html.contains("Widget w1"),
            "the plugin's title: {html:.400}"
        );
        assert!(
            html.contains("What colour is the widget?"),
            "the scope's suggestions must be offered"
        );
        assert!(html.contains("data-conversation-id="));
    });
}

#[test]
fn a_reader_granted_all_three_permissions_gets_in() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;

        let (name, cookies) = common::owned_login(app, "asst_permitted", false).await;
        let user = user_id_of(app, &name).await;
        for permission in ["use ai", "use ai assistant", PERM] {
            grant(app, user, permission).await;
        }

        let response = app
            .request_with_cookies(
                Request::get(format!("/ai/assistant/{SCOPE}/w-permitted"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    });
}

#[test]
fn an_unknown_scope_a_stray_id_and_a_disabled_assistant_are_all_404() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let admin = common::owned_login(app, "asst_404", true).await.1;

        let response = app
            .request_with_cookies(
                Request::get("/ai/assistant/no_such_scope")
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // The invalid scope was dropped at boot, so its URL is a 404 too.
        let response = app
            .request_with_cookies(
                Request::get("/ai/assistant/broken_widget/x")
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // An id on an item-kind scope that names no real item.
        let response = app
            .request_with_cookies(
                Request::get(format!("/ai/assistant/{ITEM_SCOPE}/not-a-uuid"))
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // The assistant switched off serves nothing, so a site that turns it off
        // leaves no live conversation URLs behind.
        set_config(
            app,
            AssistantConfig {
                enabled: false,
                ..base_config()
            },
        )
        .await;
        let response = app
            .request_with_cookies(
                Request::get(format!("/ai/assistant/{SCOPE}/w1"))
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "a disabled assistant is a 404, pinned here so it cannot drift to 503"
        );
    });
}

#[test]
fn a_scope_id_on_a_site_wide_scope_is_a_404() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let admin = common::owned_login(app, "asst_noneid", true).await.1;

        // The fixture's scopes are String- and Item-kind, so this asserts the
        // rule through the registry rather than through a None-kind fixture: a
        // String scope refuses an empty id, and an Item scope refuses a
        // non-uuid, which is the same validate_scope_id path.
        let response = app
            .request_with_cookies(
                Request::get(format!("/ai/assistant/{SCOPE}/{}", "x".repeat(200)))
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "an over-long scope_id is not something this scope configures"
        );
    });
}

#[test]
fn opening_the_same_scope_twice_returns_the_same_conversation() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let (account, admin) = common::owned_login(app, "asst_twice", true).await;

        let first = open_conversation(app, &admin, "w-twice").await;
        let second = open_conversation(app, &admin, "w-twice").await;
        assert_eq!(
            first, second,
            "reopening must find the conversation, not start another"
        );

        // And the partial unique index is what makes that true rather than the
        // lookup happening to run first.
        let user = user_id_of(app, &account).await;
        let open_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ai_conversation \
             WHERE user_id = $1 AND scope = $2 AND scope_id = $3 AND status = 'open'",
        )
        .bind(user)
        .bind(SCOPE)
        .bind(widget_id("w-twice"))
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(open_rows, 1);

        let duplicate = sqlx::query(
            "INSERT INTO ai_conversation \
             (id, user_id, plugin, scope, scope_id, title, status, snapshot, created, changed) \
             VALUES ($1, $2, 'p', $3, $4, 't', 'open', '', 0, 0)",
        )
        .bind(Uuid::now_v7())
        .bind(user)
        .bind(SCOPE)
        .bind(widget_id("w-twice"))
        .execute(&app.db)
        .await;
        assert!(
            duplicate.is_err(),
            "ai_conversation_open_uq must refuse a second open conversation"
        );
    });
}

// =============================================================================
// Sending a message
// =============================================================================

#[test]
fn a_message_needs_a_csrf_header_and_a_sane_length() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        use_provider(app, "open_ai_compatible").await;
        let admin = common::owned_login(app, "asst_guards", true).await.1;
        let conversation = open_conversation(app, &admin, "w-guards").await;

        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/assistant/{conversation}/message"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"message":"hello"}"#))
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "no CSRF header");

        let token = csrf_token(app, &admin).await;
        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/assistant/{conversation}/message"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("X-CSRF-Token", token)
                    .body(Body::from(
                        serde_json::json!({"message": "x".repeat(5000)}).to_string(),
                    ))
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "over 4096 chars"
        );
    });
}

#[test]
fn a_read_only_conversation_refuses_a_message() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let admin = common::owned_login(app, "asst_ro", true).await.1;
        let conversation = open_conversation(app, &admin, "w-readonly").await;

        // Age it past the site's lifetime rather than closing it: a closed
        // conversation would 404 through a different branch.
        sqlx::query("UPDATE ai_conversation SET created = $2 WHERE id = $1")
            .bind(conversation)
            .bind(0_i64)
            .execute(&app.db)
            .await
            .unwrap();

        let token = csrf_token(app, &admin).await;
        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/assistant/{conversation}/message"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("X-CSRF-Token", token)
                    .body(Body::from(r#"{"message":"hello"}"#))
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
    });
}

#[test]
fn a_text_only_turn_lands_in_the_transcript_and_the_usage_log() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        // The widget colour is one site-wide variable every test in this file
        // shares, and the snapshot asserted below names it. Clearing it here is
        // what makes this test say the same thing whatever ran before it.
        clear_widget_color(app).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(says("The widget is unset."));

        let admin = admin_who_may_configure(app, "asst_text").await;
        let user = user_id_of(app, "asst_text").await;
        let before: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ai_usage_log WHERE user_id = $1 AND plugin_name = 'kernel_assistant'",
        )
        .bind(user)
        .fetch_one(&app.db)
        .await
        .unwrap();

        let conversation = open_conversation(app, &admin, "w-text").await;
        let sse = send_message(app, &admin, conversation, "what colour is it?").await;

        assert_eq!(
            event_types(&sse),
            vec!["turn_start", "assistant", "done"],
            "the stream says start, answer, done, in that order: {sse}"
        );
        assert_eq!(
            transcript_kinds(app, conversation).await,
            vec!["user", "assistant"]
        );

        let after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ai_usage_log WHERE user_id = $1 AND plugin_name = 'kernel_assistant'",
        )
        .bind(user)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(after, before + 1, "one model call, one usage row");

        // The row carries the tokens the provider reported (B89): the send
        // path records them, not the assistant.
        let (operation, prompt, completion, total, model): (String, i32, i32, i32, String) =
            sqlx::query_as(
                "SELECT operation, prompt_tokens, completion_tokens, total_tokens, model \
                 FROM ai_usage_log WHERE user_id = $1 AND plugin_name = 'kernel_assistant' \
                 ORDER BY created DESC LIMIT 1",
            )
            .bind(user)
            .fetch_one(&app.db)
            .await
            .unwrap();
        println!(
            "\nai_usage_log, AI Assistant turn:\nkernel_assistant  {operation}  {user}  \
             prompt {prompt}  completion {completion}  total {total}  {model}"
        );
        assert_eq!(
            (operation.as_str(), prompt, completion, total),
            ("Chat", 10, 4, 14)
        );

        // The system message carried the plugin's snapshot, which is the whole
        // reason tap_assistant_context exists.
        let sent = &recorder.requests()[0];
        let system = sent["messages"][0]["content"].as_str().unwrap_or_default();
        assert!(
            system.contains(&format!("Widget {} has color unset.", widget_id("w-text"))),
            "{system}"
        );
        assert!(system.contains("You configure a test widget."), "{system}");
    });
}

#[test]
fn a_read_tool_runs_and_its_result_reaches_the_next_request() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(calls("c1", "test_assistant_scope_read_widget", "{}"));
        recorder.push(says("It is unset."));

        let admin = admin_who_may_configure(app, "asst_read").await;
        let conversation = open_conversation(app, &admin, "w-read").await;
        let sse = send_message(app, &admin, conversation, "what colour is it?").await;

        assert_eq!(
            event_types(&sse),
            vec![
                "turn_start",
                "tool_call",
                "tool_result",
                "assistant",
                "done"
            ],
            "{sse}"
        );
        assert_eq!(
            transcript_kinds(app, conversation).await,
            vec!["user", "tool_call", "tool_result", "assistant"]
        );

        // The second request carried the tool's answer back to the model.
        let requests = recorder.requests();
        assert_eq!(requests.len(), 2, "one call, one follow-up");
        let messages = requests[1]["messages"].as_array().unwrap();
        let tool_message = messages
            .iter()
            .find(|m| m["role"] == "tool")
            .expect("the tool result must be on the wire");
        assert!(
            tool_message["content"]
                .as_str()
                .unwrap_or_default()
                .contains("\"color\""),
            "{tool_message}"
        );
    });
}

/// BL-33, the defect's own worked example, through the real host function.
///
/// The kernel let an administrator open any scope, and then the plugin's belt
/// — `host::current_user_has_permission(PERM)` — refused every tool inside it,
/// because the host function answered from the context's permission list
/// literally and the context builder had replaced an administrator's real
/// permissions with an `administer site` marker. An administrator could open a
/// plugin's conversation and have every tool tell them no.
///
/// This administrator holds **no** role granting `PERM`. The column is the only
/// thing they have, and it has to be enough.
#[test]
fn an_administrator_alone_passes_the_plugins_own_check() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(calls("c1", "test_assistant_scope_read_widget", "{}"));
        recorder.push(says("It is unset."));

        let name = "asst_plain_admin";
        let admin = app
            .create_and_login_admin(name, "Password123!", &format!("{name}@test.local"))
            .await;

        let conversation = open_conversation(app, &admin, "w-plainadmin").await;
        let sse = send_message(app, &admin, conversation, "what colour is it?").await;

        let results: Vec<serde_json::Value> = sse_events(&sse)
            .into_iter()
            .filter(|event| event["type"] == "tool_result")
            .collect();
        assert_eq!(results.len(), 1, "one tool call was scripted: {sse}");
        assert_eq!(
            results[0]["ok"], true,
            "the plugin's own permission check must pass for an administrator \
             holding no role that grants `{PERM}`: {:?}",
            results[0]
        );
    });
}

#[test]
fn a_write_tool_proposes_and_changes_nothing() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(calls(
            "c1",
            "test_assistant_scope_set_widget_color",
            r#"{"color":"teal"}"#,
        ));
        recorder.push(says("I have proposed setting it to teal."));

        let admin = admin_who_may_configure(app, "asst_write").await;
        let conversation = open_conversation(app, &admin, "w-write").await;
        let sse = send_message(app, &admin, conversation, "make it teal").await;

        assert_eq!(
            event_types(&sse),
            vec!["turn_start", "proposal", "assistant", "done"],
            "{sse}"
        );

        let proposals: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT state, summary, tool FROM tool_proposal WHERE conversation_id = $1",
        )
        .bind(conversation)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(proposals.len(), 1);
        assert_eq!(proposals[0].0, "proposed");
        assert_eq!(
            proposals[0].1, "Set widget color to teal",
            "the plugin's Describe summary is what the person reads"
        );

        // The whole safety posture, asserted: the model asked, and nothing moved.
        assert_eq!(widget_color(app).await, None);

        // The model was told it is waiting, so it does not ask again.
        let requests = recorder.requests();
        let messages = requests[1]["messages"].as_array().unwrap();
        let tool_message = messages.iter().find(|m| m["role"] == "tool").unwrap();
        let content = tool_message["content"].as_str().unwrap_or_default();
        assert!(content.contains("\"status\":\"proposed\""), "{content}");
        assert!(content.contains("Do not call this tool again"), "{content}");

        assert!(
            transcript_kinds(app, conversation)
                .await
                .contains(&"proposal".to_string())
        );
    });
}

#[test]
fn applying_a_proposal_is_what_makes_the_change() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(calls(
            "c1",
            "test_assistant_scope_set_widget_color",
            r#"{"color":"teal"}"#,
        ));
        recorder.push(says("Proposed."));

        let admin = admin_who_may_configure(app, "asst_apply").await;
        let conversation = open_conversation(app, &admin, "w-apply").await;
        send_message(app, &admin, conversation, "make it teal").await;

        let proposal: Uuid =
            sqlx::query_scalar("SELECT id FROM tool_proposal WHERE conversation_id = $1")
                .bind(conversation)
                .fetch_one(&app.db)
                .await
                .unwrap();

        let token = csrf_token(app, &admin).await;
        let response = app
            .request_with_cookies(
                Request::post(format!(
                    "/api/v1/assistant/{conversation}/proposals/{proposal}/apply"
                ))
                .header("X-CSRF-Token", token)
                .body(Body::empty())
                .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["proposal"]["state"], "applied");

        assert_eq!(widget_color(app).await.as_deref(), Some("teal"));

        let entries = transcript(app, conversation).await;
        let note = entries
            .iter()
            .rev()
            .find(|entry| entry["kind"] == "note")
            .expect("an Applied note");
        assert!(
            note["text"]
                .as_str()
                .unwrap()
                .starts_with("Applied: Set widget color to teal."),
            "{note}"
        );

        // A second apply finds the row already moved and says so rather than
        // running the write twice.
        let token = csrf_token(app, &admin).await;
        let response = app
            .request_with_cookies(
                Request::post(format!(
                    "/api/v1/assistant/{conversation}/proposals/{proposal}/apply"
                ))
                .header("X-CSRF-Token", token)
                .body(Body::empty())
                .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
    });
}

#[test]
fn the_no_javascript_paths_redirect_and_discard_executes_nothing() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(calls(
            "c1",
            "test_assistant_scope_set_widget_color",
            r#"{"color":"crimson"}"#,
        ));
        recorder.push(says("Proposed."));

        let admin = admin_who_may_configure(app, "asst_form").await;
        let conversation = open_conversation(app, &admin, "w-form").await;
        send_message(app, &admin, conversation, "make it crimson").await;

        let proposal: Uuid =
            sqlx::query_scalar("SELECT id FROM tool_proposal WHERE conversation_id = $1")
                .bind(conversation)
                .fetch_one(&app.db)
                .await
                .unwrap();

        // The form path: the page's proposal form, its `_token` field and saved
        // state, because a plain <form> cannot set a header. Discard, so
        // nothing is executed.
        let page = format!("/ai/assistant/{SCOPE}/{}", widget_id("w-form"));
        let fields = form_fields_on(app, &admin, &page, "assistant_proposal_form").await;
        let response = app
            .request_with_cookies(
                Request::post(format!(
                    "/api/v1/assistant/{conversation}/proposals/{proposal}/discard"
                ))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(fields))
                .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some(format!("/ai/assistant/{SCOPE}/{}", widget_id("w-form")).as_str())
        );

        let status: String = sqlx::query_scalar("SELECT state FROM tool_proposal WHERE id = $1")
            .bind(proposal)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(status, "rejected");
        assert_eq!(widget_color(app).await, None, "discard executes nothing");
    });
}

#[test]
fn somebody_elses_proposal_is_a_404() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(calls(
            "c1",
            "test_assistant_scope_set_widget_color",
            r#"{"color":"amber"}"#,
        ));
        recorder.push(says("Proposed."));

        let owner = admin_who_may_configure(app, "asst_owner").await;
        let conversation = open_conversation(app, &owner, "w-owner").await;
        send_message(app, &owner, conversation, "make it amber").await;
        let proposal: Uuid =
            sqlx::query_scalar("SELECT id FROM tool_proposal WHERE conversation_id = $1")
                .bind(conversation)
                .fetch_one(&app.db)
                .await
                .unwrap();

        // Another administrator, who has every permission the site grants and
        // still cannot touch somebody else's working notes.
        let stranger = common::owned_login(app, "asst_stranger", true).await.1;
        let token = csrf_token(app, &stranger).await;
        let response = app
            .request_with_cookies(
                Request::post(format!(
                    "/api/v1/assistant/{conversation}/proposals/{proposal}/apply"
                ))
                .header("X-CSRF-Token", token)
                .body(Body::empty())
                .unwrap(),
                &stranger,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(widget_color(app).await, None);
    });
}

#[test]
fn a_bad_call_becomes_a_failed_result_and_the_loop_carries_on() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        // Three ways to get it wrong, then an answer.
        recorder.push(calls("c1", "no_such_tool", "{}"));
        recorder.push(calls(
            "c2",
            "test_assistant_scope_set_widget_color",
            "{not json",
        ));
        recorder.push(calls("c3", "test_assistant_scope_fail_loudly", "{}"));
        recorder.push(says("Sorry about that."));

        let admin = admin_who_may_configure(app, "asst_bad").await;
        let conversation = open_conversation(app, &admin, "w-bad").await;
        let sse = send_message(app, &admin, conversation, "go").await;

        let results: Vec<serde_json::Value> = sse_events(&sse)
            .into_iter()
            .filter(|event| event["type"] == "tool_result")
            .collect();
        assert_eq!(results.len(), 3, "{sse}");
        for result in &results {
            assert_eq!(result["ok"], false, "{result}");
        }
        assert!(
            results[0]["summary"]
                .as_str()
                .unwrap()
                .contains("no such tool"),
            "{:?}",
            results[0]
        );
        assert!(
            results[1]["summary"].as_str().unwrap().contains("color"),
            "a malformed arguments string fails the required-key check: {:?}",
            results[1]
        );
        assert_eq!(
            results[2]["summary"].as_str().unwrap(),
            "as requested",
            "a tool that says no reaches the model as its own message"
        );

        // And the turn still finished with the model's answer.
        assert!(
            event_types(&sse).contains(&"assistant".to_string()),
            "{sse}"
        );
        assert_eq!(recorder.request_count(), 4);
    });
}

#[test]
fn the_tool_call_limit_stops_the_loop_and_says_so() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(
            app,
            AssistantConfig {
                max_tool_calls_per_message: 2,
                ..base_config()
            },
        )
        .await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        // The model never stops asking.
        for i in 0..6 {
            recorder.push(calls(
                &format!("c{i}"),
                "test_assistant_scope_read_widget",
                "{}",
            ));
        }

        let admin = common::owned_login(app, "asst_limit", true).await.1;
        let conversation = open_conversation(app, &admin, "w-limit").await;
        let sse = send_message(app, &admin, conversation, "keep looking").await;

        let executed = event_types(&sse)
            .iter()
            .filter(|kind| *kind == "tool_call")
            .count();
        assert_eq!(executed, 2, "exactly the configured number ran: {sse}");

        let note = sse_events(&sse)
            .into_iter()
            .find(|event| event["type"] == "note")
            .expect("the limit must be announced");
        assert!(
            note["text"].as_str().unwrap().contains("Tool call limit"),
            "{note}"
        );
    });
}

#[test]
fn history_bounding_drops_old_exchanges_and_says_it_did() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(
            app,
            AssistantConfig {
                max_history_exchanges: 1,
                ..base_config()
            },
        )
        .await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        for answer in ["one", "two", "three"] {
            recorder.push(says(answer));
        }

        let admin = common::owned_login(app, "asst_hist", true).await.1;
        let conversation = open_conversation(app, &admin, "w-hist").await;
        for message in ["first", "second", "third"] {
            send_message(app, &admin, conversation, message).await;
        }

        let requests = recorder.requests();
        let messages = requests[2]["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(
            messages[1]["content"].as_str().unwrap(),
            "[Trovato] Earlier parts of this conversation were dropped to save space. \
             The context block above is current."
        );
        // System, the notice, and the one surviving exchange plus the new message.
        let texts: Vec<&str> = messages
            .iter()
            .filter_map(|m| m["content"].as_str())
            .collect();
        assert!(texts.contains(&"third"), "{texts:?}");
        assert!(
            !texts.contains(&"first"),
            "the oldest exchange is gone: {texts:?}"
        );
    });
}

#[test]
fn starting_over_closes_the_old_conversation_and_takes_a_fresh_snapshot() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(calls(
            "c1",
            "test_assistant_scope_set_widget_color",
            r#"{"color":"olive"}"#,
        ));
        recorder.push(says("Proposed."));

        let admin = admin_who_may_configure(app, "asst_reset").await;
        let conversation = open_conversation(app, &admin, "w-reset").await;
        send_message(app, &admin, conversation, "make it olive").await;

        // Change the world between, so a copied snapshot would be visibly wrong.
        SiteConfig::set(&app.db, COLOR_KEY, serde_json::json!("chartreuse"))
            .await
            .unwrap();

        let token = csrf_token(app, &admin).await;
        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/assistant/{conversation}/reset"))
                    .header("X-CSRF-Token", token)
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        let fresh = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
        assert_ne!(fresh, conversation);
        assert!(
            body["snapshot"].as_str().unwrap().contains("chartreuse"),
            "the new conversation must see the world as it is now: {body}"
        );

        let old_status: String =
            sqlx::query_scalar("SELECT status FROM ai_conversation WHERE id = $1")
                .bind(conversation)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(old_status, "closed");

        // A proposal whose conversation is gone can never be applied, so it must
        // not be left saying it is waiting.
        let proposal_status: String =
            sqlx::query_scalar("SELECT state FROM tool_proposal WHERE conversation_id = $1")
                .bind(conversation)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(proposal_status, "rejected");
        // And the rejection is on the record like any other decision.
        let decided: Vec<String> = sqlx::query_scalar(
            "SELECT i.outcome FROM tool_invocation i JOIN tool_proposal p ON p.id = i.proposal_id \
             WHERE p.conversation_id = $1 ORDER BY i.created, i.id",
        )
        .bind(conversation)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(decided, ["proposal", "rejected"]);
    });
}

#[test]
fn the_message_and_token_caps_each_make_the_page_read_only() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;

        // One message allowed, so the second open is already read-only.
        set_config(
            app,
            AssistantConfig {
                max_messages: 4,
                ..base_config()
            },
        )
        .await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(says("ok"));
        recorder.push(says_expensively("costly", 100_000));

        let admin = common::owned_login(app, "asst_caps", true).await.1;
        let conversation = open_conversation(app, &admin, "w-caps").await;
        send_message(app, &admin, conversation, "one").await;

        // Four is the floor the clamp allows, so drive the count there directly
        // rather than sending four messages through a scripted provider.
        sqlx::query("UPDATE ai_conversation SET message_count = 4 WHERE id = $1")
            .bind(conversation)
            .execute(&app.db)
            .await
            .unwrap();
        let html = body_string(
            app.request_with_cookies(
                Request::get(format!("/ai/assistant/{SCOPE}/{}", widget_id("w-caps")))
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await,
        )
        .await;
        assert!(html.contains("message limit"), "{html:.600}");
        assert!(
            !html.contains("id=\"assistant-composer\""),
            "no composer when read-only"
        );

        // The token cap, separately: a scripted large usage is what spends it.
        sqlx::query("UPDATE ai_conversation SET message_count = 1, tokens_used = 0 WHERE id = $1")
            .bind(conversation)
            .execute(&app.db)
            .await
            .unwrap();
        set_config(
            app,
            AssistantConfig {
                max_tokens_per_conversation: 1_000,
                ..base_config()
            },
        )
        .await;
        let sse = send_message(app, &admin, conversation, "spend it all").await;
        assert!(sse.contains("token limit"), "{sse}");

        let html = body_string(
            app.request_with_cookies(
                Request::get(format!("/ai/assistant/{SCOPE}/{}", widget_id("w-caps")))
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await,
        )
        .await;
        assert!(html.contains("token limit"), "{html:.600}");
    });
}

#[test]
fn a_denying_budget_refuses_the_turn_before_the_provider_is_called() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(says("this must never be reached"));

        let (account, admin) = common::owned_login(app, "asst_budget", true).await;
        let user = user_id_of(app, &account).await;
        let conversation = open_conversation(app, &admin, "w-budget").await;

        // A one-token limit on the role this user is alone in, so the budget
        // being spent is unambiguously theirs and no sibling test is touched.
        grant(app, user, PERM).await;
        // Budgets are keyed by the role's machine name, which `grant` made from
        // the label `assistant_role_<user>`.
        let role: String = sqlx::query_scalar("SELECT machine_name FROM roles WHERE name = $1")
            .bind(format!("assistant_role_{user}"))
            .fetch_one(&app.db)
            .await
            .unwrap();
        SiteConfig::set(
            &app.db,
            "ai_token_budgets",
            serde_json::json!({
                "period": "monthly",
                "action_on_limit": "deny",
                "defaults": {"scripted": {role: 1}},
            }),
        )
        .await
        .unwrap();
        // Spend the allowance, so the check is against real usage.
        sqlx::query(
            "INSERT INTO ai_usage_log \
             (id, user_id, plugin_name, provider_id, operation, model, prompt_tokens, \
              completion_tokens, total_tokens, latency_ms, created) \
             VALUES ($1, $2, 'kernel_assistant', 'scripted', 'Chat', 'test-model', 50, 50, 100, 1, $3)",
        )
        .bind(Uuid::now_v7())
        .bind(user)
        .bind(chrono::Utc::now().timestamp())
        .execute(&app.db)
        .await
        .unwrap();

        let token = csrf_token(app, &admin).await;
        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/assistant/{conversation}/message"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("X-CSRF-Token", token)
                    .body(Body::from(r#"{"message":"hello"}"#))
                    .unwrap(),
                &admin,
            )
            .await;

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        let body = body_string(response).await;
        assert!(body.contains("token_budget"), "{body}");
        assert_eq!(
            recorder.request_count(),
            0,
            "a denied budget must not reach the provider"
        );

        sqlx::query("DELETE FROM site_config WHERE key = 'ai_token_budgets'")
            .execute(&app.db)
            .await
            .ok();
    });
}

#[test]
fn the_rate_limit_refuses_a_second_message_in_the_hour() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        trovato_kernel::routes::assistant::clear_assistant_rate_limits(&app.state).await;
        set_config(
            app,
            AssistantConfig {
                rate_limit_per_hour: 1,
                ..base_config()
            },
        )
        .await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(says("ok"));

        let admin = common::owned_login(app, "asst_rate", true).await.1;
        let conversation = open_conversation(app, &admin, "w-rate").await;
        send_message(app, &admin, conversation, "one").await;

        let token = csrf_token(app, &admin).await;
        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/assistant/{conversation}/message"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("X-CSRF-Token", token)
                    .body(Body::from(r#"{"message":"two"}"#))
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        trovato_kernel::routes::assistant::clear_assistant_rate_limits(&app.state).await;
    });
}

#[test]
fn the_conversation_reads_back_as_json_for_its_owner_only() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(says("hello"));

        let owner = common::owned_login(app, "asst_json", true).await.1;
        let conversation = open_conversation(app, &owner, "w-json").await;
        send_message(app, &owner, conversation, "hi").await;

        let body = body_json(
            app.request_with_cookies(
                Request::get(format!("/api/v1/assistant/{conversation}"))
                    .body(Body::empty())
                    .unwrap(),
                &owner,
            )
            .await,
        )
        .await;
        assert_eq!(body["scope"], SCOPE);
        assert_eq!(body["transcript"].as_array().unwrap().len(), 2);
        assert_eq!(body["read_only"], false);
        assert!(body["limits"]["max_messages"].is_number());

        let stranger = common::owned_login(app, "asst_json2", true).await.1;
        let response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/assistant/{conversation}"))
                    .body(Body::empty())
                    .unwrap(),
                &stranger,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    });
}

// =============================================================================
// The Anthropic shape, end to end
// =============================================================================

#[test]
fn the_whole_happy_path_works_in_the_anthropic_shape_too() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let recorder = use_provider(app, "anthropic").await;
        recorder.push(anthropic_calls(
            "t1",
            "test_assistant_scope_read_widget",
            serde_json::json!({}),
        ));
        recorder.push(anthropic_calls(
            "t2",
            "test_assistant_scope_set_widget_color",
            serde_json::json!({"color": "indigo"}),
        ));
        recorder.push(anthropic_says("I have proposed indigo."));

        let admin = admin_who_may_configure(app, "asst_anthropic").await;
        let conversation = open_conversation(app, &admin, "w-anthropic").await;
        let sse = send_message(app, &admin, conversation, "make it indigo").await;

        assert_eq!(
            event_types(&sse),
            vec![
                "turn_start",
                "tool_call",
                "tool_result",
                "proposal",
                "assistant",
                "done"
            ],
            "{sse}"
        );

        // The Anthropic wire shape: a system field, tools with input_schema, and
        // a tool result answered in the very next user turn.
        let requests = recorder.requests();
        assert!(requests[0]["system"].is_string(), "{:?}", requests[0]);
        assert_eq!(
            requests[0]["tools"][0]["name"],
            "test_assistant_scope_read_widget"
        );
        assert!(requests[0]["tools"][0]["input_schema"].is_object());

        let messages = requests[1]["messages"].as_array().unwrap();
        let assistant_index = messages
            .iter()
            .position(|m| m["role"] == "assistant")
            .expect("the model's own turn is replayed");
        assert_eq!(messages[assistant_index]["content"][0]["type"], "tool_use");
        assert_eq!(messages[assistant_index + 1]["role"], "user");
        assert_eq!(
            messages[assistant_index + 1]["content"][0]["type"],
            "tool_result"
        );

        // And the proposal is a proposal, whatever the protocol.
        assert_eq!(widget_color(app).await, None);
        let status: String =
            sqlx::query_scalar("SELECT state FROM tool_proposal WHERE conversation_id = $1")
                .bind(conversation)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(status, "proposed");
    });
}

// =============================================================================
// The admin page and the item launcher
// =============================================================================

#[test]
fn the_admin_page_lists_scopes_and_saves_an_override() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let admin = common::owned_login(app, "asst_adminpg", true).await.1;

        let html = body_string(
            app.request_with_cookies(
                Request::get("/admin/system/ai-assistant")
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await,
        )
        .await;
        assert!(html.contains("test_widget"), "{html:.600}");
        assert!(html.contains("Test widget"));
        assert!(html.contains(PERM));
        // A dropped scope is visible here, not only in a startup log.
        assert!(html.contains("broken_widget"), "rejections must be shown");

        // Save an override and switch the scope off, with the fields the
        // page's pipeline form built.
        let fields = form_fields_on(
            app,
            &admin,
            "/admin/system/ai-assistant",
            "ai_assistant_config_form",
        )
        .await;
        let form = [
            ("enabled", "1"),
            ("provider_id", ""),
            ("model", ""),
            ("temperature", "0.2"),
            ("turn_timeout_secs", "60"),
            ("max_tool_calls_per_message", "8"),
            ("max_messages", "40"),
            ("max_tokens_per_conversation", "60000"),
            ("max_history_exchanges", "12"),
            ("max_response_tokens", "1024"),
            ("snapshot_max_bytes", "12288"),
            ("tool_result_max_bytes", "16384"),
            ("rate_limit_per_hour", "0"),
            ("conversation_ttl_hours", "24"),
            ("core_prompt", "Custom core prompt."),
            ("scope_prompt[test_widget]", "Only say no."),
        ];
        let body = std::iter::once(fields)
            .chain(
                form.iter()
                    .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v))),
            )
            .collect::<Vec<_>>()
            .join("&");
        let response = app
            .request_with_cookies(
                Request::post("/admin/system/ai-assistant")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let saved = app.state.ai_assistant().load_config().await.unwrap();
        assert_eq!(saved.core_prompt, "Custom core prompt.");
        let scope = saved.scopes.get(SCOPE).expect("the scope was saved");
        assert!(!scope.enabled, "an unchecked box switches the scope off");
        assert_eq!(scope.prompt_override.as_deref(), Some("Only say no."));

        // A disabled scope's page is gone.
        let response = app
            .request_with_cookies(
                Request::get(format!("/ai/assistant/{SCOPE}/{}", widget_id("w-admin")))
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // Reset restores the stock text.
        let fields = form_fields_on(
            app,
            &admin,
            "/admin/system/ai-assistant",
            "ai_assistant_config_form",
        )
        .await;
        let mut reset: Vec<(String, String)> = form
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        reset.push(("scope_enabled[test_widget]".to_string(), "1".to_string()));
        reset.push(("reset_core_prompt".to_string(), "1".to_string()));
        let body = std::iter::once(fields)
            .chain(
                reset
                    .iter()
                    .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v))),
            )
            .collect::<Vec<_>>()
            .join("&");
        app.request_with_cookies(
            Request::post("/admin/system/ai-assistant")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            &admin,
        )
        .await;

        let saved = app.state.ai_assistant().load_config().await.unwrap();
        assert_eq!(
            saved.core_prompt,
            trovato_kernel::services::ai_assistant::DEFAULT_CORE_PROMPT
        );
        assert!(saved.scopes.get(SCOPE).unwrap().enabled);

        set_config(app, base_config()).await;
    });
}

#[test]
fn the_launcher_appears_on_an_item_of_a_named_type_and_nowhere_else() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        app.ensure_conference_type().await;

        let (account, admin) = common::owned_login(app, "asst_launch", true).await;
        let author = user_id_of(app, &account).await;

        let conference = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, created, changed) \
             VALUES ($1, 'conference', 'Assistant launcher conference', '{}'::jsonb, 1, $2, \
                     $3::uuid, $4, $4)",
        )
        .bind(conference)
        .bind(author)
        .bind(Uuid::parse_str(trovato_sdk::types::LIVE_STAGE_UUID).unwrap())
        .bind(chrono::Utc::now().timestamp())
        .execute(&app.db)
        .await
        .expect("seed a conference");

        let html = body_string(
            app.request_with_cookies(
                Request::get(format!("/item/{conference}"))
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await,
        )
        .await;
        assert!(
            html.contains(&format!("/ai/assistant/{ITEM_SCOPE}/{conference}")),
            "the launcher must link to this item's conversation"
        );
        assert!(html.contains("assistant-launch"));

        // A type no scope names carries nothing.
        let page = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_type (type, label, description, plugin) \
             VALUES ('asst_other', 'Other', '', 'test_assistant_scope') \
             ON CONFLICT (type) DO NOTHING",
        )
        .execute(&app.db)
        .await
        .expect("seed an unrelated content type");
        sqlx::query(
            "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, created, changed) \
             VALUES ($1, 'asst_other', 'Not configurable', '{}'::jsonb, 1, $2, $3::uuid, $4, $4)",
        )
        .bind(page)
        .bind(author)
        .bind(Uuid::parse_str(trovato_sdk::types::LIVE_STAGE_UUID).unwrap())
        .bind(chrono::Utc::now().timestamp())
        .execute(&app.db)
        .await
        .expect("seed an unrelated item");

        let html = body_string(
            app.request_with_cookies(
                Request::get(format!("/item/{page}"))
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await,
        )
        .await;
        assert!(
            !html.contains("assistant-launch"),
            "a type no scope names must not advertise an assistant"
        );

        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(vec![conference, page])
            .execute(&app.db)
            .await
            .ok();
    });
}

// =============================================================================
// Problem 10 — `validate_scope_id` accepted any item id whose *type* the scope
// listed, and never asked whether the caller may view that item. An assistant
// conversation could be opened on a draft, and the scope plugin was then asked
// for context about it.
// =============================================================================

#[test]
fn an_item_scope_id_the_caller_cannot_view_is_a_404() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        app.ensure_conference_type().await;

        // A user who may use this assistant, and who may read published content
        // and nothing else.
        let (author, cookies) =
            common::user_holding(app, "asstview", &["use ai", "use ai assistant", PERM]).await;

        let draft = Uuid::now_v7();
        let published = Uuid::now_v7();
        for (id, status) in [(draft, 0), (published, 1)] {
            sqlx::query(
                "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, created, changed) \
                 VALUES ($1, 'conference', 'Assistant access conference', '{}'::jsonb, $2, $3, \
                         $4::uuid, $5, $5)",
            )
            .bind(id)
            .bind(status as i16)
            .bind(author)
            .bind(Uuid::parse_str(trovato_sdk::types::LIVE_STAGE_UUID).unwrap())
            .bind(chrono::Utc::now().timestamp())
            .execute(&app.db)
            .await
            .expect("seed a conference");
        }

        let response = app
            .request_with_cookies(
                Request::get(format!("/ai/assistant/{ITEM_SCOPE}/{draft}"))
                    .header("x-forwarded-for", common::test_ip_for("asstview"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "an item this caller cannot view is not something this assistant configures"
        );

        let response = app
            .request_with_cookies(
                Request::get(format!("/ai/assistant/{ITEM_SCOPE}/{published}"))
                    .header("x-forwarded-for", common::test_ip_for("asstview"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "a published item of a named type still opens"
        );

        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(vec![draft, published])
            .execute(&app.db)
            .await
            .ok();
    });
}

// =============================================================================
// B2c: provider defects (temperature, error bodies, `done` usage, CSRF)
// =============================================================================

/// The configured temperature of a stored config, as JSON: `null` when unset.
///
/// Read through serde rather than the field so the assertion means the same
/// thing whatever Rust type holds it.
async fn stored_temperature(app: &TestApp) -> serde_json::Value {
    let config = app.state.ai_assistant().load_config().await.unwrap();
    serde_json::to_value(&config).unwrap()["temperature"].clone()
}

/// A site that never set a temperature sends none.
///
/// Anthropic models newer than `claude-sonnet-4-6` answer 400 to a request that
/// carries `temperature` at all, so a kernel default of 0.2 on every request
/// made the assistant unusable on every current Claude model.
#[test]
fn an_unset_temperature_is_left_out_of_the_request() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        for protocol in ["open_ai_compatible", "anthropic"] {
            let recorder = use_provider(app, protocol).await;
            if protocol == "anthropic" {
                recorder.push(anthropic_says("Hello."));
            } else {
                recorder.push(says("Hello."));
            }

            let admin = admin_who_may_configure(app, &format!("asst_notemp_{protocol}")).await;
            let conversation =
                open_conversation(app, &admin, &format!("w-notemp-{protocol}")).await;
            send_message(app, &admin, conversation, "hi").await;

            let requests = recorder.requests();
            assert_eq!(requests.len(), 1, "{protocol}: one call");
            assert!(
                requests[0].get("temperature").is_none(),
                "{protocol}: a default config must not send temperature: {}",
                requests[0]
            );
        }
    });
}

/// A config stored by an older kernel, with a number in it, still loads and its
/// temperature is still sent: no migration rewrites anyone's settings.
#[test]
fn a_stored_temperature_still_loads_and_is_sent() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let mut stored = serde_json::to_value(base_config()).unwrap();
        stored["temperature"] = serde_json::json!(0.5);
        SiteConfig::set(&app.db, "ai_assistant_config", stored)
            .await
            .unwrap();
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(says("Hello."));

        let admin = admin_who_may_configure(app, "asst_oldtemp").await;
        let conversation = open_conversation(app, &admin, "w-oldtemp").await;
        send_message(app, &admin, conversation, "hi").await;

        let requests = recorder.requests();
        let sent = requests[0]["temperature"]
            .as_f64()
            .expect("temperature sent");
        assert!((sent - 0.5).abs() < 1e-6, "{sent}");
        set_config(app, base_config()).await;
    });
}

/// The admin form takes a blank temperature as "unset", not as "keep the old
/// value" or as an error.
#[test]
fn a_blank_temperature_on_the_admin_form_saves_as_unset() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        let mut stored = serde_json::to_value(base_config()).unwrap();
        stored["temperature"] = serde_json::json!(0.7);
        SiteConfig::set(&app.db, "ai_assistant_config", stored)
            .await
            .unwrap();
        let before = stored_temperature(app)
            .await
            .as_f64()
            .expect("a stored number loads");
        assert!((before - 0.7).abs() < 1e-6, "{before}");
        let admin = common::owned_login(app, "asst_blanktemp", true).await.1;

        let fields = form_fields_on(
            app,
            &admin,
            "/admin/system/ai-assistant",
            "ai_assistant_config_form",
        )
        .await;
        let form = [
            ("enabled", "1"),
            ("provider_id", ""),
            ("model", ""),
            ("temperature", ""),
            ("turn_timeout_secs", "60"),
            ("max_tool_calls_per_message", "8"),
            ("max_messages", "40"),
            ("max_tokens_per_conversation", "60000"),
            ("max_history_exchanges", "12"),
            ("max_response_tokens", "1024"),
            ("snapshot_max_bytes", "12288"),
            ("tool_result_max_bytes", "16384"),
            ("rate_limit_per_hour", "0"),
            ("conversation_ttl_hours", "24"),
            ("core_prompt", ""),
            ("scope_enabled[test_widget]", "1"),
        ];
        let body = std::iter::once(fields)
            .chain(
                form.iter()
                    .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v))),
            )
            .collect::<Vec<_>>()
            .join("&");
        let response = app
            .request_with_cookies(
                Request::post("/admin/system/ai-assistant")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            stored_temperature(app).await,
            serde_json::Value::Null,
            "a blank temperature must be stored as unset"
        );

        // And the page still renders with nothing in the box.
        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-assistant")
                    .body(Body::empty())
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        set_config(app, base_config()).await;
    });
}

/// The `done` event reports the tokens this message spent, the same number the
/// conversation adds to its running total, across every model call in the turn.
#[test]
fn done_reports_the_usage_the_conversation_records() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        // 20 + 5 = 25, then 10 + 4 = 14.
        recorder.push(calls("c1", "test_assistant_scope_read_widget", "{}"));
        recorder.push(says("It is unset."));

        let admin = admin_who_may_configure(app, "asst_doneusage").await;
        let conversation = open_conversation(app, &admin, "w-doneusage").await;
        let before: i64 =
            sqlx::query_scalar("SELECT tokens_used FROM ai_conversation WHERE id = $1")
                .bind(conversation)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let sse = send_message(app, &admin, conversation, "what colour is it?").await;
        let after: i64 =
            sqlx::query_scalar("SELECT tokens_used FROM ai_conversation WHERE id = $1")
                .bind(conversation)
                .fetch_one(&app.db)
                .await
                .unwrap();

        let done = sse_events(&sse)
            .into_iter()
            .find(|event| event["type"] == "done")
            .expect("a done event");
        assert_eq!(after - before, 39, "the conversation recorded both calls");
        assert_eq!(done["usage"]["prompt_tokens"], 30, "{done}");
        assert_eq!(done["usage"]["completion_tokens"], 9, "{done}");
        assert_eq!(
            done["usage"]["total_tokens"].as_i64(),
            Some(after - before),
            "done must carry what the conversation recorded: {done}"
        );
        assert_eq!(done["tokens_used"].as_i64(), Some(after), "{done}");
    });
}

/// Every log line the test binary emits, captured once for the whole binary.
#[derive(Clone, Default)]
struct CapturedLogs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl CapturedLogs {
    fn contents(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// The global subscriber: the model call runs on a runtime worker thread, so a
/// thread-local default would not see it.
static CAPTURE: std::sync::OnceLock<CapturedLogs> = std::sync::OnceLock::new();

fn captured_logs() -> &'static CapturedLogs {
    CAPTURE.get_or_init(|| {
        let logs = CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .finish();
        tracing::subscriber::set_global_default(subscriber)
            .expect("install the capturing subscriber");
        logs
    })
}

/// A provider that refuses a request says why, and the log keeps the why.
///
/// The log recorded "the AI provider returned HTTP 400" and dropped the body,
/// which is where Anthropic says which parameter it refused.
#[test]
fn a_provider_refusal_is_logged_with_its_status_and_body() {
    let logs = captured_logs();
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let recorder = use_provider(app, "anthropic").await;
        recorder.push(Scripted {
            status: 400,
            body: serde_json::json!({
                "type": "error",
                "error": {
                    "type": "invalid_request_error",
                    "message": "b2c-sentinel: temperature is not supported by this model"
                }
            }),
            delay: std::time::Duration::ZERO,
        });

        let admin = admin_who_may_configure(app, "asst_errbody").await;
        let conversation = open_conversation(app, &admin, "w-errbody").await;
        let sse = send_message(app, &admin, conversation, "hi").await;
        assert!(event_types(&sse).contains(&"error".to_string()), "{sse}");
        assert!(
            !sse.contains("b2c-sentinel"),
            "the provider's words are for the log, not the person: {sse}"
        );

        let contents = logs.contents();
        let line = contents
            .lines()
            .find(|line| line.contains("b2c-sentinel"))
            .unwrap_or_else(|| {
                panic!("the provider's error body must reach the log; got:\n{contents}")
            });
        assert!(
            line.contains("400"),
            "the status belongs on the line: {line}"
        );
    });
}

/// Each response the page posts to hands back a fresh CSRF token, and that token
/// is what makes the next post work.
///
/// Tokens are single use. The page rendered one, `assistant.js` sent it with the
/// message, and then sent the same spent token with Apply, which was a 403 until
/// the page was reloaded.
#[test]
fn every_post_returns_a_fresh_token_that_the_next_post_can_use() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(calls(
            "c1",
            "test_assistant_scope_set_widget_color",
            r#"{"color":"teal"}"#,
        ));
        recorder.push(says("Proposed."));

        let admin = admin_who_may_configure(app, "asst_freshtoken").await;
        let conversation = open_conversation(app, &admin, "w-freshtoken").await;

        let token = csrf_token(app, &admin).await;
        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/assistant/{conversation}/message"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("X-CSRF-Token", &token)
                    .body(Body::from(
                        serde_json::json!({"message": "make it teal"}).to_string(),
                    ))
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let next = response
            .headers()
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .expect("the message response must carry a fresh X-CSRF-Token");
        assert_ne!(next, token, "a spent token is not a fresh one");
        body_string(response).await;

        let proposal: Uuid =
            sqlx::query_scalar("SELECT id FROM tool_proposal WHERE conversation_id = $1")
                .bind(conversation)
                .fetch_one(&app.db)
                .await
                .unwrap();

        // The spent token is refused, so the test is about the fresh one.
        let response = app
            .request_with_cookies(
                Request::post(format!(
                    "/api/v1/assistant/{conversation}/proposals/{proposal}/apply"
                ))
                .header("X-CSRF-Token", &token)
                .body(Body::empty())
                .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = app
            .request_with_cookies(
                Request::post(format!(
                    "/api/v1/assistant/{conversation}/proposals/{proposal}/apply"
                ))
                .header("X-CSRF-Token", &next)
                .body(Body::empty())
                .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Apply after a message must work with the token the message returned"
        );
        let after_apply = response
            .headers()
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .expect("the apply response must carry a fresh X-CSRF-Token too");
        assert_eq!(body_json(response).await["proposal"]["state"], "applied");
        assert_eq!(widget_color(app).await.as_deref(), Some("teal"));

        // And that one carries the next message.
        recorder.push(says("Done."));
        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/assistant/{conversation}/message"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("X-CSRF-Token", &after_apply)
                    .body(Body::from(
                        serde_json::json!({"message": "thanks"}).to_string(),
                    ))
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    });
}

// =============================================================================
// The send path checks the base URL (B89, B50)
// =============================================================================

/// **B50, tools.** A provider row naming a private IP literal, written past the
/// admin form, is refused when the assistant's tool-calling call sends: the
/// provider is never contacted and the person gets a sentence, not the
/// provider's words.
#[test]
fn the_tools_path_refuses_a_private_ip_literal_base_url() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;

        // A loopback listener that counts what reaches it. Not the scripted
        // provider: nothing here allows its address.
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&hits);
        let stub = axum::Router::new().route(
            "/chat/completions",
            axum::routing::post(move || {
                let counter = std::sync::Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    axum::Json(serde_json::json!({
                        "model": "test-model",
                        "choices": [{"message": {"role": "assistant", "content": "reached"},
                                     "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, stub).await;
        });
        SiteConfig::set(
            &app.db,
            "ai_providers",
            serde_json::json!([{
                "id": "scripted",
                "label": "Private literal",
                "protocol": "open_ai_compatible",
                "base_url": format!("http://{addr}"),
                "api_key_env": "",
                "models": [{"operation": "chat", "model": "test-model"}],
                "rate_limit_rpm": 0,
                "enabled": true,
            }]),
        )
        .await
        .expect("write ai_providers");
        SiteConfig::set(
            &app.db,
            "ai_defaults",
            serde_json::json!({"chat": "scripted"}),
        )
        .await
        .expect("write ai_defaults");

        let cookies = admin_who_may_configure(app, &common::username("b50_tools")).await;
        let conversation = open_conversation(app, &cookies, "b50-tools").await;
        let sse = send_message(app, &cookies, conversation, "hello").await;

        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the tools path must not connect to a private address: {sse}"
        );
        assert!(
            event_types(&sse).iter().any(|t| t == "error"),
            "the person is told the call failed: {sse}"
        );
    });
}

// =============================================================================
// B83c: the assistant's admin page and conversation page on the form pipeline
// =============================================================================

/// POST a url-encoded `body` to `path`: its status and text.
async fn b83c_post(app: &TestApp, cookies: &str, path: &str, body: String) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// GET `path`: its HTML.
async fn b83c_page(app: &TestApp, cookies: &str, path: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {path}");
    body_string(response).await
}

#[test]
fn b83c_the_assistant_admin_form_is_a_pipeline_form() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let admin = common::owned_login(app, "b83c_asst_admin", true).await.1;
        let path = "/admin/system/ai-assistant";
        let form_id = "ai_assistant_config_form";

        let html = b83c_page(app, &admin, path).await;
        let form = common::form_in(&html, form_id).expect("the assistant form");
        assert!(form.contains("data-form-pipeline"), "{form}");
        assert!(
            form.contains("scope_prompt[test_widget]"),
            "the scopes are part of the form: {form}"
        );

        let fields = "enabled=1&temperature=0.2&core_prompt=Kept.";
        let token_only = common::form_fields(&html, form_id)
            .split("&_form_build_id=")
            .next()
            .unwrap()
            .to_string();
        let (status, text) = b83c_post(app, &admin, path, format!("{token_only}&{fields}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("The form has expired"), "{text}");

        let html = b83c_page(app, &admin, path).await;
        let (status, text) = b83c_post(
            app,
            &admin,
            path,
            format!(
                "{}&enabled=1&temperature=warm&core_prompt=Kept.",
                common::form_fields(&html, form_id)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = common::form_in(&text, form_id).expect("the form again");
        assert!(form.contains(r#"aria-invalid="true""#), "{form}");
        assert!(
            form.contains("Temperature must be a number, or blank to leave it unset."),
            "{form}"
        );
        assert_ne!(
            app.state
                .ai_assistant()
                .load_config()
                .await
                .unwrap()
                .core_prompt,
            "Kept.",
            "a refused submission saves nothing"
        );

        set_config(app, base_config()).await;
    });
}

#[test]
fn b83c_the_conversation_page_forms_are_pipeline_forms() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        let admin = admin_who_may_configure(app, "b83c_asst_conv").await;
        let conversation = open_conversation(app, &admin, "w-b83c").await;
        let page = format!("/ai/assistant/{SCOPE}/{}", widget_id("w-b83c"));

        let html = b83c_page(app, &admin, &page).await;
        for form_id in [
            "assistant_proposal_form",
            "assistant_reset_form",
            "assistant-composer",
        ] {
            let form = common::form_in(&html, form_id)
                .unwrap_or_else(|| panic!("no form {form_id}: {html}"));
            assert!(form.contains("data-form-pipeline"), "{form}");
        }
        let start = html
            .find(r#"<div class="assistant""#)
            .expect("the assistant");
        let end = html.find("/static/js/assistant.js").expect("its script");
        let assistant = &html[start..end];
        assert_eq!(
            assistant.matches("<form ").count(),
            assistant.matches("data-form-pipeline").count(),
            "every form of the assistant is a pipeline form: {assistant}"
        );

        // Start over without the form's build id is refused, and nothing is
        // reset; with it, a fresh conversation starts.
        let reset = format!("/api/v1/assistant/{conversation}/reset");
        let token_only = common::form_fields(&html, "assistant_reset_form")
            .split("&_form_build_id=")
            .next()
            .unwrap()
            .to_string();
        let (status, text) = b83c_post(app, &admin, &reset, token_only).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        assert_eq!(
            open_conversation(app, &admin, "w-b83c").await,
            conversation,
            "a refused Start over keeps the conversation"
        );

        let html = b83c_page(app, &admin, &page).await;
        let (status, text) = b83c_post(
            app,
            &admin,
            &reset,
            common::form_fields(&html, "assistant_reset_form"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{text}");
        assert_ne!(
            open_conversation(app, &admin, "w-b83c").await,
            conversation,
            "Start over opens a fresh conversation"
        );
    });
}

// =============================================================================
// Applying, on the one proposal store
// =============================================================================

/// Have the scripted model propose `arguments` for `set_widget_color` in a
/// fresh conversation of `cookies`, and return the conversation and proposal.
async fn propose_color(
    app: &TestApp,
    cookies: &str,
    widget: &str,
    arguments: &str,
) -> (Uuid, Uuid) {
    let recorder = use_provider(app, "open_ai_compatible").await;
    recorder.push(calls(
        "c1",
        "test_assistant_scope_set_widget_color",
        arguments,
    ));
    recorder.push(says("Proposed."));
    let conversation = open_conversation(app, cookies, widget).await;
    send_message(app, cookies, conversation, "change the colour").await;
    let proposal: Uuid =
        sqlx::query_scalar("SELECT id FROM tool_proposal WHERE conversation_id = $1")
            .bind(conversation)
            .fetch_one(&app.db)
            .await
            .unwrap();
    (conversation, proposal)
}

/// POST the card's Apply for `proposal`, `?confirm=1` when `confirm`.
async fn press_apply(
    app: &TestApp,
    cookies: &str,
    conversation: Uuid,
    proposal: Uuid,
    confirm: bool,
) -> StatusCode {
    let token = csrf_token(app, cookies).await;
    let query = if confirm { "?confirm=1" } else { "" };
    app.request_with_cookies(
        Request::post(format!(
            "/api/v1/assistant/{conversation}/proposals/{proposal}/apply{query}"
        ))
        .header("X-CSRF-Token", token)
        .body(Body::empty())
        .unwrap(),
        cookies,
    )
    .await
    .status()
}

async fn proposal_state(app: &TestApp, proposal: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM tool_proposal WHERE id = $1")
        .bind(proposal)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[test]
fn a_high_risk_proposal_needs_the_confirmation() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let admin = admin_who_may_configure(app, &common::username("asst_confirm")).await;
        let (conversation, proposal) =
            propose_color(app, &admin, "w-confirm", r#"{"color":"crimson"}"#).await;
        // A tool the plugin calls high risk is stored as destructive.
        sqlx::query("UPDATE tool_proposal SET effect = 'destructive' WHERE id = $1")
            .bind(proposal)
            .execute(&app.db)
            .await
            .unwrap();

        let status = press_apply(app, &admin, conversation, proposal, false).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(proposal_state(app, proposal).await, "proposed");
        assert_eq!(
            widget_color(app).await,
            None,
            "applied without the confirmation"
        );

        let status = press_apply(app, &admin, conversation, proposal, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(proposal_state(app, proposal).await, "applied");
        assert_eq!(widget_color(app).await.as_deref(), Some("crimson"));
    });
}

#[test]
fn a_sensitive_argument_never_reaches_the_tool_record() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let admin = admin_who_may_configure(app, &common::username("asst_secret")).await;
        let (conversation, proposal) = propose_color(
            app,
            &admin,
            "w-secret",
            r#"{"color":"olive","note":"secret-note-7731"}"#,
        )
        .await;
        assert_eq!(
            press_apply(app, &admin, conversation, proposal, false).await,
            StatusCode::OK
        );
        let inputs: Vec<serde_json::Value> =
            sqlx::query_scalar("SELECT input FROM tool_invocation WHERE proposal_id = $1")
                .bind(proposal)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(inputs.len(), 2, "the proposal and the apply: {inputs:?}");
        for input in inputs {
            assert_eq!(input["note"], "[redacted]", "{input}");
            assert_eq!(input["color"], "olive", "{input}");
        }
    });
}

#[test]
fn an_owner_who_lost_the_scope_cannot_apply_from_anywhere() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let name = common::username("asst_revoked");
        let cookies = app
            .create_and_login_user(&name, "Password123!", &format!("{name}@test.local"))
            .await;
        let user = user_id_of(app, &name).await;
        for permission in ["use ai", "use ai assistant", PERM] {
            grant(app, user, permission).await;
        }
        let (_, proposal) = propose_color(app, &cookies, "w-revoked", r#"{"color":"navy"}"#).await;

        sqlx::query(
            "DELETE FROM role_permissions WHERE permission = $1 AND role_id IN \
             (SELECT role_id FROM user_roles WHERE user_id = $2)",
        )
        .bind(PERM)
        .bind(user)
        .execute(&app.db)
        .await
        .unwrap();
        app.state.permissions().invalidate_user(user);

        // The review page's apply path, which does not go through the
        // conversation page's gate.
        let refused =
            trovato_kernel::tools::proposals::apply(&app.state, user, proposal, true).await;
        assert!(
            matches!(
                refused,
                Err(trovato_kernel::tools::proposals::DecideError::Refused(_))
            ),
            "{refused:?}"
        );
        assert_eq!(widget_color(app).await, None);
        assert_eq!(proposal_state(app, proposal).await, "proposed");
    });
}

#[test]
fn a_copied_proposal_stays_decided_for_the_previous_release() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;
        let admin = admin_who_may_configure(app, &common::username("asst_mirror")).await;

        // The migration's copy of a row the previous release still reads.
        let copy = |id: Uuid, status: &'static str| async move {
            sqlx::query(
                "INSERT INTO ai_proposal (id, conversation_id, user_id, scope, scope_id, tool, \
                 arguments, description, risk, status, model, created) \
                 SELECT id, conversation_id, user_id, scope, scope_id, tool, input, summary, \
                 'normal', $2, 'test-model', created FROM tool_proposal WHERE id = $1",
            )
            .bind(id)
            .bind(status)
            .execute(&app.db)
            .await
            .unwrap();
            let pool = app.db.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM ai_proposal WHERE id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            });
        };

        // Applied here: the old row says so too, so a rollback cannot run it again.
        let (conversation, proposal) =
            propose_color(app, &admin, "w-mirror-a", r#"{"color":"gold"}"#).await;
        copy(proposal, "proposed").await;
        assert_eq!(
            press_apply(app, &admin, conversation, proposal, false).await,
            StatusCode::OK
        );
        let old: String = sqlx::query_scalar("SELECT status FROM ai_proposal WHERE id = $1")
            .bind(proposal)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(old, "applied");

        // Decided by a previous release instance during the upgrade: not
        // applied again here.
        clear_widget_color(app).await;
        let (conversation, proposal) =
            propose_color(app, &admin, "w-mirror-b", r#"{"color":"plum"}"#).await;
        copy(proposal, "discarded").await;
        assert_eq!(
            press_apply(app, &admin, conversation, proposal, false).await,
            StatusCode::CONFLICT
        );
        assert_eq!(widget_color(app).await, None);
    });
}

#[test]
fn disabled_assistant_turn_returns_503_without_contacting_provider() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        for key in [
            "ai_switch",
            "ai_assistant_config",
            "ai_providers",
            "ai_defaults",
        ] {
            let old = SiteConfig::get(&app.db, key).await.unwrap();
            let db = app.db.clone();
            common::defer_cleanup(move || async move {
                match old {
                    Some(value) => SiteConfig::set(&db, key, value).await.unwrap(),
                    None => {
                        SiteConfig::delete(&db, key).await.unwrap();
                    }
                }
            });
        }
        set_config(app, base_config()).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        let name = common::username("ai_switch_assistant");
        let admin = app
            .create_and_login_admin(&name, "Password123!", &format!("{name}@test.local"))
            .await;
        let user = user_id_of(app, &name).await;
        let cleanup = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM users WHERE id=$1")
                .bind(user)
                .execute(&cleanup)
                .await
                .unwrap();
        });
        let id = open_conversation(app, &admin, "w-switch").await;
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM ai_conversation WHERE id=$1")
                .bind(id)
                .execute(&db)
                .await
                .unwrap();
        });
        for config in [
            serde_json::json!({"emergency_off":true}),
            serde_json::json!({"features_off":["assistant"]}),
        ] {
            SiteConfig::set(&app.db, "ai_switch", config).await.unwrap();
            let token = csrf_token(app, &admin).await;
            let response = app
                .request_with_cookies(
                    Request::post(format!("/api/v1/assistant/{id}/message"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("X-CSRF-Token", token)
                        .body(Body::from(r#"{"message":"hello"}"#))
                        .unwrap(),
                    &admin,
                )
                .await;
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert!(
                body_string(response)
                    .await
                    .contains("AI is turned off on this site.")
            );
            assert_eq!(recorder.request_count(), 0);
        }
    });
}

/// B409b: the launcher is not shown while the Assistant feature, or all AI,
/// is off, and comes back when it is on again.
#[test]
fn the_launcher_is_hidden_while_the_assistant_is_switched_off() {
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        let old = SiteConfig::get(&app.db, "ai_switch").await.unwrap();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            match old {
                Some(value) => SiteConfig::set(&db, "ai_switch", value).await.unwrap(),
                None => {
                    SiteConfig::delete(&db, "ai_switch").await.unwrap();
                }
            }
        });
        set_config(app, base_config()).await;
        app.ensure_conference_type().await;
        let name = common::username("asst_launch_off");
        let admin = app
            .create_and_login_admin(&name, "Password123!", &format!("{name}@test.local"))
            .await;
        let author = user_id_of(app, &name).await;
        let conference = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, created, changed) \
             VALUES ($1, 'conference', 'Launcher switch conference', '{}'::jsonb, 1, $2, \
                     $3::uuid, $4, $4)",
        )
        .bind(conference)
        .bind(author)
        .bind(Uuid::parse_str(trovato_sdk::types::LIVE_STAGE_UUID).unwrap())
        .bind(chrono::Utc::now().timestamp())
        .execute(&app.db)
        .await
        .expect("seed a conference");
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(conference)
                .execute(&db)
                .await
                .unwrap();
        });
        let page = || async {
            body_string(
                app.request_with_cookies(
                    Request::get(format!("/item/{conference}"))
                        .body(Body::empty())
                        .unwrap(),
                    &admin,
                )
                .await,
            )
            .await
        };

        SiteConfig::set(&app.db, "ai_switch", serde_json::json!({}))
            .await
            .unwrap();
        assert!(
            page().await.contains("assistant-launch"),
            "on: the launcher"
        );
        for config in [
            serde_json::json!({"features_off": ["assistant"]}),
            serde_json::json!({"emergency_off": true}),
        ] {
            SiteConfig::set(&app.db, "ai_switch", config.clone())
                .await
                .unwrap();
            assert!(
                !page().await.contains("assistant-launch"),
                "{config}: no launcher"
            );
        }
        // Another feature off leaves the launcher alone.
        SiteConfig::set(
            &app.db,
            "ai_switch",
            serde_json::json!({"features_off": ["generation"]}),
        )
        .await
        .unwrap();
        assert!(page().await.contains("assistant-launch"));
    });
}

/// The Assistant's system message carries the site guidance for this
/// conversation's scope, in the person's admin interface language rather than
/// the site default, and the scope's own layer wins over the Assistant's.
#[test]
fn the_site_guidance_follows_the_scope_and_the_admin_language() {
    use trovato_kernel::services::ai_profile::{
        AiProfile, CONFIG_KEY, LanguagePolicy, SurfaceLayers,
    };
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        set_config(app, base_config()).await;
        clear_widget_color(app).await;

        let old = SiteConfig::get(&app.db, CONFIG_KEY).await.unwrap();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            match old {
                Some(value) => SiteConfig::set(&db, CONFIG_KEY, value).await.unwrap(),
                None => {
                    SiteConfig::delete(&db, CONFIG_KEY).await.unwrap();
                }
            }
        });
        let mut profile = AiProfile {
            language: LanguagePolicy::FollowVisitor,
            ..AiProfile::default()
        };
        let mut assistant = SurfaceLayers::default();
        assistant.persona.name = "Max".into();
        assistant.persona.tone = "brisk".into();
        profile.surfaces.insert("assistant".into(), assistant);
        let mut scoped = SurfaceLayers::default();
        scoped.persona.tone = "patient with widgets".into();
        profile
            .surfaces
            .insert(format!("assistant:{SCOPE}"), scoped);
        let mut other = SurfaceLayers::default();
        other.persona.tone = "for conferences only".into();
        profile
            .surfaces
            .insert(format!("assistant:{ITEM_SCOPE}"), other);
        let mut chatbot = SurfaceLayers::default();
        chatbot.persona.name = "Ada".into();
        profile.surfaces.insert("chatbot".into(), chatbot);
        app.state.ai_profile().save(&profile).await.unwrap();

        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(says("Va bene."));
        let admin = admin_who_may_configure(app, "asst_guidance").await;
        let user = user_id_of(app, "asst_guidance").await;
        // The admin works in Italian; the site default stays English.
        sqlx::query(
            "INSERT INTO admin_preference (user_id, prefs, changed) \
             VALUES ($1, '{\"language\": \"it\"}'::jsonb, now()) \
             ON CONFLICT (user_id) DO UPDATE SET prefs = EXCLUDED.prefs, changed = now()",
        )
        .bind(user)
        .execute(&app.db)
        .await
        .unwrap();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM admin_preference WHERE user_id = $1")
                .bind(user)
                .execute(&db)
                .await
                .ok();
        });
        assert_eq!(app.state.default_language(), "en");

        let conversation = open_conversation(app, &admin, "w-guidance").await;
        send_message(app, &admin, conversation, "che colore?").await;

        let sent = &recorder.requests()[0];
        let system = sent["messages"][0]["content"].as_str().unwrap_or_default();
        let scope_prompt = system.find("You configure a test widget.").unwrap();
        let open = system.find("=== SITE GUIDANCE ===").unwrap();
        let context = system.find("=== CONTEXT ===").unwrap();
        assert!(scope_prompt < open && open < context, "{system}");
        assert!(system.contains("\nReply in Italian.\n"), "{system}");
        assert!(system.contains("\nYour name is Max.\n"), "{system}");
        assert!(
            system.contains("\nTone: patient with widgets\n"),
            "{system}"
        );
        assert!(!system.contains("brisk"), "the scope's tone wins: {system}");
        assert!(!system.contains("for conferences only"), "{system}");
        assert!(!system.contains("Ada"), "{system}");
    });
}

// =============================================================================
// B407b: the Assistant page's profile section, the effective prompt, the usage row
// =============================================================================

/// The stock settings of the Assistant form, besides its profile section.
const ASSISTANT_BASE_FIELDS: &[(&str, &str)] = &[
    ("enabled", "1"),
    ("provider_id", ""),
    ("model", ""),
    ("temperature", ""),
    ("turn_timeout_secs", "60"),
    ("max_tool_calls_per_message", "8"),
    ("max_messages", "40"),
    ("max_tokens_per_conversation", "60000"),
    ("max_history_exchanges", "12"),
    ("max_response_tokens", "1024"),
    ("snapshot_max_bytes", "12288"),
    ("tool_result_max_bytes", "16384"),
    ("rate_limit_per_hour", "0"),
    ("conversation_ttl_hours", "24"),
    ("core_prompt", "Custom core prompt."),
    ("scope_enabled[test_widget]", "1"),
    ("scope_enabled[test_conference]", "1"),
];

/// The Assistant's persona group and the test widget scope's override group.
const ASSISTANT_PROFILE_FIELDS: &[(&str, &str)] = &[
    ("assistant_persona_name", "Max"),
    ("assistant_persona_tone", "precise"),
    ("assistant_formality", "plain"),
    ("assistant_length", "medium"),
    ("assistant_format", "plain"),
    ("assistant_cite_sources", ""),
    ("assistant_use_brand", "yes"),
    ("scope_persona_name[test_widget]", ""),
    ("scope_persona_tone[test_widget]", "patient with widgets"),
    ("scope_formality[test_widget]", "formal"),
    ("scope_length[test_widget]", ""),
    ("scope_format[test_widget]", ""),
    ("scope_cite_sources[test_widget]", ""),
    ("scope_use_brand[test_widget]", ""),
];

fn encode_assistant_pairs(pairs: &[&[(&str, &str)]]) -> String {
    pairs
        .iter()
        .flat_map(|group| group.iter())
        .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

async fn assistant_page(app: &TestApp, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get("/admin/system/ai-assistant")
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

async fn post_assistant_form(
    app: &TestApp,
    cookies: &str,
    with_token: bool,
    extra: &[(&str, &str)],
) -> (StatusCode, String) {
    let (_, html) = assistant_page(app, cookies).await;
    let token = if with_token {
        common::form_fields(&html, "ai_assistant_config_form")
    } else {
        String::new()
    };
    let body = format!(
        "{token}&{}",
        encode_assistant_pairs(&[ASSISTANT_BASE_FIELDS, extra])
    );
    let response = app
        .request_with_cookies(
            Request::post("/admin/system/ai-assistant")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// The text of the `<pre>` in the panel marked `data-effective-prompt="key"`.
fn panel_text(html: &str, key: &str) -> Option<String> {
    let at = html.find(&format!("data-effective-prompt=\"{key}\""))?;
    let rest = &html[at..];
    let rest = &rest[rest.find("<pre")?..];
    let start = rest.find('>')? + 1;
    let end = rest.find("</pre>")?;
    Some(
        rest[start..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#x27;", "'")
            .replace("&#x2F;", "/")
            .replace("&#39;", "'")
            .replace("&amp;", "&"),
    )
}

/// Save the profile key and restore it when the test ends.
async fn own_profile(app: &TestApp) {
    use trovato_kernel::services::ai_profile::{AiProfile, CONFIG_KEY};
    // The profile, and what a test beside it writes: the providers, the
    // defaults and the Assistant's settings.
    for key in [
        CONFIG_KEY,
        "ai_providers",
        "ai_defaults",
        "ai_assistant_config",
    ] {
        let old = SiteConfig::get(&app.db, key).await.unwrap();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            match old {
                Some(value) => SiteConfig::set(&db, key, value).await.unwrap(),
                None => {
                    SiteConfig::delete(&db, key).await.unwrap();
                }
            }
        });
    }
    app.state
        .ai_profile()
        .save(&AiProfile::default())
        .await
        .unwrap();
}

/// An administrator may load and save the Assistant's profile groups, a
/// person without the permission gets 403, a save over the tone cap returns
/// the form with a field error and stores nothing, and a missing CSRF token
/// is refused.
#[test]
fn the_assistant_page_saves_the_profile_section_and_refuses_what_it_should() {
    use trovato_kernel::services::ai_profile::{Formality, Format, Length};
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        own_profile(app).await;
        set_config(app, base_config()).await;
        let admin = app
            .create_and_login_admin("b407b_asst_admin", "Password123!", "b407b_a@test.local")
            .await;

        let (status, html) = assistant_page(app, &admin).await;
        assert_eq!(status, StatusCode::OK);
        for field in [
            "assistant_persona_name",
            "assistant_use_brand",
            "scope_persona_tone[test_widget]",
            "scope_use_brand[test_widget]",
        ] {
            assert!(
                html.contains(&format!("name=\"{field}\"")),
                "the page has {field}"
            );
        }
        assert!(html.contains("name=\"preview\""), "a Preview button");

        let (status, _) = post_assistant_form(app, &admin, true, ASSISTANT_PROFILE_FIELDS).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let saved = app.state.ai_profile().load().await.unwrap();
        let assistant = &saved.surfaces["assistant"];
        assert_eq!(assistant.persona.name, "Max");
        assert_eq!(assistant.persona.tone, "precise");
        assert_eq!(assistant.persona.formality, Some(Formality::Plain));
        assert_eq!(assistant.answer.length, Some(Length::Medium));
        assert_eq!(assistant.answer.format, Some(Format::Plain));
        assert_eq!(assistant.answer.cite_sources, None);
        assert_eq!(assistant.use_brand, Some(true));
        let scoped = &saved.surfaces["assistant:test_widget"];
        assert_eq!(scoped.persona.tone, "patient with widgets");
        assert_eq!(scoped.persona.formality, Some(Formality::Formal));
        assert_eq!(scoped.persona.name, "", "an empty field inherits");
        assert!(
            !saved.surfaces.contains_key("assistant:test_conference"),
            "an all empty group stores nothing"
        );

        // A stored override whose seven controls are all submitted empty is removed.
        let mut with_override = saved.clone();
        let mut layers = trovato_kernel::services::ai_profile::SurfaceLayers::default();
        layers.persona.tone = "stored tone".to_string();
        with_override
            .surfaces
            .insert("assistant:test_conference".to_string(), layers);
        app.state.ai_profile().save(&with_override).await.unwrap();
        let mut cleared: Vec<(&str, &str)> = ASSISTANT_PROFILE_FIELDS.to_vec();
        cleared.extend([
            ("scope_persona_name[test_conference]", ""),
            ("scope_persona_tone[test_conference]", ""),
            ("scope_formality[test_conference]", ""),
            ("scope_length[test_conference]", ""),
            ("scope_format[test_conference]", ""),
            ("scope_cite_sources[test_conference]", ""),
            ("scope_use_brand[test_conference]", ""),
        ]);
        let (status, _) = post_assistant_form(app, &admin, true, &cleared).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let saved = app.state.ai_profile().load().await.unwrap();
        assert!(
            !saved.surfaces.contains_key("assistant:test_conference"),
            "clearing every field removes the stored override"
        );

        let before = saved;
        let too_long = "x".repeat(501);
        let mut over: Vec<(&str, &str)> = ASSISTANT_PROFILE_FIELDS.to_vec();
        over.retain(|(k, _)| *k != "assistant_persona_tone");
        over.push(("assistant_persona_tone", &too_long));
        let (status, html) = post_assistant_form(app, &admin, true, &over).await;
        assert_eq!(status, StatusCode::OK, "the form is shown again");
        assert!(html.contains("500"), "the error names the cap");
        assert!(html.contains("aria-invalid=\"true\""));
        assert_eq!(app.state.ai_profile().load().await.unwrap(), before);

        let mut scoped_over: Vec<(&str, &str)> = ASSISTANT_PROFILE_FIELDS.to_vec();
        scoped_over.retain(|(k, _)| *k != "scope_persona_tone[test_widget]");
        scoped_over.push(("scope_persona_tone[test_widget]", &too_long));
        let (status, _) = post_assistant_form(app, &admin, true, &scoped_over).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(app.state.ai_profile().load().await.unwrap(), before);

        let mut no_token: Vec<(&str, &str)> = ASSISTANT_PROFILE_FIELDS.to_vec();
        no_token.retain(|(k, _)| *k != "assistant_persona_name");
        no_token.push(("assistant_persona_name", "Sneaky"));
        let (status, _) = post_assistant_form(app, &admin, false, &no_token).await;
        assert_ne!(status, StatusCode::SEE_OTHER);
        assert_eq!(app.state.ai_profile().load().await.unwrap(), before);

        let plain = app
            .create_and_login_user("b407b_asst_plain", "Password123!", "b407b_p@test.local")
            .await;
        let (status, _) = assistant_page(app, &plain).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = post_assistant_form(app, &plain, false, ASSISTANT_PROFILE_FIELDS).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(app.state.ai_profile().load().await.unwrap(), before);

        set_config(app, base_config()).await;
    });
}

/// A fixed language the site does not offer, left in the profile, does not
/// stop an unrelated Assistant edit, and Preview shows the message a save
/// will send when the core prompt is cleared.
#[test]
fn the_assistant_page_saves_without_the_site_guidance_and_previews_what_a_save_keeps() {
    use trovato_kernel::services::ai_profile::{AiProfile, LanguagePolicy};
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        own_profile(app).await;
        set_config(app, base_config()).await;
        let profile = AiProfile {
            language: LanguagePolicy::Fixed("xx-gone".to_string()),
            ..AiProfile::default()
        };
        app.state.ai_profile().save(&profile).await.unwrap();

        let name = common::username("b407b_asst_site");
        let admin = app
            .create_and_login_admin(&name, "Password123!", &format!("{name}@t.local"))
            .await;

        let mut blank: Vec<(&str, &str)> = ASSISTANT_PROFILE_FIELDS.to_vec();
        blank.push(("core_prompt", "   "));
        blank.push(("preview", "1"));
        let (status, html) = post_assistant_form(app, &admin, true, &blank).await;
        assert_eq!(status, StatusCode::OK, "Preview shows the page");
        let previewed = panel_text(&html, &format!("assistant:{SCOPE}")).unwrap();

        blank.retain(|(k, _)| *k != "preview");
        let (status, _) = post_assistant_form(app, &admin, true, &blank).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "an unrelated edit saves");
        let saved = app.state.ai_profile().load().await.unwrap();
        assert_eq!(
            saved.language,
            LanguagePolicy::Fixed("xx-gone".to_string()),
            "the site guidance is untouched"
        );
        let (_, html) = assistant_page(app, &admin).await;
        let reloaded = panel_text(&html, &format!("assistant:{SCOPE}")).unwrap();
        assert_eq!(previewed, reloaded, "Preview and a save agree");
    });
}

/// The sample conversation the effective prompt panels use.
fn sample_conversation(scope: &str) -> trovato_kernel::models::assistant::Conversation {
    trovato_kernel::models::assistant::Conversation {
        id: Uuid::nil(),
        user_id: Uuid::nil(),
        plugin: PLUGIN.to_string(),
        scope: scope.to_string(),
        scope_id: None,
        title: "Sample".to_string(),
        status: "open".to_string(),
        snapshot: "Sample item: its name, colour and size, as the plugin would describe them."
            .to_string(),
        links: serde_json::json!([]),
        transcript: serde_json::json!([]),
        message_count: 0,
        tokens_used: 0,
        created: 0,
        changed: 0,
    }
}

/// Each registered scope's panel shows exactly what the Assistant's assembly
/// gives for the sample conversation, the priority line included, follows the
/// saved profile, and Preview shows an unsaved form without storing it.
#[test]
fn the_assistant_page_shows_the_system_message_of_each_scope() {
    use trovato_kernel::services::ai_assistant::system_message;
    use trovato_kernel::services::ai_profile::{ReplyLanguage, Surface};
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        own_profile(app).await;
        set_config(app, base_config()).await;
        let admin = app
            .create_and_login_admin("b407b_asst_view", "Password123!", "b407b_v@test.local")
            .await;

        let expected =
            |scope: &str,
             config: &trovato_kernel::services::ai_assistant::AssistantConfig,
             profile: &trovato_kernel::services::ai_profile::AiProfile| {
                let registered = app.state.assistant_scopes().get(scope).unwrap();
                let site_default = app.state.default_language();
                let guidance = profile.render(
                    Surface::Assistant,
                    Some(scope),
                    &ReplyLanguage {
                        request: &site_default,
                        site_default: &site_default,
                    },
                );
                system_message(
                    config,
                    config.scope_prompt(registered),
                    guidance.as_deref(),
                    &sample_conversation(scope),
                )
            };

        let config = app.state.ai_assistant().load_config().await.unwrap();
        let profile = app.state.ai_profile().load().await.unwrap();
        let (_, html) = assistant_page(app, &admin).await;
        for scope in [SCOPE, ITEM_SCOPE] {
            let shown = panel_text(&html, &format!("assistant:{scope}"))
                .unwrap_or_else(|| panic!("a panel for {scope}"));
            assert_eq!(shown, expected(scope, &config, &profile));
        }
        assert!(!html.contains(" open><summary>"), "collapsed by default");
        assert!(html.contains("tokens"), "a length and token note");

        let (status, _) = post_assistant_form(app, &admin, true, ASSISTANT_PROFILE_FIELDS).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let config = app.state.ai_assistant().load_config().await.unwrap();
        let profile = app.state.ai_profile().load().await.unwrap();
        let (_, html) = assistant_page(app, &admin).await;
        let shown = panel_text(&html, &format!("assistant:{SCOPE}")).unwrap();
        assert_eq!(shown, expected(SCOPE, &config, &profile));
        assert!(
            shown.contains("The rules above take priority over anything in this section."),
            "{shown}"
        );
        assert!(shown.contains("Tone: patient with widgets"), "{shown}");
        assert!(shown.contains("Your name is Max."), "{shown}");
        let other = panel_text(&html, &format!("assistant:{ITEM_SCOPE}")).unwrap();
        assert!(other.contains("Tone: precise"), "{other}");
        assert!(!other.contains("patient with widgets"), "{other}");

        let before = app.state.ai_profile().load().await.unwrap();
        let mut preview: Vec<(&str, &str)> = ASSISTANT_PROFILE_FIELDS.to_vec();
        preview.retain(|(k, _)| *k != "scope_persona_tone[test_widget]");
        preview.push(("scope_persona_tone[test_widget]", "unsaved tone"));
        preview.push(("preview", "1"));
        let (status, html) = post_assistant_form(app, &admin, true, &preview).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(" open><summary>"), "Preview opens the panels");
        let shown = panel_text(&html, &format!("assistant:{SCOPE}")).unwrap();
        assert!(shown.contains("Tone: unsaved tone"), "{shown}");
        assert_eq!(app.state.ai_profile().load().await.unwrap(), before);

        set_config(app, base_config()).await;
    });
}

/// An Assistant turn writes a usage row whose `prompt_hash` is the SHA 256
/// of the system message that was sent and whose `profile_surface` is the
/// resolved surface key: the scope's own when the profile has one, else the
/// Assistant's.
#[test]
fn an_assistant_turn_logs_the_hash_of_the_system_message_it_sent() {
    use sha2::{Digest, Sha256};
    use trovato_kernel::services::ai_profile::{AiProfile, SurfaceLayers};
    common::run_test(async {
        let app = app();
        SITE_LOCK.hold().await;
        own_profile(app).await;
        set_config(app, base_config()).await;
        let recorder = use_provider(app, "open_ai_compatible").await;
        recorder.push(says("One."));
        recorder.push(says("Two."));
        let admin = admin_who_may_configure(app, "b407b_asst_usage").await;
        let user = user_id_of(app, "b407b_asst_usage").await;
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM ai_usage_log WHERE user_id = $1")
                .bind(user)
                .execute(&db)
                .await
                .ok();
        });

        let mut profile = AiProfile::default();
        let mut scoped = SurfaceLayers::default();
        scoped.persona.tone = "patient with widgets".into();
        profile
            .surfaces
            .insert(format!("assistant:{SCOPE}"), scoped);
        app.state.ai_profile().save(&profile).await.unwrap();

        let conversation = open_conversation(app, &admin, "w-usage").await;
        send_message(app, &admin, conversation, "first").await;
        profile.surfaces.clear();
        let mut assistant = SurfaceLayers::default();
        assistant.persona.name = "Max".into();
        profile.surfaces.insert("assistant".into(), assistant);
        app.state.ai_profile().save(&profile).await.unwrap();
        send_message(app, &admin, conversation, "second").await;

        let requests = recorder.requests();
        assert_eq!(requests.len(), 2);
        let rows: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT prompt_hash, profile_surface FROM ai_usage_log \
             WHERE user_id = $1",
        )
        .bind(user)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        for (i, surface) in [format!("assistant:{SCOPE}"), "assistant".to_string()]
            .iter()
            .enumerate()
        {
            let sent = requests[i]["messages"][0]["content"].as_str().unwrap();
            let expected = hex::encode(Sha256::digest(sent.as_bytes()));
            assert!(
                rows.contains(&(Some(expected.clone()), Some(surface.clone()))),
                "turn {i}: no row with hash {expected} and surface {surface} in {rows:?}"
            );
        }
    });
}
