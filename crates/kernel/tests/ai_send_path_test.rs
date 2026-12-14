#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every AI call goes through one send path (B89).
//!
//! The send path checks the provider's base URL at send time, not only when the
//! admin form saved it: a `site_config` row written any other way (an import, a
//! config sync, a direct edit) must not let a request reach a private address.
//! Before B89 only the embedding call re-checked; the chat, tool and plugin
//! paths connected to whatever IP literal the row named, because an IP literal
//! never passes through the hardened client's resolver.
//!
//! The "private address" in these tests is a loopback stub that counts the
//! requests it receives: the refusal is proven by the count staying at zero.
//!
//! Requires Postgres + Redis (the shared `TestApp`); the plugin test also needs
//! the `test_ai_background` wasm built into `plugins/test_ai_background/`.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::post;
use common::{TestApp, run_test, shared_app};
use trovato_kernel::models::SiteConfig;
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::services::ai_provider::allow_loopback_provider_for_tests;
use trovato_kernel::tap::{RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext};

/// Site wide providers: this file serializes its own tests, the turn held
/// across processes, and shared by every test file that changes the AI settings
/// (`SiteLock` "ai_settings").
static SERIAL: common::SiteLock = common::SiteLock::new("ai_settings");

/// Text only the stub's error body carries, so a response that repeats it has
/// leaked the provider's own words.
const PROVIDER_SECRET: &str = "provider-internal-detail-7f3a";

/// A loopback provider that counts every request and answers each one with a
/// 500 whose body is [`PROVIDER_SECRET`].
async fn counting_stub() -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let handler = move || {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("{{\"error\":{{\"message\":\"{PROVIDER_SECRET}\"}}}}"),
            )
        }
    };
    let probes = Arc::clone(&hits);
    let app = axum::Router::new()
        .route(
            "/models",
            axum::routing::get(move || {
                probes.fetch_add(1, Ordering::SeqCst);
                async { StatusCode::NOT_FOUND }
            }),
        )
        .route("/chat/completions", post(handler.clone()))
        .route("/messages", post(handler.clone()))
        .route("/embeddings", post(handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), hits)
}

/// Point the Chat operation at `base_url`, written straight into
/// `site_config` the way an import would, past the admin form's check.
async fn point_chat_at(app: &TestApp, base_url: &str) {
    SiteConfig::set(
        &app.db,
        "ai_providers",
        serde_json::json!([{
            "id": "b89-send-path",
            "label": "Send path stub",
            "protocol": "open_ai_compatible",
            "base_url": base_url,
            "api_key_env": "",
            "models": [{"operation": "chat", "model": "stub-model"}],
            "rate_limit_rpm": 0,
            "enabled": true,
        }]),
    )
    .await
    .expect("write ai_providers");
    SiteConfig::set(
        &app.db,
        "ai_defaults",
        serde_json::json!({"chat": "b89-send-path"}),
    )
    .await
    .expect("write ai_defaults");
}

/// Remove the provider these tests wrote, so the next test target does not
/// inherit a provider pointing at a port nothing listens on.
async fn clear_providers(app: &TestApp) {
    for key in ["ai_providers", "ai_defaults"] {
        sqlx::query("DELETE FROM site_config WHERE key = $1")
            .bind(key)
            .execute(&app.db)
            .await
            .ok();
    }
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8_000_000)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// A fresh CSRF token for a session.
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

/// POST `/api/v1/chat` as a fresh administrator and return `(status, body)`.
async fn chat_as_admin(app: &TestApp, name: &str) -> (StatusCode, String) {
    let name = common::username(name);
    let cookies = app
        .create_and_login_admin(&name, "Password123!", &format!("{name}@test.local"))
        .await;
    let token = csrf_token(app, &cookies).await;
    let response = app
        .request_with_cookies(
            Request::post("/api/v1/chat")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", token)
                .header("x-forwarded-for", common::test_ip_for(&name))
                .body(Body::from(r#"{"message":"hello"}"#))
                .unwrap(),
            &cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// **B50, chat.** A loopback IP literal written into the provider row is
/// refused when the streaming chat sends, and the provider is never contacted.
#[test]
fn the_chat_path_refuses_a_private_ip_literal_base_url() {
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        let (base_url, hits) = counting_stub().await;
        point_chat_at(app, &base_url).await;

        let (status, body) = chat_as_admin(app, "b89_chat_refused").await;
        clear_providers(app).await;

        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "the chat path must not connect to a private address: {status} {body}"
        );
        assert!(
            !body.contains(PROVIDER_SECRET),
            "nothing of the provider's reaches the browser: {body}"
        );
    });
}

/// **B55.** A streaming chat that fails to start shows a generic message: the
/// provider's own error text goes to the log, never to the browser.
#[test]
fn a_failed_stream_start_shows_a_generic_message() {
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        let (base_url, hits) = counting_stub().await;
        // This one is let through, so the provider really answers 500.
        allow_loopback_provider_for_tests(&base_url);
        point_chat_at(app, &base_url).await;

        let (status, body) = chat_as_admin(app, "b89_chat_generic").await;
        clear_providers(app).await;

        assert_eq!(hits.load(Ordering::SeqCst), 1, "the provider was called");
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(
            !body.contains(PROVIDER_SECRET),
            "the provider's error text must not reach the browser: {body}"
        );
        assert!(
            !body.contains("HTTP 500"),
            "nor the provider's status line: {body}"
        );
    });
}

fn plugins_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins")
}

/// **B50, plugin.** A plugin's `ai-request` is refused at send time when the
/// provider row names a private IP literal.
#[test]
fn the_plugin_path_refuses_a_private_ip_literal_base_url() {
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        let (base_url, hits) = counting_stub().await;
        point_chat_at(app, &base_url).await;

        let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
        runtime
            .load_plugin(&plugins_dir().join("test_ai_background"))
            .expect("load test_ai_background (build its wasm first)");
        let runtime = Arc::new(runtime);
        let registry = Arc::new(TapRegistry::from_plugins(&runtime));
        let dispatcher = TapDispatcher::new(runtime, registry);

        let services = RequestServices::for_background(
            app.db.clone(),
            Some(app.state.ai_providers().clone()),
            Some(app.state.ai_budgets().clone()),
            reqwest::Client::new(),
        )
        .with_plugin_runtime(dispatcher.runtime().clone());
        let state = RequestState::new(UserContext::system_unloaded(), services);
        let result = dispatcher
            .dispatch_to_plugin("tap_cron", "{}", "test_ai_background", state)
            .await
            .expect("fixture implements tap_cron");
        clear_providers(app).await;

        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "the plugin path must not connect to a private address: {}",
            result.output
        );
        let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();
        assert!(
            output.get("ai_code").is_some(),
            "the plugin gets an error code: {output}"
        );
    });
}

/// Restore the exact configuration the test inherited, including a missing row.
async fn preserve_config(app: &TestApp, key: &'static str) {
    let old = SiteConfig::get(&app.db, key).await.unwrap();
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        if let Some(value) = old {
            SiteConfig::set(&db, key, value).await.unwrap();
        } else {
            SiteConfig::delete(&db, key).await.unwrap();
        }
    });
}

