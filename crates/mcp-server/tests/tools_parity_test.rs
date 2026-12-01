//! MCP's tool surface is a projection of the kernel's tool registry (B419a):
//! the same names and schemas the registry gives this caller, and a call goes
//! through the same invoker the JSON API uses.
//!
//! Committed before `TrovatoMcpServer` is rebuilt on the registry; see
//! `crates/kernel/tests/tools_registry_test.rs` for why this is deliberate.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;

use common::{run_test, shared_app};
use serde_json::json;

/// The ten operations B419a registers, by their new (`<owner>_<action>`)
/// names.
const EXPECTED_TOOLS: &[&str] = &[
    "item_list",
    "item_get",
    "item_create",
    "item_update",
    "item_delete",
    "content_search",
    "content_type_list",
    "category_list",
    "category_list_tags",
    "gather_run",
];

/// The admin user context holds every permission, so it sees every tool the
/// kernel registry knows about (and nothing else — a drift here means a new
/// kernel tool was registered without the MCP server picking it up, or the
/// reverse).
#[test]
fn an_admin_sees_exactly_the_ten_registered_tools() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.mcp_server();

        let tools = server.registered_tools().await;
        let names: BTreeSet<&str> = tools.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            EXPECTED_TOOLS.iter().copied().collect::<BTreeSet<_>>(),
            "the MCP surface must list exactly the registry's visible tools"
        );

        for (name, schema) in &tools {
            let def = trovato_kernel::tools::registry()
                .get(name)
                .unwrap_or_else(|| panic!("{name} is in the kernel registry"));
            assert_eq!(
                schema,
                def.input_schema(),
                "{name}'s MCP schema must be the registry's own schema"
            );
        }
    });
}

#[test]
fn an_unprivileged_caller_sees_none_of_the_ten_tools() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.mcp_server_for(ctx.unprivileged_user_ctx.clone());

        let tools = server.registered_tools().await;
        for name in EXPECTED_TOOLS {
            assert!(
                !tools.iter().any(|(n, _)| n == name),
                "an unprivileged caller must not see '{name}'"
            );
        }
    });
}

#[test]
fn calling_a_tool_runs_through_the_invoker_and_is_audited() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.mcp_server();

        let before: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM tool_invocation WHERE tool = $1 AND channel = 'mcp'",
        )
        .bind("content_type_list")
        .fetch_one(ctx.state.db())
        .await
        .unwrap();

        let result = server
            .call_registered_tool("content_type_list", json!({}))
            .await;
        assert!(result.is_ok(), "{result:?}");

        let after: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM tool_invocation WHERE tool = $1 AND channel = 'mcp'",
        )
        .bind("content_type_list")
        .fetch_one(ctx.state.db())
        .await
        .unwrap();
        assert_eq!(after, before + 1, "one audited row per MCP call");
    });
}

#[test]
fn calling_a_tool_without_the_permission_is_refused() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.mcp_server_for(ctx.unprivileged_user_ctx.clone());

        let result = server
            .call_registered_tool(
                "item_create",
                json!({"content_type": "page", "title": "nope"}),
            )
            .await;
        assert!(
            result.is_err(),
            "an unprivileged caller may not create items"
        );
    });
}

#[test]
fn calling_an_unknown_tool_is_refused() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.mcp_server();

        let result = server.call_registered_tool("no_such_tool", json!({})).await;
        assert!(result.is_err());
    });
}
