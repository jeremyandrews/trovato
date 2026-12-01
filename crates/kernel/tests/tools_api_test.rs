//! The generic JSON API over the tool registry (B419a), `/api/v1/tools`.
//!
//! Committed before `crates/kernel/src/routes/tools_api.rs` exists; see
//! `tools_registry_test.rs` for why this is deliberate.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::models::api_token::ApiToken;
use uuid::Uuid;

async fn mint(app: &TestApp, user_id: Uuid) -> String {
    let (_, raw) = ApiToken::create(&app.db, user_id, "tools api test", None)
        .await
        .expect("mint token");
    raw
}

async fn bearer_get(app: &TestApp, path: &str, token: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .request(
            Request::get(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4_000_000).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn bearer_post(
    app: &TestApp,
    path: &str,
    token: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let response = app
        .request(
            Request::post(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4_000_000).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// `GET /api/v1/tools` lists only what this caller's permission grants: a
/// caller holding `access content` alone sees the read tools, but not
/// `item_create` (`create content`). The same split `item_create` is
/// refused for at the invoker (`tools_registry_test.rs`).
#[test]
fn get_tools_lists_only_what_the_caller_may_call() {
    run_test(async {
        let app = shared_app().await;
        let (user_id, _cookies) =
            common::user_holding(app, "b419a_tools_list", &["access content"]).await;
        let token = mint(app, user_id).await;

        let (status, body) = bearer_get(app, "/api/v1/tools", &token).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let names: Vec<&str> = body["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"item_list"), "{names:?}");
        assert!(names.contains(&"content_type_list"), "{names:?}");
        assert!(
            !names.contains(&"item_create"),
            "'create content' is not granted: {names:?}"
        );

        let item_list = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "item_list")
            .expect("item_list is listed");
        assert_eq!(item_list["effect"], "read");
        assert!(item_list["input_schema"].is_object());
        assert!(item_list["output_schema"].is_object());
    });
}

#[test]
fn get_one_tool_by_name() {
    run_test(async {
        let app = shared_app().await;
        let (user_id, _cookies) =
            common::user_holding(app, "b419a_tools_get", &["access content"]).await;
        let token = mint(app, user_id).await;

        let (status, body) = bearer_get(app, "/api/v1/tools/content_type_list", &token).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["name"], "content_type_list");

        let (status, _) = bearer_get(app, "/api/v1/tools/no_such_tool", &token).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    });
}

#[test]
fn post_calls_the_tool_through_the_invoker() {
    run_test(async {
        let app = shared_app().await;
        let (user_id, _cookies) =
            common::user_holding(app, "b419a_tools_call", &["access content"]).await;
        let token = mint(app, user_id).await;

        let (status, body) = bearer_post(
            app,
            "/api/v1/tools/content_type_list",
            &token,
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // No `create content`: calling the write tool is forbidden, not merely
        // hidden from the list above.
        let (status, body) = bearer_post(
            app,
            "/api/v1/tools/item_create",
            &token,
            serde_json::json!({"content_type": "page", "title": "nope"}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    });
}