#[test]
fn switches_refuse_plugin_ai_and_preserve_unrelated_http() {
    use serde_json::json;
    use trovato_kernel::services::ai_provider::AiProviderService;
    use trovato_sdk::host_errors::ERR_AI_DISABLED;

    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        for key in ["ai_providers", "ai_defaults", "ai_switch"] {
            preserve_config(app, key).await;
        }
        let (base, hits) = counting_stub().await;
        point_chat_at(app, &base).await;
        allow_loopback_provider_for_tests(&base);
        let provider_url = format!("{base}/models");
        trovato_kernel::host::allow_loopback_http_for_tests(&provider_url);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_url = format!("http://{}/integration", listener.local_addr().unwrap());
        trovato_kernel::host::allow_loopback_http_for_tests(&other_url);
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(|| async { "ok" }))
                .await
                .unwrap();
        });
        common::defer_cleanup(move || async move { server.abort() });
        let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
        runtime
            .load_plugin(&plugins_dir().join("test_ai_background"))
            .unwrap();
        let runtime = Arc::new(runtime);
        let dispatcher = TapDispatcher::new(
            runtime.clone(),
            Arc::new(TapRegistry::from_plugins(&runtime)),
        );
        for (operator, config, global) in [
            ("off", json!({}), true),
            ("on", json!({"emergency_off":true}), true),
            ("on", json!({"features_off":["generation"]}), false),
        ] {
            point_chat_at(app, &base).await;
            SiteConfig::set(&app.db, "ai_switch", config).await.unwrap();
            let service =
                Arc::new(AiProviderService::with_operator(app.db.clone(), operator).unwrap());
            let services = RequestServices::for_background(
                app.db.clone(),
                Some(service),
                None,
                reqwest::Client::new(),
            )
            .with_plugin_runtime(runtime.clone());
            for user in [
                UserContext::system_unloaded(),
                UserContext::authenticated(
                    uuid::Uuid::new_v4(),
                    vec!["use ai".into(), "use ai chat".into()],
                ),
            ] {
                let state = RequestState::new(user, services.clone());
                let result = dispatcher
                    .dispatch_to_plugin("tap_cron", "{}", "test_ai_background", state)
                    .await
                    .unwrap();
                let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();
                assert_eq!(output["ai_code"], ERR_AI_DISABLED, "{output}");
            }
            for (url, blocked) in [(&provider_url, global), (&other_url, false)] {
                if url == &other_url {
                    point_chat_at(app, "https://provider.example").await;
                }
                let state = RequestState::new(UserContext::system_unloaded(), services.clone());
                let result = dispatcher
                    .dispatch_to_plugin(
                        "tap_cron",
                        &json!({"http_url": url}).to_string(),
                        "test_ai_background",
                        state,
                    )
                    .await
                    .unwrap();
                let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();
                if blocked {
                    assert_eq!(output["http_code"], ERR_AI_DISABLED, "{output}");
                } else {
                    assert_eq!(
                        output["http_status"],
                        if url == &other_url { 200 } else { 404 },
                        "{output}"
                    );
                }
            }
            assert_eq!(hits.load(Ordering::SeqCst), usize::from(!global));
        }
    });
}

#[test]
fn provider_entry_points_return_the_effective_refusal_before_sending() {
    use serde_json::json;
    use trovato_kernel::services::ai_provider::{
        AiCallError, AiCaller, AiOperationType, AiProviderService, ChatRequest,
    };
    use trovato_kernel::services::ai_switch::{AiFeature, AiLevel};

    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        for key in ["ai_providers", "ai_defaults", "ai_switch"] {
            preserve_config(app, key).await;
        }
        let (base, hits) = counting_stub().await;
        allow_loopback_provider_for_tests(&base);
        point_chat_at(app, &base).await;
        let resolved = app
            .state
            .ai_providers()
            .resolve_provider(AiOperationType::Chat, None)
            .await
            .unwrap()
            .unwrap();
        let request = ChatRequest::system_and_user("", "hello", 10);
        let cases = [
            ("kernel_chat", AiFeature::VisitorChat, "visitor_chat"),
            ("kernel_assistant", AiFeature::Assistant, "assistant"),
            ("trovato_ai", AiFeature::Generation, "generation"),
            ("kernel_search", AiFeature::Search, "search"),
            ("kernel_search_sentiment", AiFeature::Search, "search"),
        ];
        for (source, feature, key) in cases {
            for (env, config, level) in [
                ("off", json!({"emergency_off":true}), AiLevel::Operator),
                (
                    "on",
                    json!({"emergency_off":true,"features_off":[key]}),
                    AiLevel::Emergency,
                ),
                ("on", json!({"features_off":[key]}), AiLevel::Feature),
            ] {
                SiteConfig::set(&app.db, "ai_switch", config).await.unwrap();
                let service = AiProviderService::with_operator(app.db.clone(), env).unwrap();
                let caller = AiCaller::user(uuid::Uuid::new_v4(), source);
                let mut errors = vec![
                    service.chat_once(&resolved, &caller, &request).await.err(),
                    service
                        .chat_stream(&resolved, &caller, &request)
                        .await
                        .err(),
                ];
                if feature == AiFeature::Search {
                    for source in ["__kernel_embed", "kernel_semantic_search"] {
                        errors.push(
                            service
                                .embed_with(&resolved, "hello", &AiCaller::kernel(source, true))
                                .await
                                .err(),
                        );
                    }
                }
                for error in errors {
                    let Some(AiCallError::Disabled(disabled)) = error else {
                        panic!("expected disabled for {source}: {error:?}")
                    };
                    assert_eq!(disabled.level, level);
                    assert_eq!(disabled.feature, Some(feature));
                }
                assert_eq!(hits.load(Ordering::SeqCst), 0);
            }
        }
    });
}

#[test]
fn cli_honors_operator_precedence_and_validates_reasons() {
    let run = |operator: &str, args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
            .env("TROVATO_AI", operator)
            .args(args)
            .output()
            .unwrap()
    };
    let on = run("off", &["ai", "on"]);
    assert!(!on.status.success());
    assert!(String::from_utf8_lossy(&on.stderr).contains("TROVATO_AI"));
    let invalid = run("off:nonexistent", &["ai", "status"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("TROVATO_AI"));
    let off = run("on", &["ai", "off"]);
    assert!(!off.status.success());
    assert!(String::from_utf8_lossy(&off.stderr).contains("--reason"));
}

#[test]
fn running_stream_closes_with_one_disabled_event() {
    use serde_json::json;
    use tokio_stream::StreamExt;
    use trovato_kernel::services::ai_chat::ChatStreamEvent;
    use trovato_kernel::services::ai_provider::{AiCaller, AiOperationType, ChatRequest};

    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        for key in ["ai_providers", "ai_defaults", "ai_switch"] {
            preserve_config(app, key).await;
        }
        SiteConfig::set(&app.db, "ai_switch", json!({}))
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let router = axum::Router::new().route(
                "/chat/completions",
                post(|| async {
                    let event = "data: {\"choices\":[{\"delta\":{\"content\":\"word\"}}]}\n\n";
                    format!("{event}{event}{event}data: [DONE]\n\n")
                }),
            );
            axum::serve(listener, router).await.unwrap();
        });
        common::defer_cleanup(move || async move { server.abort() });
        allow_loopback_provider_for_tests(&base);
        point_chat_at(app, &base).await;
        let ai = app.state.ai_providers();
        let resolved = ai
            .resolve_provider(AiOperationType::Chat, None)
            .await
            .unwrap()
            .unwrap();
        let mut stream = ai
            .chat_stream(
                &resolved,
                &AiCaller::anonymous("kernel_chat"),
                &ChatRequest::system_and_user("", "hello", 10),
            )
            .await
            .unwrap();
        assert!(matches!(
            stream.next().await,
            Some(ChatStreamEvent::Token(_))
        ));
        SiteConfig::set(&app.db, "ai_switch", json!({"emergency_off":true}))
            .await
            .unwrap();
        let next = match stream.next().await {
            Some(ChatStreamEvent::Token(_)) => stream.next().await,
            event => event,
        };
        assert!(
            matches!(next,Some(ChatStreamEvent::Error(message)) if message == "AI is turned off on this site.")
        );
        assert!(stream.next().await.is_none());
    });
}

