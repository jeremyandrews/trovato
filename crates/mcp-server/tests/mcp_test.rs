// Tests are allowed to use unwrap/expect freely.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Integration tests for the Trovato MCP server.
//!
//! B419a rebuilt `tools/list` and `tools/call` on the kernel's tool registry
//! and invoker: there is no `trovato_mcp::tools` module and no per-tool
//! parameter type to test here any more (`tests/tools_parity_test.rs` covers
//! the registry/invoker contract — permission filtering, the audit row). This
//! file keeps the tests that are specific to this crate: a CRUD round trip
//! and a search through the real handler, the resources, and the one
//! wire-level check that survives an rmcp upgrade because it never goes
//! through rmcp's own client API.

mod common;

use common::{run_test, shared_app};
use rmcp::model::*;
use trovato_kernel::LIVE_STAGE_ID;
use trovato_kernel::models::Item;
use trovato_kernel::models::item::CreateItem;

// =============================================================================
// Content tools, through `call_registered_tool` (the same path `tools/call`
// takes).
// =============================================================================

#[test]
fn get_item_returns_correct_data() {
    run_test(async {
        let ctx = shared_app().await;

        let item = Item::create(
            ctx.state.db(),
            CreateItem {
                item_type: "page".to_string(),
                title: "MCP Test Item".to_string(),
                author_id: ctx.admin_user.id,
                status: Some(1),
                promote: None,
                sticky: None,
                fields: Some(serde_json::json!({"body": {"value": "Test body"}})),
                stage_id: Some(LIVE_STAGE_ID),
                language: None,
                log: Some("test".to_string()),
            },
        )
        .await
        .expect("create item");

        let json = ctx
            .mcp_server()
            .call_registered_tool("item_get", serde_json::json!({"id": item.id.to_string()}))
            .await
            .expect("item_get should succeed");
        assert_eq!(json["title"], "MCP Test Item");
        assert_eq!(json["item_type"], "page");

        Item::delete(ctx.state.db(), item.id).await.ok();
    });
}

#[test]
fn list_items_returns_paginated_results() {
    run_test(async {
        let ctx = shared_app().await;

        let json = ctx
            .mcp_server()
            .call_registered_tool(
                "item_list",
                serde_json::json!({"status": 1, "page": 1, "per_page": 5}),
            )
            .await
            .expect("item_list should succeed");
        assert!(json["data"].is_array(), "response should have a data array");
        assert!(json["total"].is_number(), "response should have total");
        assert_eq!(json["page"], 1);
        assert_eq!(json["per_page"], 5);
    });
}

#[test]
fn create_and_delete_item_via_tools() {
    run_test(async {
        let ctx = shared_app().await;

        let created = ctx
            .mcp_server()
            .call_registered_tool(
                "item_create",
                serde_json::json!({"content_type": "page", "title": "MCP Created Item", "status": 1}),
            )
            .await
            .expect("item_create should succeed");
        let item_id = created["id"].as_str().expect("id field");

        let deleted = ctx
            .mcp_server()
            .call_registered_tool("item_delete", serde_json::json!({"id": item_id}))
            .await
            .expect("item_delete should succeed");
        assert_eq!(deleted["deleted"], true);
    });
}

#[test]
fn update_item_via_tool() {
    run_test(async {
        let ctx = shared_app().await;

        let item = Item::create(
            ctx.state.db(),
            CreateItem {
                item_type: "page".to_string(),
                title: "Before Update".to_string(),
                author_id: ctx.admin_user.id,
                status: Some(1),
                promote: None,
                sticky: None,
                fields: None,
                stage_id: Some(LIVE_STAGE_ID),
                language: None,
                log: Some("test".to_string()),
            },
        )
        .await
        .expect("create item");

        let updated = ctx
            .mcp_server()
            .call_registered_tool(
                "item_update",
                serde_json::json!({"id": item.id.to_string(), "title": "After Update", "log": "MCP update test"}),
            )
            .await
            .expect("item_update should succeed");
        assert_eq!(updated["title"], "After Update");

        Item::delete(ctx.state.db(), item.id).await.ok();
    });
}

#[test]
fn search_returns_results() {
    run_test(async {
        let ctx = shared_app().await;

        let json = ctx
            .mcp_server()
            .call_registered_tool(
                "content_search",
                serde_json::json!({"query": "test", "per_page": 5}),
            )
            .await
            .expect("content_search should succeed");
        assert!(json["data"].is_array());
        assert_eq!(json["per_page"], 5, "limit is an alias of per_page");
    });
}

