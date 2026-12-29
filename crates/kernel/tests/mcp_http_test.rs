#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The site serves MCP itself, over Streamable HTTP at `/mcp` (B419f).
//!
//! Every test here talks real HTTP to a running app, with rmcp's own client (or
//! plain requests where the subject is the wire): there is no in process
//! shortcut to the handler. The app carries the `test_plugin_api` plugin, so a
//! plugin write tool (`test_plugin_api_write_note`) is there to propose.
//!
//! `test_plugin_api` is `default_enabled = false`, so this file installs it.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, header};
use common::{Served, TestApp};
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};
use trovato_kernel::auth_scope::{Scope, TokenGrant};
use trovato_kernel::models::api_token::ApiToken;
use uuid::Uuid;

const PLUGIN: &str = "test_plugin_api";
const WRITE: &str = "test_plugin_api_write_note";
const EDITOR: &[&str] = &[
    "access content",
    "search content",
    "create page content",
    "edit any content",
    "delete any content",
    "write test notes",
];

struct Fixture {
    app: TestApp,
    served: Served,
}

fn fixture_cell(
    cell: &'static std::sync::OnceLock<Fixture>,
    config: fn(&mut trovato_kernel::Config),
) -> &'static Fixture {
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &[PLUGIN],
                async move {
                    trovato_test_utils::env::load_dotenv();
                    let database_url =
                        std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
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
                    let app = TestApp::with_config(|c| {
                        if std::env::var_os("PLUGINS_DIR").is_none() {
                            c.plugins_dirs = vec![common::project_root().join("plugins")];
                        }
                        config(c);
                    })
                    .await;
                    let served = app.serve().await;
                    Fixture { app, served }
                },
            ))
        })
        .join()
        .expect("fixture init thread panicked")
    })
}

static MAIN: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();
/// For the test that turns the plugin off and on: the others would lose its
/// tool mid call.
static ISOLATED: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();
/// A second instance on the same Redis and database.
static SECOND: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();

fn main_fixture() -> &'static Fixture {
    fixture_cell(&MAIN, |_| {})
}

/// A user holding `permissions` and a token for them with `grant`, both
/// removed when the test ends.
async fn user_and_token(app: &TestApp, prefix: &str, grant: &TokenGrant) -> (Uuid, Uuid, String) {
    let (user, _) = common::user_holding(app, prefix, EDITOR).await;
    let (id, raw) = mint(app, user, grant).await;
    (user, id, raw)
}

async fn mint(app: &TestApp, user: Uuid, grant: &TokenGrant) -> (Uuid, String) {
    let (row, raw) = ApiToken::create(&app.db, user, "mcp http test", grant)
        .await
        .unwrap();
    let pool = app.db.clone();
    let id = row.id;
    common::defer_cleanup(move || async move {
        let _ = ApiToken::delete(&pool, id, user).await;
        for sql in [
            "DELETE FROM tool_invocation WHERE user_id = $1",
            "DELETE FROM tool_proposal WHERE user_id = $1 OR decided_by = $1",
            "DELETE FROM tpa_notes WHERE user_id = $1",
        ] {
            let _ = sqlx::query(sql).bind(user).execute(&pool).await;
        }
    });
    (id, raw)
}

/// A client counting `tools/list_changed` notifications.
#[derive(Clone, Default)]
struct Counting(Arc<AtomicUsize>);

impl rmcp::ClientHandler for Counting {
    async fn on_tool_list_changed(
        &self,
        _context: rmcp::service::NotificationContext<rmcp::RoleClient>,
    ) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

type Client = rmcp::service::RunningService<rmcp::RoleClient, Counting>;

async fn connect(served: &Served, raw: &str) -> (Client, Arc<AtomicUsize>) {
    let handler = Counting::default();
    let seen = handler.0.clone();
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!("{}/mcp", served.base_url))
            .auth_header(raw),
    );
    let client = handler
        .serve(transport)
        .await
        .expect("the client initializes");
    (client, seen)
}

async fn tool_names(client: &Client) -> Vec<String> {
    let mut names: Vec<String> = client
        .list_all_tools()
        .await
        .expect("tools/list")
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    names.sort();
    names
}

fn http() -> reqwest::Client {
    reqwest::Client::new()
}

fn initialize_body(version: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": {"name": "mcp-http-test", "version": "1"}
        }
    })
}

/// The JSON-RPC message in a response that is plain JSON or an event stream.
fn message_of(body: &str) -> Value {
    if let Ok(value) = serde_json::from_str(body) {
        return value;
    }
    body.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .find(|v| v.get("result").is_some() || v.get("error").is_some())
        .unwrap_or_else(|| panic!("no JSON-RPC message in {body:?}"))
}