#[test]
fn the_probe_obeys_global_switches_and_feature_switches_are_independent() {
    use serde_json::json;
    use trovato_kernel::services::ai_provider::{AiOperationType, AiProviderService};
    use trovato_kernel::services::ai_switch::{AiFeature, AiLevel};
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        for key in ["ai_providers", "ai_defaults", "ai_switch"] {
            preserve_config(app, key).await;
        }
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                axum::Router::new().fallback(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    async { "ok" }
                }),
            )
            .await
            .unwrap();
        });
        common::defer_cleanup(move || async move { server.abort() });
        allow_loopback_provider_for_tests(&base);
        point_chat_at(app, &base).await;
        let config = app
            .state
            .ai_providers()
            .resolve_provider(AiOperationType::Chat, None)
            .await
            .unwrap()
            .unwrap()
            .config;
        for (env, site, blocked) in [
            ("off", json!({}), true),
            ("on", json!({"emergency_off":true}), true),
            (
                "off:generation,assistant",
                json!({"features_off":["search"]}),
                false,
            ),
        ] {
            SiteConfig::set(&app.db, "ai_switch", site).await.unwrap();
            let service = AiProviderService::with_operator(app.db.clone(), env).unwrap();
            let result = service.test_connection(&config).await;
            if blocked {
                assert!(!result.success);
                assert_eq!(result.message, "AI is turned off on this site.");
                assert_eq!(hits.load(Ordering::SeqCst), 0);
            } else {
                assert!(result.success);
                assert_eq!(hits.load(Ordering::SeqCst), 1);
                for feature in [AiFeature::Generation, AiFeature::Assistant] {
                    assert_eq!(
                        service.ai_allowed(feature).await.unwrap_err().level,
                        AiLevel::Operator
                    );
                }
                assert_eq!(
                    service
                        .ai_allowed(AiFeature::Search)
                        .await
                        .unwrap_err()
                        .level,
                    AiLevel::Feature
                );
                assert!(service.ai_allowed(AiFeature::ExternalAgents).await.is_ok());
                assert!(service.ai_allowed(AiFeature::VisitorChat).await.is_ok());
            }
        }
    });
}

#[test]
fn cli_switch_retains_stored_ai_rows() {
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        preserve_config(app, "ai_switch").await;
        let id = uuid::Uuid::now_v7();
        let db = app.db.clone();
        let author = uuid::Uuid::nil();
        let cli_user = format!("fixture_{id}");
        let audit_actor = format!("CLI {cli_user}");
        let audit_db = db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query(
                "DELETE FROM system_log WHERE log_type='ai_switch' AND context->>'changed_by'=$1",
            )
            .bind(audit_actor)
            .execute(&audit_db)
            .await
            .unwrap();
        });
        let mut tx = db.begin().await.unwrap();
        sqlx::query("INSERT INTO ai_conversation(id,user_id,plugin,scope,title,snapshot,created,changed) VALUES($1,$2,'test',$3,'Title','Snapshot',0,0)")
            .bind(id).bind(author).bind(id.to_string()).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO ai_usage_log(id,plugin_name,provider_id,operation,model) VALUES($1,'test','test','Chat','stub')").bind(id).execute(&mut *tx).await.unwrap();
        let job: i64 = sqlx::query_scalar("INSERT INTO plugin_queue(plugin_name,queue_name,payload,created_at) VALUES('test','ai','{}',0) RETURNING id").fetch_one(&mut *tx).await.unwrap();
        let vector: bool = sqlx::query_scalar("SELECT to_regclass('item_embeddings') IS NOT NULL")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        if vector {
            sqlx::query("INSERT INTO item(id,type,title,author_id,created,changed) VALUES($1,'page','AI switch fixture',$2,0,0)").bind(id).bind(author).execute(&mut *tx).await.unwrap();
            sqlx::query("INSERT INTO item_embeddings(id,item_id,field_name,model,dimensions,embedding) VALUES($1,$1,'body','stub',2,'[1,2]')").bind(id).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
        let cleanup = db.clone();
        common::defer_cleanup(move || async move {
            for statement in [
                "DELETE FROM ai_usage_log WHERE id=$1",
                "DELETE FROM ai_conversation WHERE id=$1",
                "DELETE FROM item WHERE id=$1",
            ] {
                sqlx::query(statement)
                    .bind(id)
                    .execute(&cleanup)
                    .await
                    .unwrap();
            }
            sqlx::query("DELETE FROM plugin_queue WHERE id=$1")
                .bind(job)
                .execute(&cleanup)
                .await
                .unwrap();
        });
        let snapshot = || async {
            let mut rows = Vec::new();
            for statement in [
                "SELECT record_send(c) FROM ai_conversation c WHERE id=$1",
                "SELECT record_send(u) FROM ai_usage_log u WHERE id=$1",
            ] {
                rows.push(
                    sqlx::query_scalar::<_, Vec<u8>>(statement)
                        .bind(id)
                        .fetch_one(&db)
                        .await
                        .unwrap(),
                );
            }
            if vector {
                rows.push(
                    sqlx::query_scalar("SELECT record_send(e) FROM item_embeddings e WHERE id=$1")
                        .bind(id)
                        .fetch_one(&db)
                        .await
                        .unwrap(),
                );
            }
            rows.push(
                sqlx::query_scalar("SELECT record_send(j) FROM plugin_queue j WHERE id=$1")
                    .bind(job)
                    .fetch_one(&db)
                    .await
                    .unwrap(),
            );
            rows
        };
        let before = snapshot().await;
        for args in [
            vec!["ai", "off", "--reason", "test preservation"],
            vec!["ai", "on"],
        ] {
            let output = std::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
                .args(args)
                .env("TROVATO_AI", "on")
                .env("USER", &cli_user)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(snapshot().await, before);
        }
    });
}

#[test]
fn search_off_saves_pending_items_and_semantic_queries_find_keyword_matches() {
    use serde_json::json;
    use trovato_kernel::gather::{
        FilterOperator, FilterValue, QueryContext, QueryDefinition, QueryFilter,
    };
    use trovato_kernel::models::{CreateItem, stage::LIVE_STAGE_ID};
    run_test(async {
        // The keyword fallback is the semantic provider's, so its plugin is on.
        // The lock first: `semantic::app` registers the cleanup that puts the
        // plugin's row back, and cleanups run last registered first, so taken
        // after it the lock was released before that restore, which then
        // switched the plugin off in the middle of the next process's turn.
        SERIAL.hold().await;
        let app = common::semantic::app();
        for key in ["ai_providers", "ai_defaults", "ai_switch"] {
            preserve_config(app, key).await;
        }
        let (base, hits) = counting_stub().await;
        allow_loopback_provider_for_tests(&base);
        SiteConfig::set(&app.db,"ai_providers",json!([{"id":"switch","label":"Stub","protocol":"open_ai_compatible","base_url":base,
            "api_key_env":"","models":[{"operation":"embedding","model":"tiny"}],"rate_limit_rpm":0,"enabled":true}])).await.unwrap();
        SiteConfig::set(&app.db, "ai_defaults", json!({"embedding":"switch"}))
            .await
            .unwrap();
        let user = UserContext::administrator(uuid::Uuid::nil(), vec!["administer site".into()]);
        for site in [
            json!({"emergency_off":true}),
            json!({"features_off":["search"]}),
        ] {
            SiteConfig::set(&app.db, "ai_switch", site).await.unwrap();
            let word = format!("switch{}", uuid::Uuid::new_v4().simple());
            let item = app
                .state
                .items()
                .create(
                    CreateItem {
                        item_type: "page".into(),
                        title: word.clone(),
                        author_id: user.id,
                        status: Some(1),
                        fields: Some(json!({"body":word})),
                        stage_id: Some(LIVE_STAGE_ID),
                        promote: None,
                        sticky: None,
                        language: None,
                        log: None,
                    },
                    &user,
                )
                .await
                .unwrap();
            let id = item.id;
            let state = app.state.clone();
            let admin = user.clone();
            common::defer_cleanup(move || async move {
                state.items().delete(id, &admin).await.unwrap();
            });
            let (state, _) = common::semantic::embed_status(&app.db, id)
                .await
                .expect("item must be marked for backfill");
            assert_eq!(state, "pending");
            sqlx::query("UPDATE item SET search_vector=to_tsvector('english',$1) WHERE id=$2")
                .bind(&word)
                .bind(id)
                .execute(&app.db)
                .await
                .unwrap();
            let definition = QueryDefinition {
                base_table: "item".into(),
                item_type: Some("page".into()),
                stage_aware: true,
                filters: vec![QueryFilter {
                    table_alias: None,
                    field: "id".into(),
                    operator: FilterOperator::SemanticSimilarity,
                    value: FilterValue::String(word),
                    exposed: false,
                    exposed_label: None,
                    widget: Default::default(),
                }],
                ..Default::default()
            };
            let ctx = QueryContext {
                viewer: Some(user.clone()),
                ..Default::default()
            };
            let found = app
                .state
                .gather()
                .execute_definition(
                    &definition,
                    &Default::default(),
                    1,
                    Default::default(),
                    LIVE_STAGE_ID,
                    &ctx,
                )
                .await
                .unwrap();
            assert_eq!(found.total, 1);
            assert_eq!(found.items[0]["id"], id.to_string());
            assert_eq!(hits.load(Ordering::SeqCst), 0);
        }
    });
}

