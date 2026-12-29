#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A plugin exposes an operation to machines as a tool (B419e).
//!
//! Drives the real `plugins/test_plugin_api` wasm: its `tap_tools` declares
//! `test_plugin_api_list_notes` (a read) and `test_plugin_api_write_note` (a
//! write). They run through the one invoker, so the JSON API, MCP and the
//! Assistant see them with the same schema, access checks, write policy and
//! audit as a kernel tool.
//!
//! `test_plugin_api` is `default_enabled = false`, so this file installs it and
//! builds its own `TestApp`.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::TestApp;
use serde_json::{Value, json};
use trovato_kernel::models::api_token::ApiToken;
use trovato_kernel::tools::{Channel, Mode, Principal, ToolError, catalog, invoke};
use uuid::Uuid;

const PLUGIN: &str = "test_plugin_api";
const WRITE: &str = "test_plugin_api_write_note";
const LIST: &str = "test_plugin_api_list_notes";
const PERM_WRITE: &str = "write test notes";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &[PLUGIN],
                build_app(),
            ))
        })
        .join()
        .expect("plugin tools fixture app init thread panicked")
    })
}

/// A second app, for the one test that disables the plugin: the tests of this
/// file run in parallel, and flipping the plugin on the shared app would take its
/// tools away from the others mid call.
static ISOLATED: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn isolated_app() -> &'static TestApp {
    ISOLATED.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &[PLUGIN],
                build_app(),
            ))
        })
        .join()
        .expect("isolated plugin tools app init thread panicked")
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
    TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await
}

async fn token(app: &TestApp, user: Uuid) -> (Uuid, String) {
    let (row, raw) = ApiToken::create(
        &app.db,
        user,
        "plugin tools test",
        &trovato_kernel::auth_scope::TokenGrant::full(),
    )
    .await
    .unwrap();
    let pool = app.db.clone();
    let id = row.id;
    common::defer_cleanup(move || async move {
        let _ = ApiToken::delete(&pool, id, user).await;
        let _ = sqlx::query("DELETE FROM tool_invocation WHERE user_id = $1")
            .bind(user)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM tool_proposal WHERE user_id = $1 OR decided_by = $1")
            .bind(user)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM tpa_notes WHERE user_id = $1")
            .bind(user)
            .execute(&pool)
            .await;
    });
    (id, raw)
}

async fn call(
    app: &TestApp,
    method: &str,
    path: &str,
    raw: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {raw}"))
        .header(
            "x-forwarded-for",
            format!("10.79.{}.{}", Uuid::new_v4().as_u128() % 250, 9),
        );
    let request = match body {
        Some(b) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            builder.body(Body::from(b.to_string())).unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.request(request).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8_000_000).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn note_count(app: &TestApp, user: Uuid, slug: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM tpa_notes WHERE user_id = $1 AND slug = $2")
        .bind(user)
        .bind(slug)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn writer(app: &TestApp, prefix: &str) -> (Uuid, String) {
    common::user_holding(app, prefix, &[PERM_WRITE, "access content"]).await
}

#[test]
fn a_plugin_read_tool_runs_through_the_invoker_on_the_json_api() {
    common::run_test(async {
        let app = app();
        let (user, _) = writer(app, "pt_reader").await;
        let (_, raw) = token(app, user).await;
        sqlx::query(
            "INSERT INTO tpa_notes (user_id, slug, text, method) VALUES ($1, 'a', 'hello', 'x')",
        )
        .bind(user)
        .execute(&app.db)
        .await
        .unwrap();

        let (status, body) = call(
            app,
            "POST",
            &format!("/api/v1/tools/{LIST}"),
            &raw,
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let rows = body["notes"].as_array().expect("notes").clone();
        assert_eq!(rows.len(), 1, "{body}");
        assert_eq!(rows[0]["slug"], "a");

        // The call is on the record, like a kernel tool's.
        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tool_invocation WHERE user_id = $1 AND tool = $2 AND outcome = 'ok'",
        )
        .bind(user)
        .bind(LIST)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(audited, 1);
    });
}

#[test]
fn a_plugin_tool_is_listed_with_the_same_schema_on_every_surface() {
    common::run_test(async {
        let app = app();
        let (user, _) = writer(app, "pt_list").await;
        let (id, raw) = token(app, user).await;

        let principal = Principal::api_token(user, id);
        let catalogued = catalog(&app.state, &principal).await.unwrap();
        let from_catalog = catalogued
            .iter()
            .find(|t| t.name == WRITE)
            .expect("the plugin's tool is in the catalog");
        assert_eq!(from_catalog.permission, PERM_WRITE);

        let (status, body) = call(app, "GET", "/api/v1/tools", &raw, None).await;
        assert_eq!(status, StatusCode::OK);
        let listed = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == WRITE)
            .expect("the JSON API lists it");
        assert_eq!(listed["input_schema"], from_catalog.input_schema);
        assert_eq!(listed["output_schema"], from_catalog.output_schema);

        // MCP's `tools/list` is a projection of the same catalog.
        let mcp = trovato_mcp_list(app, &principal).await;
        let on_mcp = mcp.iter().find(|t| t.name == WRITE).expect("MCP lists it");
        assert_eq!(on_mcp.input_schema, from_catalog.input_schema);
        assert_eq!(on_mcp.effect, from_catalog.effect);
    });
}

/// What the MCP server lists for a caller: the kernel's catalog, which is the
/// one thing its `tools/list` projects.
async fn trovato_mcp_list(
    app: &TestApp,
    principal: &Principal,
) -> Vec<trovato_kernel::tools::ToolDescriptor> {
    catalog(&app.state, principal).await.unwrap()
}

#[test]
fn a_plugin_write_over_mcp_becomes_a_proposal_that_applies_through_the_review_page() {
    common::run_test(async {
        let app = app();
        let (user, _) = writer(app, "pt_mcp").await;
        let (id, _) = token(app, user).await;
        let principal = Principal::api_token(user, id);

        let admin_name = common::username("pt_admin");
        app.create_test_admin(
            &admin_name,
            "test-password-123",
            &format!("{admin_name}@example.com"),
        )
        .await;
        let admin = common::user_id_of(app, &admin_name).await;
        let admin_cookies = app.login(&admin_name, "test-password-123").await;
        token(app, admin).await;

        let proposed = invoke(
            &app.state,
            &principal,
            Channel::Mcp,
            WRITE,
            json!({"slug": "mcp-note", "text": "from mcp"}),
            Mode::Execute,
        )
        .await
        .unwrap()
        .into_value();
        let proposal = proposed["proposal_id"].as_str().expect("a proposal");
        assert!(
            proposed["summary"].as_str().unwrap().contains("mcp-note"),
            "{proposed}"
        );
        assert_eq!(
            note_count(app, user, "mcp-note").await,
            0,
            "describe changed nothing"
        );
        assert_eq!(note_count(app, admin, "mcp-note").await, 0);

        // A person applies it at the review page.
        let page = app
            .request_with_cookies(
                Request::get(format!("/admin/proposals/{proposal}"))
                    .body(Body::empty())
                    .unwrap(),
                &admin_cookies,
            )
            .await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = String::from_utf8_lossy(&to_bytes(page.into_body(), 8_000_000).await.unwrap())
            .to_string();
        let form = common::form_fields(&html, "proposal_apply_form");
        let applied = app
            .request_with_cookies(
                Request::post(format!("/admin/proposals/{proposal}/apply"))
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(form))
                    .unwrap(),
                &admin_cookies,
            )
            .await;
        assert!(applied.status().is_redirection(), "{}", applied.status());
        let state: String =
            sqlx::query_scalar("SELECT state FROM tool_proposal WHERE id = $1::uuid")
                .bind(proposal)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(state, "applied");
        // The write ran as the person who applied it.
        assert_eq!(note_count(app, admin, "mcp-note").await, 1);
    });
}

