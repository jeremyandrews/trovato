//! The generic `/api/v1/tools` endpoints, the invoker's refusals and its
//! audit (B419a).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use trovato_kernel::models::api_token::ApiToken;
use trovato_kernel::tools::{
    Channel, Effect, Mode, Principal, Registry, Tool, ToolError, catalog, invoke_in,
};
use uuid::Uuid;

/// A token for `user_id`, deleted again when the test ends, with the user's
/// audit rows.
async fn token_for(app: &TestApp, user_id: Uuid) -> (Uuid, String) {
    let (token, raw) = ApiToken::create(
        &app.db,
        user_id,
        "tools test",
        &trovato_kernel::auth_scope::TokenGrant::full(),
    )
    .await
    .expect("mint token");
    let pool = app.db.clone();
    let id = token.id;
    common::defer_cleanup(move || async move {
        let _ = ApiToken::delete(&pool, id, user_id).await;
        let _ = sqlx::query("DELETE FROM tool_invocation WHERE user_id = $1")
            .bind(user_id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM tool_proposal WHERE user_id = $1")
            .bind(user_id)
            .execute(&pool)
            .await;
    });
    (token.id, raw)
}

async fn call(
    app: &TestApp,
    method: &str,
    path: &str,
    raw: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {raw}"))
        .header(
            "x-forwarded-for",
            format!("10.77.{}.{}", rand_octet(), rand_octet()),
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

fn rand_octet() -> u8 {
    (Uuid::new_v4().as_u128() % 250) as u8 + 1
}

async fn rows(app: &TestApp, user_id: Uuid) -> Vec<sqlx::postgres::PgRow> {
    sqlx::query("SELECT * FROM tool_invocation WHERE user_id = $1 ORDER BY created, id")
        .bind(user_id)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

async fn plain_user(app: &TestApp, prefix: &str, permissions: &[&str]) -> Uuid {
    common::user_holding(app, prefix, permissions).await.0
}

async fn admin_user(app: &TestApp, prefix: &str) -> Uuid {
    let name = common::username(prefix);
    app.create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    common::user_id_of(app, &name).await
}

#[test]
fn a_user_without_the_permission_does_not_see_the_tool_and_is_refused_calling_it() {
    run_test(async {
        let app = shared_app().await;
        let user = plain_user(app, "tools_reader", &["access content"]).await;
        let (_, raw) = token_for(app, user).await;

        let (status, body) = call(app, "GET", "/api/v1/tools", &raw, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let names: Vec<&str> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"item_list"), "{names:?}");
        // item_create is listed for anyone who may read content: its permission is
        // the site wide or the type's own, which the handler decides, so the
        // hidden example is a tool with one fixed permission.
        assert!(!names.contains(&"stage_publish"), "{names:?}");

        let (status, _) = call(app, "GET", "/api/v1/tools/stage_publish", &raw, None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "a hidden tool is not described"
        );

        let (status, body) = call(
            app,
            "POST",
            "/api/v1/tools/stage_publish",
            &raw,
            Some(serde_json::json!({"stage_id": "00000000-0000-0000-0000-000000000000"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

        // The denial is on the record.
        let rows = rows(app, user).await;
        let denied: Vec<_> = rows
            .iter()
            .filter(|r| sqlx::Row::get::<String, _>(*r, "tool") == "stage_publish")
            .collect();
        assert_eq!(denied.len(), 1);
        assert_eq!(
            sqlx::Row::get::<String, _>(denied[0], "outcome"),
            "forbidden"
        );
    });
}

#[test]
fn invalid_input_is_refused_with_a_json_pointer() {
    run_test(async {
        let app = shared_app().await;
        let user = plain_user(app, "tools_badinput", &["access content"]).await;
        let (_, raw) = token_for(app, user).await;

        let (status, body) = call(
            app,
            "POST",
            "/api/v1/tools/item_get",
            &raw,
            Some(serde_json::json!({"id": 5})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["details"][0]["field"], "/id", "{body}");

        let (status, body) = call(
            app,
            "POST",
            "/api/v1/tools/item_get",
            &raw,
            Some(serde_json::json!({"id": "not-a-uuid", "extra": true})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    });
}

#[test]
fn every_api_call_leaves_one_audit_row() {
    run_test(async {
        let app = shared_app().await;
        let user = admin_user(app, "tools_audit").await;
        let (token_id, raw) = token_for(app, user).await;

        let (status, body) = call(
            app,
            "POST",
            "/api/v1/tools/search_query",
            &raw,
            Some(serde_json::json!({"query": "tools audit probe"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let rows = rows(app, user).await;
        assert_eq!(rows.len(), 1, "one call, one row");
        let row = &rows[0];
        use sqlx::Row;
        assert_eq!(row.get::<String, _>("tool"), "search_query");
        assert_eq!(row.get::<String, _>("effect"), "read");
        assert_eq!(row.get::<String, _>("channel"), "api");
        assert_eq!(row.get::<String, _>("credential_kind"), "api_token");
        assert_eq!(row.get::<Option<Uuid>, _>("credential_id"), Some(token_id));
        assert_eq!(row.get::<String, _>("outcome"), "ok");
        assert_eq!(
            row.get::<serde_json::Value, _>("input")["query"],
            "tools audit probe"
        );

        // A write and a delete are recorded too: a token's are proposals.
        let (status, created) = call(
            app,
            "POST",
            "/api/v1/tools/item_create",
            &raw,
            Some(serde_json::json!({"content_type": "page", "title": "tools audit page"})),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        assert!(created["proposal_id"].is_string(), "{created}");
        let id = session_item(app, user, "tools audit victim").await;
        let (status, body) = call(
            app,
            "POST",
            "/api/v1/tools/item_delete",
            &raw,
            Some(serde_json::json!({"id": id})),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let effects: Vec<String> = rows_effects(app, user).await;
        // The read, the create proposal, the person's own create, the delete proposal.
        assert_eq!(effects, ["read", "write", "write", "destructive"]);
    });
}

/// An item made as the person at a browser (a session runs writes), deleted
/// again when the test ends.
async fn session_item(app: &TestApp, user: Uuid, title: &str) -> String {
    let created = trovato_kernel::tools::invoke(
        &app.state,
        &Principal::session(user),
        Channel::Form,
        "item_create",
        serde_json::json!({"content_type": "page", "title": title, "fields": {}}),
        Mode::Execute,
    )
    .await
    .expect("a person at a browser creates the item")
    .into_value();
    let id = created["id"].as_str().unwrap().to_string();
    let pool = app.db.clone();
    let uuid: Uuid = id.parse().unwrap();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(uuid)
            .execute(&pool)
            .await;
    });
    id
}

async fn rows_effects(app: &TestApp, user: Uuid) -> Vec<String> {
    use sqlx::Row;
    rows(app, user)
        .await
        .iter()
        .map(|r| r.get::<String, _>("effect"))
        .collect()
}

#[test]
fn the_api_list_is_the_catalog() {
    run_test(async {
        let app = shared_app().await;
        let user = admin_user(app, "tools_catalog").await;
        let (token_id, raw) = token_for(app, user).await;

        let (status, body) = call(app, "GET", "/api/v1/tools", &raw, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let principal = Principal::api_token(user, token_id);
        let expected = catalog(&app.state, &principal).await.unwrap();
        let expected = serde_json::to_value(&expected).unwrap();
        assert_eq!(body["data"], expected);
        assert_eq!(body["data"].as_array().unwrap().len(), 21);
        for tool in body["data"].as_array().unwrap() {
            assert!(tool["input_schema"].is_object());
            assert!(tool["output_schema"].is_object());
            assert!(tool["effect"].is_string());
        }
    });
}

#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct Secretive {
    label: String,
    #[schemars(extend("x-sensitive" = true))]
    password: String,
}

#[derive(Serialize, JsonSchema)]
struct Done {
    ok: bool,
}

#[test]
fn sensitive_input_is_redacted_in_the_audit_row() {
    run_test(async {
        let app = shared_app().await;
        let user = plain_user(app, "tools_secret", &["access content"]).await;
        let (token_id, _) = token_for(app, user).await;

        let mut registry = Registry::new();
        registry
            .register(Tool::new(
                "probe_secret",
                "Probe",
                "A probe tool that takes a password.",
                Effect::Read,
                "access content",
                |_ctx, _input: Secretive| async move { Ok::<_, ToolError>(Done { ok: true }) },
            ))
            .unwrap();
        let principal = Principal::api_token(user, token_id);
        invoke_in(
            &registry,
            &app.state,
            &principal,
            Channel::Mcp,
            "probe_secret",
            serde_json::json!({"label": "visible", "password": "hunter2"}),
            Mode::Execute,
        )
        .await
        .unwrap();

        use sqlx::Row;
        let rows = rows(app, user).await;
        assert_eq!(rows.len(), 1);
        let input: serde_json::Value = rows[0].get("input");
        assert_eq!(input["label"], "visible");
        assert_eq!(input["password"], "[redacted]");
        assert!(!input.to_string().contains("hunter2"));
    });
}

#[test]
fn an_unknown_tool_and_a_preview_are_recorded_and_told_apart() {
    run_test(async {
        use sqlx::Row;
        let app = shared_app().await;
        let user = admin_user(app, "tools_unknown").await;
        let (_, raw) = token_for(app, user).await;

        let (status, _) = call(
            app,
            "POST",
            "/api/v1/tools/item_creat",
            &raw,
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let recorded = rows(app, user).await;
        assert_eq!(
            recorded.len(),
            1,
            "a refusal of an unknown tool is recorded"
        );
        let rows = recorded;
        assert_eq!(rows[0].get::<String, _>("tool"), "item_creat");
        assert_eq!(rows[0].get::<String, _>("effect"), "unknown");
        assert_eq!(rows[0].get::<String, _>("outcome"), "not_found");

        // A preview of a delete changes nothing and is recorded as a preview.
        let id = session_item(app, user, "tools preview page").await;
        let (status, preview) = call(
            app,
            "POST",
            "/api/v1/tools/item_delete?describe=1",
            &raw,
            Some(serde_json::json!({"id": id})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        let (status, _) = call(
            app,
            "POST",
            "/api/v1/tools/item_delete",
            &raw,
            Some(serde_json::json!({"id": id})),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::ACCEPTED,
            "a token's delete is a proposal"
        );
        let outcomes: Vec<String> = sqlx::query_scalar(
            "SELECT outcome FROM tool_invocation WHERE user_id = $1 AND tool = 'item_delete' \
             ORDER BY created, id",
        )
        .bind(user)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(outcomes, ["preview", "proposal"]);
    });
}