/// A long answer checks the switch between every chunk, but those checks are
/// answered from the process cache: the row is read about once a second, not
/// once per chunk, so streams do not queue behind the database.
#[test]
fn stream_chunk_checks_do_not_read_the_setting_per_chunk() {
    use serde_json::json;
    use tokio_stream::StreamExt;
    use trovato_kernel::services::ai_chat::ChatStreamEvent;
    use trovato_kernel::services::ai_provider::{AiCaller, AiOperationType, ChatRequest};
    use trovato_kernel::services::ai_switch::site_reads;

    const CHUNKS: usize = 200;
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        for key in ["ai_providers", "ai_defaults", "ai_switch"] {
            preserve_config(app, key).await;
        }
        SiteConfig::set(&app.db, "ai_switch", json!({}))
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let router = axum::Router::new().route(
                "/chat/completions",
                post(|| async {
                    let event = "data: {\"choices\":[{\"delta\":{\"content\":\"w\"}}]}\n\n";
                    format!("{}data: [DONE]\n\n", event.repeat(CHUNKS))
                }),
            );
            axum::serve(listener, router).await.unwrap();
        });
        common::defer_cleanup(move || async move { server.abort() });
        allow_loopback_provider_for_tests(&base);
        point_chat_at(app, &base).await;
        let ai = app.state.ai_providers();
        let resolved = ai
            .resolve_provider(AiOperationType::Chat, None)
            .await
            .unwrap()
            .unwrap();
        let started = std::time::Instant::now();
        let before = site_reads();
        let mut stream = ai
            .chat_stream(
                &resolved,
                &AiCaller::anonymous("kernel_chat"),
                &ChatRequest::system_and_user("", "hello", 10),
            )
            .await
            .unwrap();
        let mut tokens = 0;
        while let Some(event) = stream.next().await {
            if matches!(event, ChatStreamEvent::Token(_)) {
                tokens += 1;
            }
        }
        let reads = site_reads() - before;
        assert_eq!(tokens, CHUNKS);
        // One read per elapsed second of cache life, plus the start and a
        // margin for other tests in this binary sharing the cache.
        let bound = started.elapsed().as_secs() + 4;
        assert!(
            reads <= bound,
            "{reads} reads for {CHUNKS} chunks, expected at most {bound}"
        );
    });
}

/// With the database unreachable the switch reads as off, which fences only
/// the provider hosts last seen: plugin HTTP to any other host still goes out,
/// with or without a provider service in the request services.
#[test]
fn plugin_http_to_other_hosts_survives_an_unreadable_switch() {
    use serde_json::json;
    use trovato_kernel::services::ai_provider::AiProviderService;
    use trovato_sdk::host_errors::ERR_AI_DISABLED;

    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        for key in ["ai_providers", "ai_defaults", "ai_switch"] {
            preserve_config(app, key).await;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_url = format!("http://{}/integration", listener.local_addr().unwrap());
        trovato_kernel::host::allow_loopback_http_for_tests(&other_url);
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(|| async { "ok" }))
                .await
                .unwrap();
        });
        common::defer_cleanup(move || async move { server.abort() });
        let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
        runtime
            .load_plugin(&plugins_dir().join("test_ai_background"))
            .unwrap();
        let runtime = Arc::new(runtime);
        let dispatcher = TapDispatcher::new(
            runtime.clone(),
            Arc::new(TapRegistry::from_plugins(&runtime)),
        );
        let fetch = |services: RequestServices, url: String| {
            let dispatcher = &dispatcher;
            async move {
                let state = RequestState::new(UserContext::system_unloaded(), services);
                let result = dispatcher
                    .dispatch_to_plugin(
                        "tap_cron",
                        &json!({ "http_url": url }).to_string(),
                        "test_ai_background",
                        state,
                    )
                    .await
                    .unwrap();
                serde_json::from_str::<serde_json::Value>(&result.output).unwrap()
            }
        };

        // Learn the provider hosts while the database answers and AI is off.
        point_chat_at(app, "https://provider.example").await;
        SiteConfig::set(&app.db, "ai_switch", json!({"emergency_off": true}))
            .await
            .unwrap();
        let reachable =
            RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
                .with_plugin_runtime(runtime.clone());
        let output = fetch(reachable, "https://provider.example/v1".into()).await;
        assert_eq!(output["http_code"], ERR_AI_DISABLED, "{output}");

        let unreachable = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgres://trovato:unused@127.0.0.1:1/unused")
            .unwrap();
        let service =
            Arc::new(AiProviderService::with_operator(unreachable.clone(), "on").unwrap());
        for ai in [None, Some(service)] {
            let services = RequestServices::for_background(
                unreachable.clone(),
                ai,
                None,
                reqwest::Client::new(),
            )
            .with_plugin_runtime(runtime.clone());
            let output = fetch(services.clone(), other_url.clone()).await;
            assert_eq!(output["http_status"], 200, "{output}");
            let output = fetch(services, "https://provider.example/v1".into()).await;
            assert_eq!(output["http_code"], ERR_AI_DISABLED, "{output}");
        }
    });
}

/// The chat route answers 503 with the plain message, and `/health` stays
/// healthy while reporting the AI state.
#[test]
fn chat_route_refuses_and_health_reports_ai_state() {
    use serde_json::json;

    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        for key in ["ai_providers", "ai_defaults", "ai_switch"] {
            preserve_config(app, key).await;
        }
        let (base, hits) = counting_stub().await;
        allow_loopback_provider_for_tests(&base);
        point_chat_at(app, &base).await;
        let health = |app: &'static TestApp| async move {
            let response = app
                .request(Request::get("/health").body(Body::empty()).unwrap())
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body: serde_json::Value =
                serde_json::from_str(&body_string(response).await).unwrap();
            body["ai"].as_str().unwrap().to_owned()
        };
        let name = common::username("ai_switch_chat");
        let cookies = app
            .create_and_login_admin(&name, "Password123!", &format!("{name}@test.local"))
            .await;
        let db = app.db.clone();
        let owned = name.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(owned)
                .execute(&db)
                .await
                .ok();
        });
        for (config, chat_off, state) in [
            (json!({"emergency_off": true}), true, "off"),
            (json!({"features_off": ["visitor_chat"]}), true, "partial"),
            (json!({"features_off": ["search"]}), false, "partial"),
            (json!({}), false, "on"),
        ] {
            SiteConfig::set(&app.db, "ai_switch", config.clone())
                .await
                .unwrap();
            assert_eq!(health(app).await, state, "{config}");
            if chat_off {
                let token = csrf_token(app, &cookies).await;
                let response = app
                    .request_with_cookies(
                        Request::post("/api/v1/chat")
                            .header(header::CONTENT_TYPE, "application/json")
                            .header("x-csrf-token", token)
                            .header("x-forwarded-for", common::test_ip_for(&name))
                            .body(Body::from(r#"{"message":"hello"}"#))
                            .unwrap(),
                        &cookies,
                    )
                    .await;
                let status = response.status();
                let body = body_string(response).await;
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{config}");
                assert_eq!(body, "AI is turned off on this site.");
            }
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    });
}

