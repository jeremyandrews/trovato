#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The AI search endpoints answer the canonical Scolta bundle.
//!
//! The bundle (scolta-php `v1.4.0`, `assets/js/scolta.js`) sends its own request
//! shapes and reads `{terms, expand_primary_weight}`, `{summary}` and
//! `{response, remaining}`, with `degraded` for a stage that is off or refused.
//! The endpoints were shaped for the forked script, so the bundle could not
//! talk to them. The fixtures in `tests/fixtures/scolta-contract/` are the
//! contract; `docs/design/scolta-in-core.md` says where each field comes from.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::post;
use common::{TestApp, run_test, shared_app};
use serde_json::Value;
use trovato_kernel::models::SiteConfig;
use trovato_kernel::models::{CreateItem, stage::LIVE_STAGE_ID};
use trovato_kernel::search::SearchSettings;
use trovato_kernel::services::ai_token_budget::{DEFAULT_ANONYMOUS_TOKEN_LIMIT, UsageLogEntry};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// One test at a time: they all rewrite the site's provider and search keys.
/// The turn is held across processes, and shared by every test file that
/// changes the AI settings (`SiteLock` "ai_settings").
static LOCK: common::SiteLock = common::SiteLock::new("ai_settings");

const SITE_KEYS: [&str; 4] = ["ai_providers", "ai_defaults", "search", "ai_token_budgets"];
const PROVIDER: &str = "scolta-contract-stub";

struct Stub {
    captured: StdMutex<Vec<Value>>,
}

impl Stub {
    fn bodies(&self) -> Vec<Value> {
        self.captured.lock().unwrap().clone()
    }
}

