// Tests are allowed to use unwrap/expect freely.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B375: the search AI endpoints return the model's whole answer.
//!
//! `expand`, `summarize` and `followup` once read only the first content block
//! of a model answer, so a model that thinks first returned nothing. All three
//! now send through one path and read the answer with one parser per provider
//! protocol. These tests drive each endpoint over HTTP against a loopback mock
//! provider and pin that a thinking block first, several text blocks, an array
//! of text parts and a separate reasoning field all give the right answer, and
//! that the model's reasoning never reaches the visitor.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use std::sync::{Arc, Mutex as StdMutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::post;
use common::{TestApp, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, SiteConfig};
use trovato_kernel::search::SearchSettings;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Site wide providers and search settings: this file serializes its own tests,
/// the turn held across processes, and shared by every test file that changes
/// the AI settings (`SiteLock` "ai_settings").
static LOCK: common::SiteLock = common::SiteLock::new("ai_settings");

const PROVIDER: &str = "b375-answer-stub";
const SECRET_THOUGHT: &str = "private-reasoning-9c1e";

/// Which wire shape the mock answers in.
#[derive(Clone, Copy)]
enum Shape {
    /// Anthropic: `[thinking, text, text]`.
    AnthropicThinking,
    /// Anthropic: `[redacted_thinking, text, text]`.
    AnthropicRedacted,
    /// OpenAI compatible: `content` is a string.
    OpenAiString,
    /// OpenAI compatible: `content` is an array of text parts.
    OpenAiParts,
    /// OpenAI compatible: `content` is a string, `reasoning_content` beside it.
    OpenAiReasoning,
}

impl Shape {
    fn protocol(self) -> &'static str {
        match self {
            Shape::AnthropicThinking | Shape::AnthropicRedacted => "anthropic",
            _ => "open_ai_compatible",
        }
    }
}

/// The two text pieces the mock's next answer is made of.
type Pieces = Arc<StdMutex<(String, String)>>;

fn answer_body(shape: Shape, a: &str, b: &str) -> Value {
    match shape {
        Shape::AnthropicThinking => json!({
            "id": "msg_stub", "type": "message", "role": "assistant", "model": "stub-model",
            "stop_reason": "end_turn",
            "content": [
                {"type": "thinking", "thinking": SECRET_THOUGHT, "signature": "sig"},
                {"type": "text", "text": a},
                {"type": "text", "text": b},
            ],
            "usage": {"input_tokens": 1, "output_tokens": 1},
        }),
        Shape::AnthropicRedacted => json!({
            "id": "msg_stub", "type": "message", "role": "assistant", "model": "stub-model",
            "stop_reason": "end_turn",
            "content": [
                {"type": "redacted_thinking", "data": SECRET_THOUGHT},
                {"type": "text", "text": a},
                {"type": "text", "text": b},
            ],
            "usage": {"input_tokens": 1, "output_tokens": 1},
        }),
        Shape::OpenAiString => openai(json!({"role": "assistant", "content": format!("{a}{b}")})),
        Shape::OpenAiParts => openai(json!({
            "role": "assistant",
            "content": [
                {"type": "text", "text": a},
                {"type": "text", "text": b},
            ],
        })),
        Shape::OpenAiReasoning => openai(json!({
            "role": "assistant",
            "reasoning_content": SECRET_THOUGHT,
            "content": format!("{a}{b}"),
        })),
    }
}