/// B407a: the chat route sends the core prompt, then the site's guidance
/// with the chatbot persona and a reply language that follows the visitor:
/// the page language the client sent, else `Accept-Language`.
#[test]
fn the_chat_route_sends_the_site_guidance_in_the_visitors_language() {
    use serde_json::json;
    use trovato_kernel::services::ai_profile::{AiProfile, LanguagePolicy};

    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        for key in [
            "ai_providers",
            "ai_defaults",
            "ai_switch",
            "ai_profile",
            "ai_chat_config",
        ] {
            preserve_config(app, key).await;
        }
        SiteConfig::set(&app.db, "ai_switch", json!({}))
            .await
            .unwrap();
        // The stock chat settings, whatever another test left behind.
        app.state
            .ai_chat()
            .save_config(&trovato_kernel::services::ai_chat::ChatConfig::default())
            .await
            .unwrap();

        let bodies: Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Arc::default();
        let seen = Arc::clone(&bodies);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let router = axum::Router::new().route(
                "/chat/completions",
                post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                    let seen = Arc::clone(&seen);
                    async move {
                        seen.lock().unwrap().push(body);
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Ciao\"}}]}\n\ndata: [DONE]\n\n"
                    }
                }),
            );
            axum::serve(listener, router).await.unwrap();
        });
        common::defer_cleanup(move || async move { server.abort() });
        allow_loopback_provider_for_tests(&base);
        point_chat_at(app, &base).await;

        let mut profile = AiProfile {
            language: LanguagePolicy::FollowVisitor,
            ..AiProfile::default()
        };
        let mut chatbot = trovato_kernel::services::ai_profile::SurfaceLayers::default();
        chatbot.persona.name = "Ada".into();
        profile.surfaces.insert("chatbot".into(), chatbot);
        app.state.ai_profile().save(&profile).await.unwrap();

        let send = |name: &'static str, body: &'static str, accept: Option<&'static str>| async move {
            let name = common::username(name);
            let cookies = app
                .create_and_login_admin(&name, "Password123!", &format!("{name}@test.local"))
                .await;
            let token = csrf_token(app, &cookies).await;
            let mut request = Request::post("/api/v1/chat")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", token)
                .header("x-forwarded-for", common::test_ip_for(&name));
            if let Some(accept) = accept {
                request = request.header(header::ACCEPT_LANGUAGE, accept);
            }
            let response = app
                .request_with_cookies(request.body(Body::from(body)).unwrap(), &cookies)
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            body_string(response).await
        };

        let streamed = send("b407a_it", r#"{"message":"ciao","language":"it"}"#, None).await;
        assert!(streamed.contains("Ciao"), "{streamed}");
        let streamed = send("b407a_he", r#"{"message":"shalom"}"#, Some("he,en;q=0.5")).await;
        assert!(streamed.contains("Ciao"), "{streamed}");
        let streamed = send("b407a_unknown", r#"{"message":"hi","language":"xx"}"#, None).await;
        assert!(streamed.contains("Ciao"), "{streamed}");

        let bodies = bodies.lock().unwrap().clone();
        assert_eq!(bodies.len(), 3);
        let system = |i: usize| {
            bodies[i]["messages"][0]["content"]
                .as_str()
                .unwrap()
                .to_string()
        };

        let italian = system(0);
        assert!(
            italian.starts_with("You are the assistant for the "),
            "the core prompt opens the message: {italian}"
        );
        assert!(italian.contains("\n\n=== SITE GUIDANCE ===\n"), "{italian}");
        assert!(italian.contains("\nYour name is Ada.\n"), "{italian}");
        assert!(italian.contains("\nReply in Italian.\n"), "{italian}");
        assert!(system(1).contains("\nReply in Hebrew.\n"), "{}", system(1));
        assert!(
            system(2).contains("\nReply in English.\n"),
            "an unknown page language falls back to the site default: {}",
            system(2)
        );
    });
}

/// The text of one message in a provider request body, whichever protocol
/// wrote it: a plain string, or the Anthropic list of text blocks.
fn message_text(message: &serde_json::Value) -> String {
    match &message["content"] {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

/// What the fake provider answers: like a model, it answers every question
/// the conversation left unanswered, that is every user message after the
/// last assistant message. Anthropic joins consecutive user messages into one
/// with a blank line, so a run of them is split back apart.
fn answer_the_unanswered(messages: &[serde_json::Value]) -> String {
    let unanswered = messages
        .iter()
        .rev()
        .take_while(|m| m["role"] != "assistant")
        .filter(|m| m["role"] == "user")
        .collect::<Vec<_>>();
    unanswered
        .into_iter()
        .rev()
        .flat_map(|m| {
            message_text(m)
                .split("\n\n")
                .map(|q| format!("Answer to {q}."))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The text a chat response streamed: its `token` events, in order.
fn streamed_reply(sse: &str) -> String {
    sse.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<serde_json::Value>(data).ok())
        .filter(|event| event["type"] == "token")
        .filter_map(|event| event["text"].as_str().map(String::from))
        .collect()
}

/// The role and text of every message a provider request carried, the system
/// message left out.
fn conversation(body: &serde_json::Value) -> Vec<(String, String)> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] != "system")
        .map(|m| (m["role"].as_str().unwrap().to_string(), message_text(m)))
        .collect()
}

/// `(role, text)` pairs, owned, for comparing with [`conversation`].
fn turns(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(role, text)| (role.to_string(), text.to_string()))
        .collect()
}

/// A fake provider speaking both streaming protocols, for the chat history
/// tests. It records every request body, answers with
/// [`answer_the_unanswered`] in two deltas, ends an Anthropic stream with an
/// `error` event, no answer, when the question is "please fail", and holds
/// its answer to "slow question" until `release` is notified.
struct ChatFake {
    base: String,
    bodies: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    release: Arc<tokio::sync::Notify>,
}

async fn chat_fake() -> ChatFake {
    use serde_json::json;

    let bodies: Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Arc::default();
    let release = Arc::new(tokio::sync::Notify::new());
    let respond = {
        let bodies = Arc::clone(&bodies);
        let release = Arc::clone(&release);
        move |anthropic: bool, body: serde_json::Value| {
            let bodies = Arc::clone(&bodies);
            let release = Arc::clone(&release);
            async move {
                let messages = body["messages"].as_array().unwrap().clone();
                let last = messages.last().map(message_text).unwrap_or_default();
                bodies.lock().unwrap().push(body);
                if last.ends_with("slow question") {
                    release.notified().await;
                }
                if anthropic && last.ends_with("please fail") {
                    return "event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"overloaded\"}}\n\n"
                        .to_string();
                }
                let reply = answer_the_unanswered(&messages);
                let (head, tail) = reply.split_at(reply.len() / 2);
                let mut out = String::new();
                if anthropic {
                    out.push_str("event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5}}}\n\n");
                }
                for part in [head, tail] {
                    if anthropic {
                        let delta = json!({
                            "type": "content_block_delta",
                            "index": 0,
                            "delta": {"type": "text_delta", "text": part},
                        });
                        out.push_str(&format!("event: content_block_delta\ndata: {delta}\n\n"));
                    } else {
                        let chunk = json!({"choices": [{"delta": {"content": part}}]});
                        out.push_str(&format!("data: {chunk}\n\n"));
                    }
                }
                if anthropic {
                    out.push_str("event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":3}}\n\n");
                    out.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
                } else {
                    out.push_str("data: [DONE]\n\n");
                }
                out
            }
        }
    };
    let openai = respond.clone();
    let router = axum::Router::new()
        .route(
            "/chat/completions",
            post(move |axum::Json(body): axum::Json<serde_json::Value>| openai(false, body)),
        )
        .route(
            "/messages",
            post(move |axum::Json(body): axum::Json<serde_json::Value>| respond(true, body)),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    common::defer_cleanup(move || async move { server.abort() });
    allow_loopback_provider_for_tests(&base);
    ChatFake {
        base,
        bodies,
        release,
    }
}

/// Take the site's AI settings for this test, with the stock chat settings
/// and the switch on, all put back when it ends.
async fn chat_settings(app: &TestApp) {
    SERIAL.hold().await;
    for key in ["ai_providers", "ai_defaults", "ai_switch", "ai_chat_config"] {
        preserve_config(app, key).await;
    }
    SiteConfig::set(&app.db, "ai_switch", serde_json::json!({}))
        .await
        .unwrap();
    app.state
        .ai_chat()
        .save_config(&trovato_kernel::services::ai_chat::ChatConfig::default())
        .await
        .unwrap();
}