#[test]
fn the_assistant_channel_proposes_a_plugin_write_too() {
    common::run_test(async {
        let app = app();
        let (user, _) = writer(app, "pt_assist").await;
        let outcome = invoke(
            &app.state,
            &Principal::session(user),
            Channel::Assistant,
            WRITE,
            json!({"slug": "assist-note", "text": "x"}),
            Mode::Execute,
        )
        .await
        .unwrap()
        .into_value();
        assert!(outcome["proposal_id"].is_string(), "{outcome}");
        assert_eq!(note_count(app, user, "assist-note").await, 0);
        token(app, user).await; // cleanup of the rows this user leaves
    });
}

#[test]
fn a_plugin_tool_obeys_its_permission_and_its_input_schema() {
    common::run_test(async {
        let app = app();
        let (plain, _) = common::user_holding(app, "pt_plain", &["access content"]).await;
        let (_, raw) = token(app, plain).await;
        let (status, _) = call(
            app,
            "POST",
            &format!("/api/v1/tools/{WRITE}"),
            &raw,
            Some(json!({"slug": "n", "text": "t"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (user, _) = writer(app, "pt_schema").await;
        let (id, _) = token(app, user).await;
        let refused = invoke(
            &app.state,
            &Principal::api_token(user, id),
            Channel::Api,
            WRITE,
            json!({"text": "no slug", "unknown": 1}),
            Mode::Execute,
        )
        .await;
        assert!(
            matches!(refused, Err(ToolError::InvalidInput { .. })),
            "{refused:?}"
        );
    });
}

#[test]
fn disabling_a_plugin_removes_its_tools_without_a_restart() {
    common::run_test(async {
        let app = isolated_app();
        let (user, _) = writer(app, "pt_live").await;
        let (_, raw) = token(app, user).await;
        let names = |body: &Value| -> Vec<String> {
            body["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect()
        };

        let (_, body) = call(app, "GET", "/api/v1/tools", &raw, None).await;
        assert!(names(&body).contains(&WRITE.to_string()));
        let before = app.state.plugin_tools().change_count();

        app.state.set_plugin_enabled(PLUGIN, false);
        let (_, body) = call(app, "GET", "/api/v1/tools", &raw, None).await;
        assert!(
            !names(&body)
                .iter()
                .any(|n| n.starts_with("test_plugin_api_"))
        );
        let (status, _) = call(app, "GET", &format!("/api/v1/tools/{WRITE}"), &raw, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(
            app,
            "POST",
            &format!("/api/v1/tools/{LIST}"),
            &raw,
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(app.state.plugin_tools().change_count() > before);

        app.state.set_plugin_enabled(PLUGIN, true);
        let (_, body) = call(app, "GET", "/api/v1/tools", &raw, None).await;
        assert!(names(&body).contains(&WRITE.to_string()));
    });
}

#[test]
fn a_write_tool_answers_describe_without_changing_anything() {
    common::run_test(async {
        let app = app();
        let (user, _) = writer(app, "pt_describe").await;
        let (id, _) = token(app, user).await;
        let out = invoke(
            &app.state,
            &Principal::api_token(user, id),
            Channel::Api,
            WRITE,
            json!({"slug": "dry", "text": "t"}),
            Mode::Describe,
        )
        .await
        .unwrap()
        .into_value();
        assert!(out["summary"].as_str().unwrap().contains("dry"), "{out}");
        assert_eq!(note_count(app, user, "dry").await, 0);
    });
}
