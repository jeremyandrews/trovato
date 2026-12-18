#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The AI provider "Test" button route (B300) answers JSON in every case,
//! including a body the form extractor itself refuses.
//!
//! `static/js/ai-admin.js` used to submit `.js-test-connection` with
//! `fetch(form.action, { body: new FormData(form) })`, which a browser sends
//! as `multipart/form-data`. The route took `Form(form): Form<CsrfOnlyForm>`,
//! which only accepts `application/x-www-form-urlencoded`: axum rejected the
//! multipart body before the handler ran, with a plain text rejection body,
//! so the script's `data.latency_ms` read as `undefined` ("Latency:
//! undefinedms") despite the handler's own doc comment promising JSON in all
//! cases.
//!
//! The fix is two-sided: the script now sends the body urlencoded, and the
//! route extracts `Form` by hand so that even a wrongly encoded body answers
//! in the same `{success, message, latency_ms}` shape the handler's other
//! failure branches already use.
//!
//! These tests hit the route directly, as a client would, rather than the
//! handler function: one posts the urlencoded body the fixed script now
//! sends, the other posts the multipart body the old script sent (and a
//! misbehaving or out of date client still could), proving both land on the
//! same JSON contract.

mod common;

/// The site-wide AI rows (`ai_providers`, `ai_defaults`, `ai_switch`), under the name
/// every file that writes them takes.
static AI_SETTINGS: common::SiteLock = common::SiteLock::new("ai_settings");

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::services::ai_provider::{
    AiOperationType, AiProviderConfig, OperationModel, ProviderProtocol,
};
use uuid::Uuid;

/// The value of the hidden input `name` in `html`, as the browser submits it.
fn hidden_value(html: &str, name: &str) -> String {
    let needle = format!(r#"name="{name}" value=""#);
    let at = html
        .find(&needle)
        .unwrap_or_else(|| panic!("a {name} field"))
        + needle.len();
    html[at..at + html[at..].find('"').unwrap()].to_string()
}

async fn body_json(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1_000_000)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "response body was not JSON ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

/// Save a provider whose base URL the connection test refuses (loopback), sign in an admin, and
/// return the provider id, the login cookies and the list page's test form
/// fields (`_token`, `_form_build_id`), as the script would submit them.
async fn provider_and_form(app: &TestApp, tag: &str) -> (String, String, String, String) {
    let name = common::username(tag);
    let cookies = app
        .create_and_login_admin(
            &name,
            "correct-horse-battery-staple",
            &format!("{name}@test.local"),
        )
        .await;
    let id = Uuid::new_v4().to_string();
    let providers = app.state.ai_providers();
    providers
        .save_provider(AiProviderConfig {
            id: id.clone(),
            label: "B300 provider".to_string(),
            protocol: ProviderProtocol::Anthropic,
            base_url: "http://127.0.0.1:9/never-answers".to_string(),
            api_key_env: "TROVATO_B300_TEST_KEY_UNSET".to_string(),
            models: vec![OperationModel {
                operation: AiOperationType::Chat,
                model: "none".to_string(),
            }],
            rate_limit_rpm: 0,
            enabled: true,
        })
        .await
        .unwrap();
    let cleanup_id = id.clone();
    let state = app.state.clone();
    common::defer_cleanup(move || async move {
        let _ = state.ai_providers().delete_provider(&cleanup_id).await;
    });

    let page = app
        .request_with_cookies(
            Request::get("/admin/system/ai-providers")
                .body(Body::empty())
                .unwrap(),
            &cookies,
        )
        .await;
    assert_eq!(page.status(), StatusCode::OK);
    let html = String::from_utf8_lossy(
        &axum::body::to_bytes(page.into_body(), 5_000_000)
            .await
            .unwrap(),
    )
    .to_string();
    (
        id,
        cookies,
        hidden_value(&html, "_token"),
        hidden_value(&html, "_form_build_id"),
    )
}

#[test]
fn a_urlencoded_post_the_fixed_script_now_sends_reaches_the_handler() {
    run_test(async {
        // The AI providers, defaults and switch are site-wide rows: one turn at them,
        // in this process and the other copy.
        AI_SETTINGS.hold().await;
        let app = shared_app().await;
        let (id, cookies, token, build_id) = provider_and_form(app, "b300urlencoded").await;

        let form = format!(
            "_token={}&_form_build_id={}",
            urlencoding::encode(&token),
            urlencoding::encode(&build_id)
        );
        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/system/ai-providers/{id}/test"))
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(form))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);
        let json = body_json(response).await;
        // The connection test ran and refused the loopback address: its own
        // message, not a CSRF, lookup or extractor refusal.
        assert_eq!(json["success"], false, "{json}");
        assert_eq!(
            json["message"], "URL must not target private, loopback, or link-local addresses.",
            "the handler should have run the test: {json}"
        );
        assert!(json["latency_ms"].is_number(), "{json}");
    });
}

#[test]
fn a_multipart_post_the_old_script_sent_still_gets_the_json_failure_shape() {
    run_test(async {
        // The AI providers, defaults and switch are site-wide rows: one turn at them,
        // in this process and the other copy.
        AI_SETTINGS.hold().await;
        let app = shared_app().await;
        let (id, cookies, token, build_id) = provider_and_form(app, "b300multipart").await;

        // Exactly what `new FormData(form)` produced before the fix: a
        // multipart body carrying the same fields.
        let boundary = "b300TestBoundary";
        let part = |name: &str, value: &str| {
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
        };
        let multipart_body = format!(
            "{}{}--{boundary}--\r\n",
            part("_token", &token),
            part("_form_build_id", &build_id)
        );

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/system/ai-providers/{id}/test"))
                    .header(
                        header::CONTENT_TYPE,
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(multipart_body))
                    .unwrap(),
                &cookies,
            )
            .await;

        // Never axum's plain text rejection: the same shape every other
        // failure in this handler answers with.
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let json = body_json(response).await;
        assert_eq!(json["success"], false);
        assert_eq!(json["code"], "invalid_request", "{json}");
        assert_eq!(json["message"], "Invalid request.");
        assert!(json["latency_ms"].is_number(), "{json}");
    });
}

#[test]
fn a_second_post_with_the_token_the_first_answer_returned_reaches_the_handler() {
    run_test(async {
        // The AI providers, defaults and switch are site-wide rows: one turn at them,
        // in this process and the other copy.
        AI_SETTINGS.hold().await;
        let app = shared_app().await;
        let (id, cookies, token, build_id) = provider_and_form(app, "b300twice").await;

        let post = |token: String| {
            let form = format!(
                "_token={}&_form_build_id={}",
                urlencoding::encode(&token),
                urlencoding::encode(&build_id)
            );
            let cookies = cookies.clone();
            let id = id.clone();
            async move {
                body_json(
                    app.request_with_cookies(
                        Request::post(format!("/admin/system/ai-providers/{id}/test"))
                            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                            .body(Body::from(form))
                            .unwrap(),
                        &cookies,
                    )
                    .await,
                )
                .await
            }
        };

        let first = post(token.clone()).await;
        assert_ne!(first["message"], "CSRF validation failed.", "{first}");
        let fresh = first["csrf_token"].as_str().expect("a fresh token");
        assert_ne!(fresh, token);

        // The first token is spent; a replay is refused, and the answer
        // still carries a token that works.
        let replay = post(token).await;
        assert_eq!(replay["message"], "CSRF validation failed.", "{replay}");

        let second = post(fresh.to_string()).await;
        assert_ne!(second["message"], "CSRF validation failed.", "{second}");
        assert!(second["latency_ms"].is_number(), "{second}");
    });
}