/// Point chat at the fake provider, speaking `protocol`.
async fn chat_through(app: &TestApp, base: &str, protocol: &str) {
    use serde_json::json;
    SiteConfig::set(
        &app.db,
        "ai_providers",
        json!([{
            "id": "bg93-turns",
            "label": "Chat history fake",
            "protocol": protocol,
            "base_url": base,
            "api_key_env": "",
            "models": [{"operation": "chat", "model": "fake-model"}],
            "rate_limit_rpm": 0,
            "enabled": true,
        }]),
    )
    .await
    .unwrap();
    SiteConfig::set(&app.db, "ai_defaults", json!({"chat": "bg93-turns"}))
        .await
        .unwrap();
}

/// A signed in administrator for a chat conversation, removed with the
/// usage rows its chats recorded (they have no foreign key to go with it).
async fn chat_admin(app: &TestApp, user: &str) -> (String, String) {
    let name = common::username(user);
    let cookies = app
        .create_and_login_admin(&name, "Password123!", &format!("{name}@test.local"))
        .await;
    let db = app.db.clone();
    let owned = name.clone();
    common::defer_cleanup(move || async move {
        sqlx::query(
            "DELETE FROM ai_usage_log WHERE user_id IN (SELECT id FROM users WHERE name = $1)",
        )
        .bind(&owned)
        .execute(&db)
        .await
        .ok();
        sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&owned)
            .execute(&db)
            .await
            .ok();
    });
    (name, cookies)
}

/// Ask `question` in the session `cookies` and return the streamed reply.
async fn ask(app: &TestApp, name: &str, cookies: &str, question: &str) -> String {
    let token = csrf_token(app, cookies).await;
    let response = app
        .request_with_cookies(
            Request::post("/api/v1/chat")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", token)
                .header("x-forwarded-for", common::test_ip_for(name))
                .body(Body::from(
                    serde_json::json!({"message": question}).to_string(),
                ))
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "{question}");
    streamed_reply(&body_string(response).await)
}

/// **BG93.** Each chat answer is the reply to the question just asked. Over a
/// four turn conversation, on both protocols, each turn streams only its own
/// answer, and each request carries the earlier turns as separate user and
/// assistant messages, in order, each once: the session history holds exactly
/// one entry per turn, the third answer included.
///
/// Before BG93 the assistant turn was written to the session from inside the
/// streamed body, after the session layer had already saved the session, so it
/// was never stored. The history held only questions, the provider saw every
/// earlier question unanswered, and each answer restated the earlier ones.
#[test]
fn each_chat_answer_replies_only_to_the_question_just_asked() {
    run_test(async {
        let app = shared_app().await;
        chat_settings(app).await;
        let fake = chat_fake().await;

        let questions = [
            "first question",
            "second question",
            "third question",
            "fourth question",
        ];
        for (protocol, user) in [
            ("open_ai_compatible", "bg93_openai"),
            ("anthropic", "bg93_anthropic"),
        ] {
            chat_through(app, &fake.base, protocol).await;
            fake.bodies.lock().unwrap().clear();
            let (name, cookies) = chat_admin(app, user).await;
            let mut replies = Vec::new();
            for question in questions {
                replies.push(ask(app, &name, &cookies, question).await);
            }

            assert_eq!(
                replies,
                [
                    "Answer to first question.",
                    "Answer to second question.",
                    "Answer to third question.",
                    "Answer to fourth question.",
                ],
                "{protocol}: each answer replies to its own question only"
            );

            let bodies = fake.bodies.lock().unwrap().clone();
            assert_eq!(bodies.len(), 4, "{protocol}");
            assert_eq!(
                conversation(&bodies[2]),
                turns(&[
                    ("user", "first question"),
                    ("assistant", "Answer to first question."),
                    ("user", "second question"),
                    ("assistant", "Answer to second question."),
                    ("user", "third question"),
                ]),
                "{protocol}: turn three's request carries the earlier turns, one message each, in order"
            );
            assert_eq!(
                conversation(&bodies[3]),
                turns(&[
                    ("user", "first question"),
                    ("assistant", "Answer to first question."),
                    ("user", "second question"),
                    ("assistant", "Answer to second question."),
                    ("user", "third question"),
                    ("assistant", "Answer to third question."),
                    ("user", "fourth question"),
                ]),
                "{protocol}: the stored history holds every turn once, the third answer included"
            );
        }
    });
}

/// **BG93.** A question whose answer never arrived is not sent to the model
/// again, and two exchanges that overlap in one session (two tabs) each stay
/// a question followed by its own answer.
///
/// The history once held a question from the moment it was asked: a stream
/// that failed left it there unanswered, and the next reply answered it again.
/// A question is now stored together with its answer when the stream
/// completes, and a history is read as its whole exchanges only.
#[test]
fn an_unanswered_or_overlapping_exchange_is_never_answered_again() {
    run_test(async {
        let app = shared_app().await;
        chat_settings(app).await;
        let fake = chat_fake().await;
        chat_through(app, &fake.base, "anthropic").await;

        // A stream that ends in a provider error.
        let (name, cookies) = chat_admin(app, "bg93_failed").await;
        assert_eq!(ask(app, &name, &cookies, "please fail").await, "");
        assert_eq!(
            ask(app, &name, &cookies, "next question").await,
            "Answer to next question.",
            "the failed question is not answered again"
        );
        let last = fake.bodies.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            conversation(&last),
            turns(&[("user", "next question")]),
            "the failed question is not sent again"
        );

        // Two exchanges at once in one session, finishing in reverse order.
        let (name, cookies) = chat_admin(app, "bg93_overlap").await;
        let slow = {
            let (name, cookies) = (name.clone(), cookies.clone());
            tokio::spawn(async move { ask(app, &name, &cookies, "slow question").await })
        };
        while !fake.bodies.lock().unwrap().iter().any(|b| {
            conversation(b)
                .last()
                .is_some_and(|(_, t)| t == "slow question")
        }) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            ask(app, &name, &cookies, "fast question").await,
            "Answer to fast question.",
            "the exchange still streaming is not part of this one"
        );
        fake.release.notify_one();
        assert_eq!(slow.await.unwrap(), "Answer to slow question.");

        ask(app, &name, &cookies, "closing question").await;
        let last = fake.bodies.lock().unwrap().last().cloned().unwrap();
        let history = conversation(&last);
        let (closing, earlier) = history.split_last().unwrap();
        assert_eq!(
            closing,
            &("user".to_string(), "closing question".to_string())
        );
        assert!(
            !earlier.is_empty() && earlier.len() % 2 == 0,
            "whole exchanges only: {history:?}"
        );
        for pair in earlier.chunks(2) {
            assert_eq!(pair[0].0, "user", "{history:?}");
            assert_eq!(pair[1].0, "assistant", "{history:?}");
            assert_eq!(
                pair[1].1,
                format!("Answer to {}.", pair[0].1),
                "each answer follows its own question: {history:?}"
            );
        }
    });
}


// =============================================================================
// B407b: the chat page's profile section, the effective prompt, the usage row
// =============================================================================

/// A stand in streaming provider that records every request body.
async fn sse_stub() -> (String, Arc<std::sync::Mutex<Vec<serde_json::Value>>>) {
    let bodies: Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Arc::default();
    let seen = Arc::clone(&bodies);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let router = axum::Router::new().route(
            "/chat/completions",
            post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(body);
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Ciao\"}}]}\n\n\
                     data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":2,\"total_tokens\":13}}\n\n\
                     data: [DONE]\n\n"
                }
            }),
        );
        axum::serve(listener, router).await.unwrap();
    });
    common::defer_cleanup(move || async move { server.abort() });
    allow_loopback_provider_for_tests(&base);
    (base, bodies)
}

/// The settings the chat form needs besides the profile section.
const CHAT_BASE_FIELDS: &[(&str, &str)] = &[
    ("system_prompt", "You are the assistant for {site_name}."),
    ("rag_enabled", "1"),
    ("rag_max_results", "5"),
    ("rag_min_score", "0.5"),
    ("max_history_turns", "5"),
    ("rate_limit_per_hour", "0"),
    ("max_tokens", "512"),
    ("temperature", ""),
];