fn openai(message: Value) -> Value {
    json!({
        "id": "chatcmpl-stub", "object": "chat.completion", "model": "stub-model",
        "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    })
}

async fn serve_stub(shape: Shape, pieces: Pieces) -> String {
    let handler = move || {
        let pieces = Arc::clone(&pieces);
        async move {
            let (a, b) = pieces.lock().unwrap().clone();
            axum::Json(answer_body(shape, &a, &b))
        }
    };
    let app = axum::Router::new()
        .route("/messages", post(handler.clone()))
        .route("/chat/completions", post(handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    common::defer_cleanup(move || async move { server.abort() });
    let base_url = format!("http://{addr}");
    trovato_kernel::services::ai_provider::allow_loopback_provider_for_tests(&base_url);
    base_url
}

async fn configure(app: &'static TestApp, base_url: &str, protocol: &str) {
    let keys = ["ai_providers", "ai_defaults", "search", "ai_token_budgets"];
    let mut saved = Vec::new();
    for key in keys {
        saved.push((key, SiteConfig::get(&app.db, key).await.unwrap()));
    }
    // Only usage rows this run wrote are removed.
    let started: i64 = sqlx::query_scalar("SELECT EXTRACT(EPOCH FROM NOW())::bigint")
        .fetch_one(&app.db)
        .await
        .unwrap();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM ai_usage_log WHERE provider_id = $1 AND created >= $2")
            .bind(PROVIDER)
            .bind(started)
            .execute(&app.db)
            .await
            .unwrap();
        for (key, value) in saved {
            match value {
                Some(v) => SiteConfig::set(&app.db, key, v).await.unwrap(),
                None => {
                    SiteConfig::delete(&app.db, key).await.unwrap();
                }
            }
        }
        app.state.cache().invalidate("search_settings").await;
    });
    SiteConfig::set(
        &app.db,
        "ai_providers",
        json!([{
            "id": PROVIDER,
            "label": "Answer stub",
            "protocol": protocol,
            "base_url": base_url,
            "api_key_env": "",
            "models": [{"operation": "chat", "model": "stub-model"}],
            "rate_limit_rpm": 0,
            "enabled": true,
        }]),
    )
    .await
    .unwrap();
    SiteConfig::set(&app.db, "ai_defaults", json!({"chat": PROVIDER}))
        .await
        .unwrap();
    SearchSettings::default()
        .save(&app.db, app.state.cache())
        .await
        .unwrap();
    let _ = SiteConfig::delete(&app.db, "ai_token_budgets").await;
}

async fn post_json(app: &TestApp, path: &str, body: Value) -> (StatusCode, String) {
    let response = app
        .request(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn make_conference(app: &'static TestApp) -> Uuid {
    app.ensure_conference_type().await;
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: "B375 answer fixture".to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({ "field_start_date": "2026-05-01", "field_end_date": "2026-05-02", "field_body": { "value": "A published body." } })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("B375 answer test".to_string()),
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

/// Drive all three endpoints against a mock answering in `shape`.
async fn check(shape: Shape) {
    let app = shared_app().await;
    LOCK.hold().await;
    let pieces: Pieces = Arc::new(StdMutex::new((String::new(), String::new())));
    let base_url = serve_stub(shape, Arc::clone(&pieces)).await;
    configure(app, &base_url, shape.protocol()).await;
    let id = make_conference(app).await;

    // Summarize.
    *pieces.lock().unwrap() = ("Hello ".into(), "world".into());
    let (status, body) = post_json(
        app,
        "/api/v1/search/summarize",
        json!({"query": "conference", "results": [{"url": format!("/item/{id}")}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["summary"], "Hello world", "{body}");
    assert!(!body.contains(SECRET_THOUGHT), "{body}");

    // Follow-up.
    let (status, body) = post_json(
        app,
        "/api/v1/search/followup",
        json!({
            "messages": [{"role": "user", "content": "tell me more"}],
            "results": [{"url": format!("/item/{id}")}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["response"], "Hello world", "{body}");
    assert!(!body.contains(SECRET_THOUGHT), "{body}");

    // Expand: the JSON array is split across the two pieces. A query unique to
    // this run keeps the expansion cache from answering.
    *pieces.lock().unwrap() = ("[\"alp".into(), "ha\", \"beta\"]".into());
    let (status, body) = post_json(
        app,
        "/api/v1/search/expand",
        json!({"query": format!("b375 {}", Uuid::now_v7().simple())}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["terms"], json!(["alpha", "beta"]), "{body}");
    assert!(!body.contains(SECRET_THOUGHT), "{body}");
}

#[test]
fn anthropic_thinking_block_first_gives_the_whole_answer() {
    run_test(check(Shape::AnthropicThinking));
}

#[test]
fn anthropic_redacted_thinking_first_gives_the_whole_answer() {
    run_test(check(Shape::AnthropicRedacted));
}

#[test]
fn openai_string_content_gives_the_answer() {
    run_test(check(Shape::OpenAiString));
}

#[test]
fn openai_array_content_gives_the_whole_answer() {
    run_test(check(Shape::OpenAiParts));
}

#[test]
fn openai_reasoning_content_never_reaches_the_answer() {
    run_test(check(Shape::OpenAiReasoning));
}