#[test]
fn no_credential_gets_401_with_a_bearer_challenge() {
    common::run_test(async {
        let fx = main_fixture();
        let url = format!("{}/mcp", fx.served.base_url);
        for authorization in [None, Some("Bearer not-a-real-token"), Some("Basic abc")] {
            let mut request = http()
                .post(&url)
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .body(initialize_body("2025-11-25").to_string());
            if let Some(value) = authorization {
                request = request.header("authorization", value);
            }
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), 401, "{authorization:?}");
            let challenge = response
                .headers()
                .get("www-authenticate")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            assert!(challenge.starts_with("Bearer"), "{challenge:?}");
        }
    });
}

#[test]
fn a_foreign_origin_is_refused_and_the_site_s_own_is_not() {
    common::run_test(async {
        let fx = main_fixture();
        let (_, _, raw) = user_and_token(&fx.app, "mcp_origin", &TokenGrant::full()).await;
        let url = format!("{}/mcp", fx.served.base_url);
        let post = |origin: Option<&str>| {
            let mut request = http()
                .post(&url)
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {raw}"))
                .body(initialize_body("2025-11-25").to_string());
            if let Some(origin) = origin {
                request = request.header("origin", origin);
            }
            request.send()
        };
        for origin in [
            "https://evil.example",
            "null",
            "http://localhost.evil.example",
        ] {
            let response = post(Some(origin)).await.unwrap();
            assert_eq!(response.status(), 403, "{origin}");
        }
        let site = fx.app.state.runtime().site_url.clone();
        assert_eq!(post(Some(&site)).await.unwrap().status(), 200);
        assert_eq!(post(None).await.unwrap().status(), 200);
    });
}

#[test]
fn tools_list_follows_the_token_s_grant_and_allowlist() {
    common::run_test(async {
        let fx = main_fixture();
        let app = &fx.app;
        let (user, _) = common::user_holding(app, "mcp_list", EDITOR).await;
        let (_, write_raw) = mint(app, user, &TokenGrant::new(&[Scope::ContentWrite])).await;
        let (_, read_raw) = mint(app, user, &TokenGrant::new(&[Scope::ContentRead])).await;
        let (_, full_raw) = mint(app, user, &TokenGrant::full()).await;
        let (_, allow_raw) = mint(
            app,
            user,
            &TokenGrant::full().tools(&["item_get", "content_type_list"]),
        )
        .await;

        let (full, _) = connect(&fx.served, &full_raw).await;
        let (write, _) = connect(&fx.served, &write_raw).await;
        let (read, _) = connect(&fx.served, &read_raw).await;
        let (allow, _) = connect(&fx.served, &allow_raw).await;

        let full_names = tool_names(&full).await;
        let write_names = tool_names(&write).await;
        let read_names = tool_names(&read).await;
        let allow_names = tool_names(&allow).await;

        // The write scope lists the content writes, but not a plugin's tool,
        // which needs `full`.
        assert!(
            write_names.contains(&"item_create".to_string()),
            "{write_names:?}"
        );
        assert!(!write_names.contains(&WRITE.to_string()), "{write_names:?}");
        assert!(full_names.contains(&WRITE.to_string()), "{full_names:?}");
        // The read scope lists reads only.
        assert!(
            read_names.contains(&"item_get".to_string()),
            "{read_names:?}"
        );
        assert!(
            !read_names.contains(&"item_create".to_string()),
            "{read_names:?}"
        );
        assert!(read_names.len() < write_names.len());
        let read_tools = read.list_all_tools().await.unwrap();
        for tool in &read_tools {
            let annotations = tool.annotations.as_ref().expect("annotations");
            assert_eq!(annotations.read_only_hint, Some(true), "{}", tool.name);
            assert_eq!(annotations.open_world_hint, Some(false), "{}", tool.name);
        }
        // The allowlist is exactly what it names.
        assert_eq!(allow_names, vec!["content_type_list", "item_get"]);

        // Titles, schemas on both sides, and the write's own annotations.
        let tools = write.list_all_tools().await.unwrap();
        let create = tools.iter().find(|t| t.name == "item_create").unwrap();
        assert!(create.title.is_some());
        assert!(create.output_schema.is_some());
        assert!(!create.input_schema.is_empty());
        let annotations = create.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(false));
        assert_eq!(annotations.idempotent_hint, Some(false));
        assert_eq!(annotations.open_world_hint, Some(false));
        assert!(annotations.destructive_hint.is_some());

        for client in [full, write, read, allow] {
            let _ = client.cancel().await;
        }
    });
}