#[test]
fn list_content_types_returns_schema() {
    run_test(async {
        let ctx = shared_app().await;

        let json = ctx
            .mcp_server()
            .call_registered_tool("content_type_list", serde_json::json!({}))
            .await
            .expect("content_type_list should succeed");
        assert!(
            json["data"].is_array(),
            "should return a page of content types"
        );
    });
}

#[test]
fn list_categories_returns_data() {
    run_test(async {
        let ctx = shared_app().await;

        let json = ctx
            .mcp_server()
            .call_registered_tool("category_list", serde_json::json!({}))
            .await
            .expect("category_list should succeed");
        assert!(json["data"].is_array());
    });
}

// =============================================================================
// Permission enforcement
// =============================================================================

#[test]
fn permission_denied_delete_without_permission() {
    run_test(async {
        let ctx = shared_app().await;

        let item = Item::create(
            ctx.state.db(),
            CreateItem {
                item_type: "page".to_string(),
                title: "Delete Perm Test".to_string(),
                author_id: ctx.admin_user.id,
                status: Some(1),
                promote: None,
                sticky: None,
                fields: None,
                stage_id: Some(LIVE_STAGE_ID),
                language: None,
                log: Some("test".to_string()),
            },
        )
        .await
        .expect("create item");

        let server = ctx.mcp_server_for(ctx.unprivileged_user_ctx.clone());
        let result = server
            .call_registered_tool(
                "item_delete",
                serde_json::json!({"id": item.id.to_string()}),
            )
            .await;
        assert!(result.is_err(), "should deny delete without permission");

        Item::delete(ctx.state.db(), item.id).await.ok();
    });
}

#[test]
fn permission_denied_create_without_create_content() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.mcp_server_for(ctx.unprivileged_user_ctx.clone());

        let result = server
            .call_registered_tool(
                "item_create",
                serde_json::json!({"content_type": "page", "title": "Should Fail"}),
            )
            .await;
        assert!(result.is_err(), "should deny create without permission");
    });
}

// =============================================================================
// Resources
// =============================================================================

#[test]
fn resource_list_includes_all_resources() {
    run_test(async {
        let result = trovato_mcp::resources::list_resources().expect("list_resources");

        let names: Vec<&str> = result.resources.iter().map(|r| r.name.as_str()).collect();
        assert!(names.contains(&"content-types"));
        assert!(names.contains(&"site-config"));
        assert!(names.contains(&"recent-items"));
    });
}

#[test]
fn read_site_config_resource() {
    run_test(async {
        let ctx = shared_app().await;

        let result = trovato_mcp::resources::read_resource(
            &ctx.state,
            &ctx.admin_user_ctx,
            ReadResourceRequestParams::new("trovato://site-config"),
        )
        .await
        .expect("read site-config");

        assert!(!result.contents.is_empty());
        if let ResourceContents::TextResourceContents { text, .. } = &result.contents[0] {
            let json: serde_json::Value = serde_json::from_str(text).expect("valid JSON");
            assert!(json["site_name"].is_string());
            assert!(json["default_language"].is_string());
        } else {
            panic!("expected text resource");
        }
    });
}

#[test]
fn read_content_types_resource() {
    run_test(async {
        let ctx = shared_app().await;

        let result = trovato_mcp::resources::read_resource(
            &ctx.state,
            &ctx.admin_user_ctx,
            ReadResourceRequestParams::new("trovato://content-types"),
        )
        .await
        .expect("read content-types");

        assert!(!result.contents.is_empty());
    });
}

#[test]
fn read_recent_items_resource() {
    run_test(async {
        let ctx = shared_app().await;

        let result = trovato_mcp::resources::read_resource(
            &ctx.state,
            &ctx.admin_user_ctx,
            ReadResourceRequestParams::new("trovato://recent-items"),
        )
        .await
        .expect("read recent-items");

        assert!(!result.contents.is_empty());
        if let ResourceContents::TextResourceContents { text, .. } = &result.contents[0] {
            let json: serde_json::Value = serde_json::from_str(text).expect("valid JSON");
            assert!(json.is_array());
        } else {
            panic!("expected text resource");
        }
    });
}

