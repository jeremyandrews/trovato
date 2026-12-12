// Tes!listed.iter().any(|t| t.name == "stage_publish")s are allowed to use unwrap/expect freely.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The MCP server serves the kernel's tool registry through the kernel's
//! invoker (B419a): the same names and schemas as `/api/v1/tools`, and one
//! `tool_invocation` row per call.

mod common;

use common::{run_test, shared_app};
use rmcp::model::ErrorCode;
use sqlx::Row;
use trovato_kernel::tools::{Principal, catalog};
use uuid::Uuid;

#[test]
fn mcp_tools_list_matches_the_api_catalog_for_the_same_user() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.mcp_server();
        let listed = server.list_tool_models().await.expect("tools/list");

        let holder = trovato_mcp::auth::resolve_holder(&ctx.state, &ctx.admin_token)
            .await
            .expect("the admin token resolves");
        let principal = Principal::api_token(holder.user.id, holder.token_id);
        let expected = catalog(&ctx.state, &principal).await.expect("catalog");

        let names: Vec<String> = listed.iter().map(|t| t.name.to_string()).collect();
        let expected_names: Vec<String> = expected.iter().map(|t| t.name.clone()).collect();
        assert_eq!(names, expected_names);
        assert_eq!(names.len(), 21, "{names:?}");

        for (tool, descriptor) in listed.iter().zip(expected.iter()) {
            assert_eq!(
                serde_json::Value::Object((*tool.input_schema).clone()),
                descriptor.input_schema,
                "{} input schema",
                descriptor.name
            );
            // On MCP every write becomes a proposal, so a write tool's output
            // is the proposal receipt (B419b); a read's is its own.
            let output = if descriptor.effect == trovato_kernel::tools::Effect::Read {
                descriptor.output_schema.clone()
            } else {
                trovato_kernel::tools::proposals::receipt_schema()
            };
            assert_eq!(
                serde_json::Value::Object((**tool.output_schema.as_ref().unwrap()).clone()),
                output,
                "{} output schema",
                descriptor.name
            );
        }

        let annotations = |name: &str| {
            listed
                .iter()
                .find(|t| t.name == name)
                .unwrap()
                .annotations
                .clone()
                .unwrap()
        };
        assert_eq!(annotations("item_list").read_only_hint, Some(true));
        assert_eq!(annotations("item_delete").destructive_hint, Some(true));
        assert_eq!(annotations("item_delete").read_only_hint, Some(false));
        assert_eq!(annotations("item_update").destructive_hint, Some(false));
        // A write on MCP stores a new proposal every time it is called.
        assert_eq!(annotations("item_delete").idempotent_hint, Some(false));
        assert_eq!(annotations("item_update").idempotent_hint, Some(false));
    });
}

#[test]
fn a_user_without_the_permission_does_not_see_the_tool_over_mcp_and_is_refused() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.unprivileged_mcp_server();
        let listed = server.list_tool_models().await.expect("tools/list");
        assert!(
            !listed.iter().any(|t| t.name == "item_create"),
            "{:?}",
            listed
                .iter()
                .map(|t| t.name.to_string())
                .collect::<Vec<_>>()
        );

        let err = server
            .call_named(
                "stage_publish",
                serde_json::json!({"stage": "none", "fingerprint": "x"}),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::INVALID_REQUEST);
        assert!(err.message.contains("permission denied"), "{}", err.message);
    });
}

#[test]
fn each_mcp_call_leaves_one_row_and_returns_structured_content() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.mcp_server();
        let marker = format!("b419a-{}", Uuid::now_v7().simple());

        let result = server
            .call_named("search_query", serde_json::json!({"query": marker}))
            .await
            .expect("search_query");
        assert!(result.structured_content.is_some());
        assert!(result.structured_content.as_ref().unwrap()["data"].is_array());

        let rows = sqlx::query(
            "SELECT * FROM tool_invocation WHERE tool = 'search_query' AND input->>'query' = $1",
        )
        .bind(&marker)
        .fetch_all(ctx.state.db())
        .await
        .unwrap();
        assert_eq!(rows.len(), 1, "one MCP call, one row");
        let row = &rows[0];
        assert_eq!(row.get::<String, _>("channel"), "mcp");
        assert_eq!(row.get::<String, _>("outcome"), "ok");
        assert_eq!(row.get::<String, _>("effect"), "read");
        assert_eq!(
            row.get::<Option<Uuid>, _>("user_id"),
            Some(ctx.admin_user.id)
        );

        sqlx::query("DELETE FROM tool_invocation WHERE input->>'query' = $1")
            .bind(&marker)
            .execute(ctx.state.db())
            .await
            .unwrap();
    });
}

#[test]
fn invalid_mcp_input_is_refused_before_the_handler_with_the_pointer() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.mcp_server();
        let err = server
            .call_named("item_get", serde_json::json!({"id": 5}))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
        assert!(err.message.contains("/id"), "{}", err.message);
        sqlx::query(
            "DELETE FROM tool_invocation WHERE tool = 'item_get' AND channel = 'mcp' \
             AND outcome = 'invalid_input' AND user_id = $1",
        )
        .bind(ctx.admin_user.id)
        .execute(ctx.state.db())
        .await
        .unwrap();
    });
}