#[test]
fn a_read_returns_structured_content_and_every_call_is_audited_on_channel_mcp() {
    common::run_test(async {
        let fx = main_fixture();
        let (user, _, raw) = user_and_token(&fx.app, "mcp_audit", &TokenGrant::full()).await;
        let (client, _) = connect(&fx.served, &raw).await;
        let result = client
            .call_tool(
                CallToolRequestParams::new("content_type_list")
                    .with_arguments(serde_json::Map::new()),
            )
            .await
            .expect("tools/call");
        assert!(result.structured_content.is_some(), "{result:?}");
        // A call that fails still leaves its row.
        let refused = client
            .call_tool(CallToolRequestParams::new("item_get").with_arguments(
                serde_json::Map::from_iter([("id".to_string(), json!("not-a-uuid"))]),
            ))
            .await;
        assert!(refused.is_err() || refused.unwrap().is_error == Some(true));
        let _ = client.cancel().await;

        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT tool, channel FROM tool_invocation WHERE user_id = $1 ORDER BY tool",
        )
        .bind(user)
        .fetch_all(&fx.app.db)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.iter().all(|(_, channel)| channel == "mcp"), "{rows:?}");
        assert_eq!(rows[0].0, "content_type_list");
        assert_eq!(rows[1].0, "item_get");
    });
}