/// A loopback Anthropic shaped provider. It answers an expansion prompt with a
/// JSON array of terms and anything else with a sentence.
async fn serve_stub() -> (String, Arc<Stub>) {
    let stub = Arc::new(Stub {
        captured: StdMutex::new(Vec::new()),
    });
    let captured = Arc::clone(&stub);
    let app = axum::Router::new().route(
        "/messages",
        post(move |body: String| {
            let captured = Arc::clone(&captured);
            async move {
                let request: Value = serde_json::from_str(&body).unwrap();
                let user = request["messages"][0]["content"].as_str().unwrap_or("");
                let text = if user.starts_with("rust async") && !user.contains(':') {
                    r#"["rust async", "tokio"]"#.to_string()
                } else {
                    "A short answer.".to_string()
                };
                captured.captured.lock().unwrap().push(request);
                axum::Json(serde_json::json!({
                    "id": "msg_stub", "type": "message", "role": "assistant",
                    "model": "stub-model", "stop_reason": "end_turn",
                    "content": [{ "type": "text", "text": text }],
                    "usage": { "input_tokens": 1, "output_tokens": 1 },
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    common::defer_cleanup(move || async move { server.abort() });
    let base_url = format!("http://{addr}");
    trovato_kernel::services::ai_provider::allow_loopback_provider_for_tests(&base_url);
    (base_url, stub)
}

/// Point Chat at a stub with `settings`, and restore every key the test touches.
async fn ready(app: &'static TestApp, settings: SearchSettings) -> Arc<Stub> {
    LOCK.hold().await;
    let (base_url, stub) = serve_stub().await;
    let mut saved = Vec::new();
    for key in SITE_KEYS {
        saved.push((key, SiteConfig::get(&app.db, key).await.unwrap()));
    }
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM ai_usage_log WHERE provider_id = $1")
            .bind(PROVIDER)
            .execute(&app.db)
            .await
            .unwrap();
        for (key, value) in saved {
            match value {
                Some(v) => SiteConfig::set(&app.db, key, v).await.unwrap(),
                None => {
                    let _ = SiteConfig::delete(&app.db, key).await;
                }
            }
        }
        app.state.cache().invalidate("search_settings").await;
    });
    SiteConfig::set(
        &app.db,
        "ai_providers",
        serde_json::json!([{
            "id": PROVIDER, "label": "Contract stub", "protocol": "anthropic",
            "base_url": base_url, "api_key_env": "",
            "models": [{"operation": "chat", "model": "stub-model"}],
            "rate_limit_rpm": 0, "enabled": true,
        }]),
    )
    .await
    .unwrap();
    SiteConfig::set(
        &app.db,
        "ai_defaults",
        serde_json::json!({"chat": PROVIDER}),
    )
    .await
    .unwrap();
    settings.save(&app.db, app.state.cache()).await.unwrap();
    SiteConfig::set(
        &app.db,
        "ai_token_budgets",
        serde_json::json!({
            "period": "monthly", "action_on_limit": "deny",
            "defaults": {PROVIDER: {"anonymous user": 0}},
        }),
    )
    .await
    .unwrap();
    stub
}

fn fixture(name: &str) -> Value {
    let path = format!(
        "{}/tests/fixtures/scolta-contract/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(&path).expect(&path)).expect(&path)
}

/// A request fixture with `{{ITEM_URL}}` filled in.
fn request_fixture(name: &str, item_url: &str) -> Value {
    let text = serde_json::to_string(&fixture(name)).unwrap();
    serde_json::from_str(&text.replace("{{ITEM_URL}}", item_url)).unwrap()
}

/// What the bundle's `fetch` looks like to the server: a browser fetch.
async fn post_as_bundle(app: &TestApp, path: &str, body: &Value) -> (StatusCode, Value) {
    send(app, path, body, true).await
}

async fn send(app: &TestApp, path: &str, body: &Value, browser: bool) -> (StatusCode, Value) {
    send_from(app, path, body, browser, None).await
}

/// [`send`] from the client address `ip`, so a test can spend a rate bucket of
/// its own.
async fn send_from(
    app: &TestApp,
    path: &str,
    body: &Value,
    browser: bool,
    ip: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::post(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(ip) = ip {
        request = request.header("x-forwarded-for", ip);
    }
    if browser {
        request = request.header("sec-fetch-dest", "empty");
    }
    let response = app
        .request(request.body(Body::from(body.to_string())).unwrap())
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, value)
}

/// Every field the fixture names is in `actual` with the same JSON type; a
/// non empty array has every element in the shape of the fixture's first.
fn assert_shape(actual: &Value, expected: &Value, at: &str) {
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => {
            for (key, want) in e {
                let got = a
                    .get(key)
                    .unwrap_or_else(|| panic!("{at}.{key} is missing from {actual}"));
                assert_shape(got, want, &format!("{at}.{key}"));
            }
        }
        (Value::Array(a), Value::Array(e)) => {
            if let Some(e0) = e.first() {
                assert!(!a.is_empty(), "{at} is empty, the fixture has elements");
                for (i, item) in a.iter().enumerate() {
                    assert_shape(item, e0, &format!("{at}[{i}]"));
                }
            }
        }
        (Value::String(_), Value::String(_))
        | (Value::Bool(_), Value::Bool(_))
        | (Value::Number(_), Value::Number(_)) => {}
        _ => panic!("{at}: expected shape of {expected}, got {actual}"),
    }
}

async fn make_item(app: &'static TestApp, title: &str, body: &str) -> Uuid {
    app.ensure_conference_type().await;
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({ "field_start_date": "2026-05-01", "field_end_date": "2026-05-02", "field_body": { "value": body } })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("scolta contract test".to_string()),
            },
            &admin,
        )
        .await
        .expect("create")
        .id;
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
    });
    id
}

/// The bundle's expansion request is accepted and the answer carries
/// `expand_primary_weight` beside `terms`.
#[test]
fn expand_answers_the_bundle_shape() {
    run_test(async {
        let app = shared_app().await;
        let _stub = ready(app, SearchSettings::default()).await;
        let query = format!("rust async {}", Uuid::now_v7().simple());
        let mut request = fixture("expand.request.json");
        request["query"] = Value::String(query);
        let (status, body) = post_as_bundle(app, "/api/v1/search/expand", &request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_shape(&body, &fixture("expand.response.json"), "expand");
        assert_eq!(body["expand_primary_weight"], 0.5);
    });
}

/// The bundle sends `{query, context}`; the summary is built from the item the
/// context names, never from the browser's text.
#[test]
fn summarize_accepts_the_bundle_request_and_builds_context_on_the_server() {
    run_test(async {
        let app = shared_app().await;
        let stub = ready(app, SearchSettings::default()).await;
        let id = make_item(app, "Contract title", "Server side evidence").await;
        let url = format!("https://example.test/item/{id}");
        let request = request_fixture("summarize.request.json", &url);
        let (status, body) = post_as_bundle(app, "/api/v1/search/summarize", &request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_shape(&body, &fixture("summarize.response.json"), "summarize");

        let sent = stub.bodies();
        assert_eq!(sent.len(), 1);
        let prompt = sent[0]["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains("Server side evidence"), "{prompt}");
        assert!(!prompt.contains("BROWSER_SUPPLIED_TEXT"), "{prompt}");
    });
}

/// The bundle sends only `messages`, with its excerpts inside the first user
/// turn; the answer carries `remaining`, and the browser's excerpts stay out of
/// the prompt in favour of the server built context.
#[test]
fn followup_accepts_the_bundle_request_and_returns_remaining() {
    run_test(async {
        let app = shared_app().await;
        let stub = ready(app, SearchSettings::default()).await;
        let id = make_item(app, "Contract title", "Server side evidence").await;
        let url = format!("https://example.test/item/{id}");
        let request = request_fixture("followup.request.json", &url);
        let (status, body) = post_as_bundle(app, "/api/v1/search/followup", &request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_shape(&body, &fixture("followup.response.json"), "followup");
        assert_eq!(body["remaining"], 2, "{body}");

        let sent = stub.bodies();
        assert_eq!(sent.len(), 1);
        let prompt = sent[0]["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains("Tell me more"), "{prompt}");
        assert!(prompt.contains("Server side evidence"), "{prompt}");
        assert!(!prompt.contains("BROWSER_SUPPLIED_TEXT"), "{prompt}");
    });
}

/// A stage that is switched off answers the bundle's `degraded` shape with 200,
/// and any other client keeps the 404.
#[test]
fn a_stage_that_is_off_degrades_for_the_bundle_and_stays_404_for_others() {
    run_test(async {
        let app = shared_app().await;
        let settings = SearchSettings {
            expand: false,
            summarize: false,
            followup: false,
            ..SearchSettings::default()
        };
        let stub = ready(app, settings).await;
        let id = make_item(app, "Contract title", "Server side evidence").await;
        let url = format!("https://example.test/item/{id}");
        for (path, req, want) in [
            (
                "expand",
                "expand.request.json",
                "expand.degraded.response.json",
            ),
            (
                "summarize",
                "summarize.request.json",
                "summarize.degraded.response.json",
            ),
            (
                "followup",
                "followup.request.json",
                "followup.degraded.response.json",
            ),
        ] {
            let route = format!("/api/v1/search/{path}");
            let request = request_fixture(req, &url);
            let (status, body) = post_as_bundle(app, &route, &request).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            assert_shape(&body, &fixture(want), path);
            assert_eq!(body["degraded"], true, "{path}: {body}");
            assert_eq!(body["degraded_reason"], "disabled", "{path}: {body}");

            let (status, _) = send(app, &route, &request, false).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path} for another client");
        }
        assert!(
            stub.bodies().is_empty(),
            "an off stage never calls the provider"
        );
    });
}

/// A spent budget degrades for the bundle (so search carries on) and stays 429
/// for another client, and the provider is not called either way.
#[test]
fn a_spent_budget_degrades_for_the_bundle_and_stays_429_for_others() {
    run_test(async {
        let app = shared_app().await;
        let stub = ready(app, SearchSettings::default()).await;
        SiteConfig::delete(&app.db, "ai_token_budgets").await.ok();
        app.state
            .ai_budgets()
            .record_usage(
                &app.db,
                UsageLogEntry {
                    user_id: Some(Uuid::nil()),
                    plugin_name: "kernel_search".to_string(),
                    provider_id: PROVIDER.to_string(),
                    operation: "Chat".to_string(),
                    model: "stub-model".to_string(),
                    prompt_tokens: DEFAULT_ANONYMOUS_TOKEN_LIMIT as i32,
                    completion_tokens: 0,
                    total_tokens: DEFAULT_ANONYMOUS_TOKEN_LIMIT as i32,
                    latency_ms: 1,
                    cost_estimate: None,
                },
            )
            .await
            .unwrap();

        let mut request = fixture("expand.request.json");
        request["query"] = Value::String(format!("rust async {}", Uuid::now_v7().simple()));
        let (status, body) = post_as_bundle(app, "/api/v1/search/expand", &request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["degraded"], true, "{body}");
        assert_eq!(body["degraded_reason"], "rate_limited", "{body}");
        assert_eq!(body["terms"][0], request["query"], "{body}");

        let (status, _) = send(app, "/api/v1/search/expand", &request, false).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(stub.bodies().is_empty(), "{:?}", stub.bodies());
    });
}

/// A malformed request is a 400 for the bundle too: degraded is for a stage
/// that cannot answer, not for a request that cannot be read.
#[test]
fn a_bad_request_is_not_degraded() {
    run_test(async {
        let app = shared_app().await;
        let _stub = ready(app, SearchSettings::default()).await;
        let (status, body) = post_as_bundle(
            app,
            "/api/v1/search/expand",
            &serde_json::json!({"query": "  "}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    });
}

/// A last turn that is only browser built excerpts is empty once they are cut
/// out, and no provider call is spent on it.
#[test]
fn a_followup_with_only_excerpts_in_its_last_turn_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let stub = ready(app, SearchSettings::default()).await;
        let (status, body) = post_as_bundle(
            app,
            "/api/v1/search/followup",
            &serde_json::json!({"messages": [
                {"role": "user", "content": "\n\nSearch result excerpts:\n/item/x"}
            ]}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(stub.bodies().is_empty());
    });
}

/// Take `use ai` from the anonymous role until the test's cleanup returns it.
async fn revoke_anonymous_use_ai(app: &'static TestApp) {
    let role = trovato_kernel::models::role::well_known::ANONYMOUS_ROLE_ID;
    sqlx::query("DELETE FROM role_permissions WHERE role_id = $1 AND permission = 'use ai'")
        .bind(role)
        .execute(&app.db)
        .await
        .unwrap();
    app.state.permissions().invalidate_all();
    common::defer_cleanup(move || async move {
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) VALUES ($1, 'use ai') \
             ON CONFLICT DO NOTHING",
        )
        .bind(role)
        .execute(&app.db)
        .await
        .unwrap();
        app.state.permissions().invalidate_all();
    });
}

/// A visitor without `use ai` degrades for the bundle and stays 401 for others.
#[test]
fn a_missing_use_ai_degrades_for_the_bundle_and_stays_401_for_others() {
    run_test(async {
        let app = shared_app().await;
        let stub = ready(app, SearchSettings::default()).await;
        revoke_anonymous_use_ai(app).await;
        let id = make_item(app, "Contract title", "Server side evidence").await;
        let url = format!("https://example.test/item/{id}");
        for (path, req) in [
            ("expand", "expand.request.json"),
            ("summarize", "summarize.request.json"),
            ("followup", "followup.request.json"),
        ] {
            let route = format!("/api/v1/search/{path}");
            let request = request_fixture(req, &url);
            let (status, body) = post_as_bundle(app, &route, &request).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            assert_eq!(body["degraded"], true, "{path}: {body}");
            assert_eq!(
                body["degraded_reason"], "permission_denied",
                "{path}: {body}"
            );
            let (status, _) = send(app, &route, &request, false).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{path} for another client"
            );
        }
        assert!(stub.bodies().is_empty(), "nothing was sent");
    });
}

/// A spent endpoint rate bucket is refused by the middleware before any
/// handler runs: the bundle still gets its degraded answer, and any other
/// client the 429.
#[test]
fn a_spent_rate_bucket_degrades_for_the_bundle_and_stays_429_for_others() {
    run_test(async {
        let app: &'static TestApp = Box::leak(Box::new(TestApp::with_rate_limits(|_| {}).await));
        // Stages off, so a request that reaches the handler never calls the
        // provider; the bucket still counts it.
        let settings = SearchSettings {
            expand: false,
            summarize: false,
            followup: false,
            ..SearchSettings::default()
        };
        let stub = ready(app, settings).await;
        let id = make_item(app, "Contract title", "Server side evidence").await;
        let url = format!("https://example.test/item/{id}");
        for (path, req) in [
            ("expand", "expand.request.json"),
            ("summarize", "summarize.request.json"),
            ("followup", "followup.request.json"),
        ] {
            let route = format!("/api/v1/search/{path}");
            let mut request = request_fixture(req, &url);
            if path == "expand" {
                request["query"] = Value::String("rust async".to_string());
            }
            let ip = common::test_ip_for(&Uuid::now_v7().to_string());
            let mut limited = None;
            for _ in 0..200 {
                let (status, body) = send_from(app, &route, &request, true, Some(&ip)).await;
                assert_eq!(status, StatusCode::OK, "{path}: {body}");
                if body["degraded_reason"] == "rate_limited" {
                    limited = Some(body);
                    break;
                }
                assert_eq!(body["degraded_reason"], "disabled", "{path}: {body}");
            }
            let body = limited.unwrap_or_else(|| panic!("{path}: the bucket never filled"));
            assert_shape(
                &body,
                &fixture(&format!("{path}.degraded.response.json")),
                path,
            );
            if path == "expand" {
                assert_eq!(body["terms"][0], "rust async", "{body}");
            }
            let (status, _) = send_from(app, &route, &request, false, Some(&ip)).await;
            assert_eq!(
                status,
                StatusCode::TOO_MANY_REQUESTS,
                "{path} for another client"
            );
        }
        assert!(stub.bodies().is_empty());
    });
}

/// The current question's own results are not crowded out by the opening
/// turn's when the quota is small.
#[test]
fn a_followup_prefers_the_current_turns_results_within_the_quota() {
    run_test(async {
        let app = shared_app().await;
        let settings = SearchSettings {
            ai_summary_top_n: 1,
            ..SearchSettings::default()
        };
        let stub = ready(app, settings).await;
        let first = make_item(app, "First", "Opening evidence").await;
        let second = make_item(app, "Second", "Current evidence").await;
        let (status, body) = post_as_bundle(
            app,
            "/api/v1/search/followup",
            &serde_json::json!({"messages": [
                {"role": "user", "content": format!("rust\n\nSearch result excerpts:\n/item/{first}")},
                {"role": "assistant", "content": "A short summary."},
                {"role": "user", "content": format!("Tell me more\n\nAdditional search results for this follow-up:\n/item/{second}")},
            ]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let prompt = stub.bodies()[0]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(prompt.contains("Current evidence"), "{prompt}");
        assert!(!prompt.contains("Opening evidence"), "{prompt}");
    });
}

/// A question that names `results` itself is sent whole, even when it holds
/// the bundle's excerpt marker.
#[test]
fn an_explicit_results_followup_keeps_its_question_whole() {
    run_test(async {
        let app = shared_app().await;
        let stub = ready(app, SearchSettings::default()).await;
        let id = make_item(app, "Contract title", "Server side evidence").await;
        let question = "What does this mean?\n\nSearch result excerpts:\nthe pasted passage";
        let (status, body) = send(
            app,
            "/api/v1/search/followup",
            &serde_json::json!({
                "messages": [{"role": "user", "content": question}],
                "results": [{"url": format!("/item/{id}")}],
            }),
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let prompt = stub.bodies()[0]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(prompt.contains("the pasted passage"), "{prompt}");
        assert!(prompt.contains("Server side evidence"), "{prompt}");
    });
}