#[test]
fn read_single_content_type_resource() {
    run_test(async {
        let ctx = shared_app().await;

        let result = trovato_mcp::resources::read_resource(
            &ctx.state,
            &ctx.admin_user_ctx,
            ReadResourceRequestParams::new("trovato://content-type/page"),
        )
        .await
        .expect("read content-type/page");

        assert!(!result.contents.is_empty());
        if let ResourceContents::TextResourceContents { text, .. } = &result.contents[0] {
            let json: serde_json::Value = serde_json::from_str(text).expect("valid JSON");
            assert!(json.is_object(), "single content type should be an object");
        } else {
            panic!("expected text resource");
        }
    });
}

// =============================================================================
// Authentication
// =============================================================================

#[test]
fn invalid_token_is_rejected() {
    run_test(async {
        let ctx = shared_app().await;

        let result =
            trovato_mcp::auth::resolve_token(&ctx.state, "trv_this_is_not_a_valid_token").await;

        assert!(result.is_err(), "invalid token should be rejected");
        let err = format!("{}", result.unwrap_err());
        assert!(
            err.contains("invalid") || err.contains("expired") || err.contains("failed"),
            "error should indicate invalid token: {err}"
        );
    });
}

// =============================================================================
// The tool list as a client sees it over the wire: the server is served on
// one end of an in-process byte pipe, exactly as `main.rs` serves it on
// STDIO, and the test speaks raw JSON-RPC on the other end. This is the check
// that survives an rmcp upgrade, because it does not go through any rmcp API
// on the client side: if a new rmcp renamed, dropped or added a tool, or
// stopped answering `tools/list` with the handshake a client sends, this
// fails where the handler-level tests above would not.
// =============================================================================

#[test]
fn tools_list_over_stdio_pipe_matches_the_published_tool_names() {
    use rmcp::ServiceExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn send(w: &mut (impl AsyncWriteExt + Unpin), msg: serde_json::Value) {
        let mut line = serde_json::to_vec(&msg).unwrap();
        line.push(b'\n');
        w.write_all(&line).await.unwrap();
        w.flush().await.unwrap();
    }

    async fn response(r: &mut (impl AsyncBufReadExt + Unpin), id: u64) -> serde_json::Value {
        loop {
            let mut line = String::new();
            let n = r.read_line(&mut line).await.unwrap();
            assert!(
                n > 0,
                "server closed the pipe before answering request {id}"
            );
            let msg: serde_json::Value = serde_json::from_str(&line).unwrap();
            if msg.get("id").and_then(serde_json::Value::as_u64) == Some(id) {
                return msg;
            }
        }
    }

    run_test(async {
        let ctx = shared_app().await;
        let (client_end, server_end) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_end);
        let server = tokio::spawn(async move {
            let running = ctx
                .mcp_server()
                .serve((server_read, server_write))
                .await
                .expect("server should complete the handshake");
            let _ = running.waiting().await;
        });

        let (client_read, mut client_write) = tokio::io::split(client_end);
        let mut client_read = BufReader::new(client_read);

        send(
            &mut client_write,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "trovato-mcp-test", "version": "0"}
                }
            }),
        )
        .await;
        let init = response(&mut client_read, 1).await;
        assert!(
            init.get("result").is_some(),
            "initialize must succeed, got {init}"
        );
        send(
            &mut client_write,
            serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )
        .await;
        send(
            &mut client_write,
            serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        )
        .await;
        let list = response(&mut client_read, 2).await;

        let tools = list["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("tools/list must return a tool array, got {list}"));
        let mut names: Vec<&str> = tools
            .iter()
            .map(|t| t["name"].as_str().expect("every tool has a name"))
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "category_list",
                "category_list_tags",
                "content_search",
                "content_type_list",
                "gather_run",
                "item_create",
                "item_delete",
                "item_get",
                "item_list",
                "item_update",
            ]
        );
        for tool in tools {
            assert_eq!(
                tool["inputSchema"]["type"], "object",
                "every tool takes a JSON object, got {tool}"
            );
            assert_eq!(
                tool["inputSchema"]["additionalProperties"], false,
                "every tool input defaults closed, got {tool}"
            );
            assert!(tool["outputSchema"].is_object(), "got {tool}");
            assert!(
                tool["annotations"]["readOnlyHint"].is_boolean(),
                "got {tool}"
            );
        }

        drop(client_write);
        drop(client_read);
        server.await.unwrap();
    });
}