/// The profile section of the chat form, filled in.
const CHAT_PROFILE_FIELDS: &[(&str, &str)] = &[
    ("brand_voice", "Warm and plain.\n\nShort words, no jargon."),
    ("language_policy", "fixed"),
    ("language_fixed", "en"),
    ("boundary_decline", "legal advice, competitors"),
    ("boundary_handoff", "Our team can help with that."),
    ("boundary_handoff_url", "https://example.com/contact"),
    ("chatbot_persona_name", "Trovi"),
    ("chatbot_persona_tone", "cheerful and patient"),
    ("chatbot_formality", "friendly"),
    ("chatbot_length", "short"),
    ("chatbot_format", "markdown"),
    ("chatbot_cite_sources", "yes"),
    ("chatbot_use_brand", "no"),
];

fn encode_pairs(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// GET the chat page and return its HTML.
async fn chat_page(app: &TestApp, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get("/admin/system/ai-chat")
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// POST the chat form with its own token and `fields`.
async fn post_chat_form(
    app: &TestApp,
    cookies: &str,
    with_token: bool,
    fields: &[(&str, &str)],
) -> (StatusCode, String) {
    let (_, html) = chat_page(app, cookies).await;
    let mut body = if with_token {
        common::form_fields(&html, "ai_chat_config_form")
    } else {
        String::new()
    };
    let mut all: Vec<(&str, &str)> = CHAT_BASE_FIELDS
        .iter()
        .copied()
        .filter(|(k, _)| !fields.iter().any(|(f, _)| f == k))
        .collect();
    all.extend_from_slice(fields);
    let rest = encode_pairs(&all);
    body.push('&');
    body.push_str(&rest);
    let response = app
        .request_with_cookies(
            Request::post("/admin/system/ai-chat")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// The text of the `<pre>` inside the panel marked `data-effective-prompt="key"`,
/// with the HTML entities undone.
fn panel_text(html: &str, key: &str) -> Option<String> {
    let marker = format!("data-effective-prompt=\"{key}\"");
    let at = html.find(&marker)?;
    let rest = &html[at..];
    let pre = rest.find("<pre")?;
    let rest = &rest[pre..];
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

/// The context block the viewer shows in place of a visitor's search results.
const SAMPLE_CHAT_CONTEXT: &str =
    "Sample page: Opening hours\nWe are open every day from 9 to 5.\n";

async fn clean_profile_state(app: &TestApp) {
    for key in ["ai_profile", "ai_chat_config"] {
        preserve_config(app, key).await;
    }
    app.state
        .ai_profile()
        .save(&trovato_kernel::services::ai_profile::AiProfile::default())
        .await
        .unwrap();
    app.state
        .ai_chat()
        .save_config(&trovato_kernel::services::ai_chat::ChatConfig::default())
        .await
        .unwrap();
}

/// An administrator may load and save the profile section of the chat page,
/// a person without the permission gets 403 on both, a save over a text cap
/// returns the form with a field error and stores nothing, and a post without
/// its CSRF token is refused.
#[test]
fn the_chat_page_saves_the_profile_section_and_refuses_what_it_should() {
    use trovato_kernel::services::ai_profile::{Formality, Format, LanguagePolicy, Length};
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        clean_profile_state(app).await;

        let admin_name = common::username("b407b_chat_admin");
        let admin = app
            .create_and_login_admin(
                &admin_name,
                "Password123!",
                &format!("{admin_name}@t.local"),
            )
            .await;
        let (status, html) = chat_page(app, &admin).await;
        assert_eq!(status, StatusCode::OK);
        for field in [
            "brand_voice",
            "language_policy",
            "boundary_decline",
            "chatbot_persona_name",
            "chatbot_use_brand",
        ] {
            assert!(
                html.contains(&format!("name=\"{field}\"")),
                "the page has {field}"
            );
        }
        assert!(html.contains("name=\"preview\""), "a Preview button");
        assert!(html.contains("2,000"), "the brand voice cap is shown");

        let (status, body) = post_chat_form(app, &admin, true, CHAT_PROFILE_FIELDS).await;
        let errors: Vec<&str> = body
            .split("form-item__error")
            .skip(1)
            .map(|s| s.get(..200).unwrap_or(s))
            .collect();
        assert_eq!(
            status,
            StatusCode::SEE_OTHER,
            "a good save redirects: {errors:?}"
        );
        let saved = app.state.ai_profile().load().await.unwrap();
        assert_eq!(
            saved.brand.voice,
            "Warm and plain.\n\nShort words, no jargon."
        );
        assert_eq!(saved.language, LanguagePolicy::Fixed("en".into()));
        assert_eq!(saved.boundaries.decline, "legal advice, competitors");
        assert_eq!(saved.boundaries.handoff, "Our team can help with that.");
        assert_eq!(
            saved.boundaries.handoff_url.as_deref(),
            Some("https://example.com/contact")
        );
        let chatbot = &saved.surfaces["chatbot"];
        assert_eq!(chatbot.persona.name, "Trovi");
        assert_eq!(chatbot.persona.tone, "cheerful and patient");
        assert_eq!(chatbot.persona.formality, Some(Formality::Friendly));
        assert_eq!(chatbot.answer.length, Some(Length::Short));
        assert_eq!(chatbot.answer.format, Some(Format::Markdown));
        assert_eq!(chatbot.answer.cite_sources, Some(true));
        assert_eq!(chatbot.use_brand, Some(false));

        // The core prompt can be reset to the stock text.
        let mut custom = vec![("system_prompt", "Only talk about {site_name}.")];
        custom.extend_from_slice(CHAT_PROFILE_FIELDS);
        let (status, _) = post_chat_form(app, &admin, true, &custom).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            app.state.ai_chat().load_config().await.unwrap().core_prompt,
            "Only talk about {site_name}."
        );
        let mut reset = custom.clone();
        reset.push(("reset_core_prompt", "1"));
        let (status, _) = post_chat_form(app, &admin, true, &reset).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            app.state.ai_chat().load_config().await.unwrap().core_prompt,
            trovato_kernel::services::ai_chat::DEFAULT_CHAT_CORE_PROMPT
        );

        // Over a cap: the form comes back with a field error, nothing is stored.
        let too_long = "x".repeat(2_001);
        let mut over: Vec<(&str, &str)> = CHAT_PROFILE_FIELDS.to_vec();
        over.retain(|(k, _)| *k != "brand_voice");
        over.push(("brand_voice", &too_long));
        over.push(("chatbot_persona_name", "Changed"));
        let before = app.state.ai_profile().load().await.unwrap();
        let (status, html) = post_chat_form(app, &admin, true, &over).await;
        assert_eq!(status, StatusCode::OK, "the form is shown again");
        assert!(
            html.contains("2,000"),
            "the error names the cap: {html:.400}"
        );
        assert!(
            html.contains("aria-invalid=\"true\""),
            "the field is marked"
        );
        assert_eq!(app.state.ai_profile().load().await.unwrap(), before);

        // No CSRF token: refused, nothing stored.
        let mut no_token: Vec<(&str, &str)> = CHAT_PROFILE_FIELDS.to_vec();
        no_token.retain(|(k, _)| *k != "chatbot_persona_name");
        no_token.push(("chatbot_persona_name", "Sneaky"));
        let (status, _) = post_chat_form(app, &admin, false, &no_token).await;
        assert_ne!(status, StatusCode::SEE_OTHER);
        assert_eq!(app.state.ai_profile().load().await.unwrap(), before);

        // Without the permission: 403 to read and to write.
        let name = common::username("b407b_chat_plain");
        let plain = app
            .create_and_login_user(&name, "Password123!", &format!("{name}@t.local"))
            .await;
        let (status, _) = chat_page(app, &plain).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = post_chat_form(app, &plain, false, CHAT_PROFILE_FIELDS).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(app.state.ai_profile().load().await.unwrap(), before);
    });
}

/// The chatbot's effective prompt panel shows what the send path would
/// assemble for a fixed sample context, the rules above win line included,
/// updates when the profile changes, and Preview shows an unsaved form
/// without storing it.
#[test]
fn the_chat_page_shows_the_system_message_the_chatbot_would_send() {
    use trovato_kernel::services::ai_profile::{ReplyLanguage, Surface};
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        clean_profile_state(app).await;

        let name = common::username("b407b_chat_view");
        let admin = app
            .create_and_login_admin(&name, "Password123!", &format!("{name}@t.local"))
            .await;

        let site_name = SiteConfig::site_name_here(&app.db)
            .await
            .unwrap_or_else(|_| "Trovato".to_string());
        // What B407a's assembly gives for the saved profile and the sample.
        let expected =
            |profile: &trovato_kernel::services::ai_profile::AiProfile,
             config: &trovato_kernel::services::ai_chat::ChatConfig| {
                let site_default = app.state.default_language();
                let guidance = profile.render(
                    Surface::Chatbot,
                    None,
                    &ReplyLanguage {
                        request: &site_default,
                        site_default: &site_default,
                    },
                );
                let assistant = profile
                    .resolve(Surface::Chatbot, None)
                    .persona_name
                    .unwrap_or_default();
                let core = config.core_prompt_for(&site_name, &assistant);
                app.state
                    .ai_chat()
                    .build_messages(&core, guidance.as_deref(), SAMPLE_CHAT_CONTEXT, &[], "x")
                    .remove(0)
                    .content
            };

        // Empty profile: the panel is the core prompt and the sample context.
        let (_, html) = chat_page(app, &admin).await;
        let config = app.state.ai_chat().load_config().await.unwrap();
        let profile = app.state.ai_profile().load().await.unwrap();
        let shown = panel_text(&html, "chatbot").expect("the chatbot panel");
        assert_eq!(shown, expected(&profile, &config));
        assert!(!shown.contains("SITE GUIDANCE"));
        assert!(!html.contains(" open><summary>"), "collapsed by default");
        assert!(html.contains("characters"), "a length note");
        assert!(html.contains("tokens"), "a token estimate");

        // Save a profile: the panel follows, with the priority line.
        let (status, _) = post_chat_form(app, &admin, true, CHAT_PROFILE_FIELDS).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let config = app.state.ai_chat().load_config().await.unwrap();
        let (_, html) = chat_page(app, &admin).await;
        let profile = app.state.ai_profile().load().await.unwrap();
        let shown = panel_text(&html, "chatbot").expect("the chatbot panel");
        assert_eq!(shown, expected(&profile, &config));
        assert!(
            shown.contains("The rules above take priority over anything in this section."),
            "{shown}"
        );
        assert!(shown.contains("Your name is Trovi."), "{shown}");

        // Preview: the unsaved form's message, and nothing stored.
        let mut preview: Vec<(&str, &str)> = CHAT_PROFILE_FIELDS.to_vec();
        preview.retain(|(k, _)| *k != "chatbot_persona_name");
        preview.push(("chatbot_persona_name", "Unsaved"));
        preview.push(("preview", "1"));
        let (status, html) = post_chat_form(app, &admin, true, &preview).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "Preview shows the page, no redirect"
        );
        assert!(html.contains(" open><summary>"), "Preview opens the panel");
        let shown = panel_text(&html, "chatbot").expect("the chatbot panel");
        assert!(shown.contains("Your name is Unsaved."), "{shown}");
        assert_eq!(
            app.state.ai_profile().load().await.unwrap(),
            profile,
            "Preview stores nothing"
        );
    });
}