async fn note_count(app: &TestApp, user: Uuid, slug: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM tpa_notes WHERE user_id = $1 AND slug = $2")
        .bind(user)
        .bind(slug)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[test]
fn a_write_over_mcp_is_a_proposal_that_changes_nothing_until_a_person_applies_it() {
    common::run_test(async {
        let fx = main_fixture();
        let app = &fx.app;
        // Even a token with `apply` on gets a proposal on MCP.
        let (user, _, raw) = user_and_token(app, "mcp_prop", &TokenGrant::full().apply(true)).await;
        let admin_name = common::username("mcp_prop_admin");
        app.create_test_admin(
            &admin_name,
            "test-password-123",
            &format!("{admin_name}@example.com"),
        )
        .await;
        let admin = common::user_id_of(app, &admin_name).await;
        let admin_cookies = app.login(&admin_name, "test-password-123").await;
        mint(app, admin, &TokenGrant::full()).await; // cleanup of the admin's rows

        let (client, _) = connect(&fx.served, &raw).await;
        let result = client
            .call_tool(CallToolRequestParams::new(WRITE).with_arguments(
                serde_json::Map::from_iter([
                    ("slug".to_string(), json!("http-note")),
                    ("text".to_string(), json!("from mcp")),
                ]),
            ))
            .await
            .expect("tools/call");
        let _ = client.cancel().await;
        let receipt = result.structured_content.expect("a receipt");
        let proposal = receipt["proposal_id"].as_str().expect("a proposal id");
        assert_eq!(note_count(app, user, "http-note").await, 0);
        assert_eq!(note_count(app, admin, "http-note").await, 0);

        let page = app
            .request_with_cookies(
                Request::get(format!("/admin/proposals/{proposal}"))
                    .body(Body::empty())
                    .unwrap(),
                &admin_cookies,
            )
            .await;
        assert_eq!(page.status(), 200);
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
        assert_eq!(note_count(app, admin, "http-note").await, 1);
        assert_eq!(note_count(app, user, "http-note").await, 0);
    });
}

#[test]
fn a_revoked_token_fails_on_the_next_call() {
    common::run_test(async {
        let fx = main_fixture();
        let (user, id, raw) = user_and_token(&fx.app, "mcp_revoke", &TokenGrant::full()).await;
        let (client, _) = connect(&fx.served, &raw).await;
        assert!(!tool_names(&client).await.is_empty());
        assert!(ApiToken::delete(&fx.app.db, id, user).await.unwrap());
        let after = client.list_all_tools().await;
        assert!(after.is_err(), "a revoked token must not list tools");
        let _ = client.cancel().await;
        // And a new connection with it is refused outright.
        let response = http()
            .post(format!("{}/mcp", fx.served.base_url))
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {raw}"))
            .body(initialize_body("2025-11-25").to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
    });
}

#[test]
fn list_changed_arrives_when_a_plugin_is_disabled_and_enabled() {
    common::run_test(async {
        let fx = fixture_cell(&ISOLATED, |_| {});
        let (_, _, raw) = user_and_token(&fx.app, "mcp_changed", &TokenGrant::full()).await;
        let (client, seen) = connect(&fx.served, &raw).await;
        assert!(tool_names(&client).await.contains(&WRITE.to_string()));

        async fn wait_for(seen: &AtomicUsize, at_least: usize) {
            for _ in 0..80 {
                if seen.load(Ordering::SeqCst) >= at_least {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            panic!(
                "no list_changed notification (saw {})",
                seen.load(Ordering::SeqCst)
            );
        }

        fx.app.state.set_plugin_enabled(PLUGIN, false);
        wait_for(&seen, 1).await;
        assert!(!tool_names(&client).await.contains(&WRITE.to_string()));

        fx.app.state.set_plugin_enabled(PLUGIN, true);
        wait_for(&seen, 2).await;
        assert!(tool_names(&client).await.contains(&WRITE.to_string()));
        let _ = client.cancel().await;
    });
}

#[test]
fn list_changed_arrives_when_the_user_s_roles_change() {
    common::run_test(async {
        let fx = main_fixture();
        let app = &fx.app;
        let (user, _) = common::user_holding(app, "mcp_roles", &["access content"]).await;
        let (_, raw) = mint(app, user, &TokenGrant::full()).await;
        let (client, seen) = connect(&fx.served, &raw).await;
        let before = tool_names(&client).await;
        assert!(!before.contains(&"stage_publish".to_string()), "{before:?}");

        common::grant_via_role(app, user, &["publish stages"]).await;
        app.state.permissions().invalidate_user(user);
        for _ in 0..80 {
            if seen.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert!(
            seen.load(Ordering::SeqCst) > 0,
            "no list_changed after a role change"
        );
        assert!(
            tool_names(&client)
                .await
                .contains(&"stage_publish".to_string())
        );
        let _ = client.cancel().await;
    });
}

#[test]
fn a_session_survives_being_served_by_a_second_instance_on_the_same_redis() {
    common::run_test(async {
        let first = main_fixture();
        let second = fixture_cell(&SECOND, |_| {});
        let (_, _, raw) = user_and_token(&first.app, "mcp_sess", &TokenGrant::full()).await;
        let one = format!("{}/mcp", first.served.base_url);
        let two = format!("{}/mcp", second.served.base_url);
        let headers = |request: reqwest::RequestBuilder| {
            request
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {raw}"))
        };

        // A client that negotiates a revision with sessions.
        let response = headers(http().post(&one))
            .body(initialize_body("2025-11-25").to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let session = response
            .headers()
            .get("mcp-session-id")
            .expect("a session id")
            .to_str()
            .unwrap()
            .to_string();
        let _ = response.text().await;
        let initialized = headers(http().post(&one))
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", "2025-11-25")
            .body(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string())
            .send()
            .await
            .unwrap();
        assert!(
            initialized.status().is_success(),
            "{}",
            initialized.status()
        );

        // The other instance has never seen this session.
        let listed = headers(http().post(&two))
            .header("mcp-session-id", &session)
            .header("mcp-protocol-version", "2025-11-25")
            .body(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(listed.status(), 200);
        let message = message_of(&listed.text().await.unwrap());
        let tools = message["result"]["tools"].as_array().expect("tools");
        assert!(tools.iter().any(|t| t["name"] == "item_get"), "{message}");

        // A session id nobody issued is unknown to every instance.
        let unknown = headers(http().post(&two))
            .header("mcp-session-id", "00000000000000000000000000000000")
            .header("mcp-protocol-version", "2025-11-25")
            .body(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(unknown.status(), 404);
    });
}

#[test]
fn resources_are_listed_and_read_over_mcp() {
    common::run_test(async {
        let fx = main_fixture();
        let (_, _, raw) = user_and_token(&fx.app, "mcp_res", &TokenGrant::full()).await;

        let (client, _) = connect(&fx.served, &raw).await;
        let listed = client.list_all_resources().await.unwrap();
        let uris: Vec<&str> = listed.iter().map(|r| r.uri.as_str()).collect();
        assert!(uris.contains(&"trovato://site-config"), "{uris:?}");
        let read = client
            .read_resource(rmcp::model::ReadResourceRequestParams::new(
                "trovato://content-types",
            ))
            .await
            .unwrap();
        assert!(!read.contents.is_empty());
        let _ = client.cancel().await;
    });
}

#[test]
fn mcp_lists_what_the_json_api_lists_and_refuses_what_the_user_may_not_call() {
    common::run_test(async {
        let fx = main_fixture();
        let app = &fx.app;
        let (user, _) = common::user_holding(app, "mcp_parity", &["access content"]).await;
        let (_, raw) = mint(app, user, &TokenGrant::full()).await;

        let response = app
            .request(
                Request::get("/api/v1/tools")
                    .header(header::AUTHORIZATION, format!("Bearer {raw}"))
                    .header("x-forwarded-for", "10.79.3.4")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), 200);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8_000_000).await.unwrap())
                .unwrap();
        let mut api: Vec<String> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        api.sort();

        let (client, _) = connect(&fx.served, &raw).await;
        assert_eq!(tool_names(&client).await, api);

        // A tool the user may not call is not there to call.
        assert!(!api.contains(&"stage_list".to_string()), "{api:?}");
        let refused = client
            .call_tool(
                CallToolRequestParams::new("stage_list").with_arguments(serde_json::Map::new()),
            )
            .await;
        assert!(
            format!("{refused:?}").contains("permission denied"),
            "{refused:?}"
        );
        let _ = client.cancel().await;
    });
}