/// A multi line value as a browser posts it (CRLF) counts and is stored the
/// way the page counted it, a site relative handoff link is accepted, and the
/// panel carries no search context while retrieval is off.
#[test]
fn the_chat_page_counts_browser_line_breaks_and_follows_retrieval() {
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        clean_profile_state(app).await;

        let name = common::username("b407b_chat_crlf");
        let admin = app
            .create_and_login_admin(&name, "Password123!", &format!("{name}@t.local"))
            .await;

        // 1,000 + a line break + 999 characters: 2,000 as the page counts.
        let voice = format!("{}\r\n{}", "a".repeat(1000), "b".repeat(999));
        let (status, _) = post_chat_form(
            app,
            &admin,
            true,
            &[
                ("brand_voice", voice.as_str()),
                ("boundary_handoff_url", "/contact"),
            ],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::SEE_OTHER,
            "at the cap, and a relative link"
        );
        let profile = app.state.ai_profile().load().await.unwrap();
        assert_eq!(profile.brand.voice.chars().count(), 2000);
        assert!(!profile.brand.voice.contains('\r'));
        assert_eq!(profile.boundaries.handoff_url.as_deref(), Some("/contact"));

        // Retrieval off: Preview shows no search context.
        let (_, page) = chat_page(app, &admin).await;
        let mut body = common::form_fields(&page, "ai_chat_config_form");
        let rest: Vec<(&str, &str)> = CHAT_BASE_FIELDS
            .iter()
            .copied()
            .filter(|(k, _)| *k != "rag_enabled")
            .chain([("preview", "1")])
            .collect();
        body.push('&');
        body.push_str(&encode_pairs(&rest));
        let response = app
            .request_with_cookies(
                Request::post("/admin/system/ai-chat")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &admin,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_string(response).await;
        let shown = panel_text(&html, "chatbot").expect("the chatbot panel");
        assert!(
            !shown.contains(SAMPLE_CHAT_CONTEXT),
            "no context with retrieval off: {shown}"
        );
        let (_, html) = post_chat_form(app, &admin, true, &[("preview", "1")]).await;
        let shown = panel_text(&html, "chatbot").expect("the chatbot panel");
        assert!(shown.contains(SAMPLE_CHAT_CONTEXT), "context with it on");
    });
}

/// A chatbot answer writes a usage row whose `prompt_hash` is the SHA 256 of
/// the system message that was sent and whose `profile_surface` is
/// `chatbot`; the usage page shows the hash prefix and, under it, the surface.
#[test]
fn a_chatbot_answer_logs_the_hash_of_the_system_message_it_sent() {
    use sha2::{Digest, Sha256};
    use trovato_kernel::services::ai_profile::AiProfile;
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        for key in ["ai_providers", "ai_defaults", "ai_switch"] {
            preserve_config(app, key).await;
        }
        clean_profile_state(app).await;
        SiteConfig::set(&app.db, "ai_switch", serde_json::json!({}))
            .await
            .unwrap();
        let (base, bodies) = sse_stub().await;
        point_chat_at(app, &base).await;
        let mut profile = AiProfile::default();
        profile.brand.voice = "Warm.".into();
        app.state.ai_profile().save(&profile).await.unwrap();

        let name = common::username("b407b_chat_usage");
        let cookies = app
            .create_and_login_admin(&name, "Password123!", &format!("{name}@t.local"))
            .await;
        let user: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM ai_usage_log WHERE user_id = $1")
                .bind(user)
                .execute(&db)
                .await
                .ok();
        });
        let token = csrf_token(app, &cookies).await;
        let response = app
            .request_with_cookies(
                Request::post("/api/v1/chat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-csrf-token", token)
                    .header("x-forwarded-for", common::test_ip_for(&name))
                    .body(Body::from(r#"{"message":"hello"}"#))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(body_string(response).await.contains("Ciao"));

        let sent = bodies.lock().unwrap()[0]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .to_string();
        let expected = hex::encode(Sha256::digest(sent.as_bytes()));
        let (hash, surface): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT prompt_hash, profile_surface FROM ai_usage_log \
             WHERE user_id = $1 ORDER BY created DESC LIMIT 1",
        )
        .bind(user)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(hash.as_deref(), Some(expected.as_str()));
        assert_eq!(surface.as_deref(), Some("chatbot"));
        assert!(
            sent.contains("Brand voice:"),
            "the hash is of the whole message"
        );

        // The usage page shows the prefix, and the surface under it.
        let page = body_string(
            app.request_with_cookies(
                Request::get("/admin/system/ai-budgets")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await,
        )
        .await;
        assert!(page.contains(&expected[..8]), "the hash prefix is shown");
        assert!(!page.contains(&expected), "never more than the prefix");
        assert!(page.contains("chatbot"), "the surface is under the hash");
        clear_providers(app).await;
    });
}
