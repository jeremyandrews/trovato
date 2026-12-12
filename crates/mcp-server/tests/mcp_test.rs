// Tests are allowed to use unwrap/expect freely.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Integration tests for the Trovato MCP server.
//!
//! Tests call the server's `tools/list` and `tools/call` entry points
//! directly (no STDIO transport, except the one wire-level `tools/list`
//! check), against a real kernel `AppState` with a test database. The tools
//! are the kernel's registry, run by the kernel's invoker, so every caller
//! here is a real user whose permissions come from the database.

mod common;

use common::{run_test, shared_app};
use rmcp::ErrorData as McpError;
use rmcp::ServerHandler;
use rmcp::model::*;
use trovato_kernel::LIVE_STAGE_ID;
use trovato_kernel::models::Item;
use trovato_kernel::models::item::CreateItem;

/// Call a tool and return its structured output.
async fn call(
    server: &trovato_mcp::server::TrovatoMcpServer,
    name: &str,
    args: serde_json::Value,
) -> Result<serde_json::Value, McpError> {
    let result = server.call_named(name, args).await?;
    Ok(result
        .structured_content
        .expect("a tool answers with structured content"))
}

/// The id of the proposal a write answered with: over MCP a write is stored for a
/// person to apply, never run.
fn proposal_id(receipt: &serde_json::Value) -> uuid::Uuid {
    assert!(
        receipt["summary"].is_string() && receipt["review_url"].is_string(),
        "a write over MCP answers with a proposal, got {receipt}"
    );
    receipt["proposal_id"]
        .as_str()
        .expect("proposal_id")
        .parse()
        .expect("a uuid")
}

/// Apply proposal `id` as `person`, as they would at `/admin/proposals`, and
/// remove the row. `Ok` is the outcome a requester may read (the ids the
/// write produced or touched), `Err` why it was refused.
async fn apply(
    state: &trovato_kernel::state::AppState,
    person: uuid::Uuid,
    id: uuid::Uuid,
) -> Result<serde_json::Value, String> {
    use trovato_kernel::tools::proposals::{self, DecideError};
    let result = proposals::apply(state, person, id, true).await;
    let _ = sqlx::query("DELETE FROM tool_proposal WHERE id = $1")
        .bind(id)
        .execute(state.db())
        .await;
    match result {
        Ok(done) => Ok(serde_json::from_str(&done.outcome.unwrap_or_default())
            .expect("the outcome names what the write touched")),
        Err(DecideError::Refused(words)) => Err(words),
        Err(other) => panic!("the apply did not run: {other:?}"),
    }
}

/// A write over MCP, then the person applying it: what the tool produced.
async fn call_applied(
    state: &trovato_kernel::state::AppState,
    person: uuid::Uuid,
    server: &trovato_mcp::server::TrovatoMcpServer,
    name: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    let receipt = call(server, name, args)
        .await
        .expect("the write is accepted");
    let outcome = apply(state, person, proposal_id(&receipt))
        .await
        .expect("the person may apply it");
    // The item as it is now.
    let id: uuid::Uuid = serde_json::from_value(outcome["id"].clone()).expect("an item id");
    sqlx::query_scalar(
        "SELECT jsonb_build_object('id', id::text, 'title', title, 'status', status) \
         FROM item WHERE id = $1",
    )
    .bind(id)
    .fetch_one(state.db())
    .await
    .expect("the applied item exists")
}

// =============================================================================
// Tool list completeness (AC #9a)
// =============================================================================

#[test]
fn tool_list_includes_all_expected_tools() {
    run_test(async {
        let ctx = shared_app().await;
        let server = ctx.mcp_server();

        let info = server.get_info();
        assert!(
            info.capabilities.tools.is_some(),
            "Server should advertise tool capabilities"
        );

        let listed = server.list_tool_models().await.expect("tools/list");
        let names: Vec<String> = listed.iter().map(|t| t.name.to_string()).collect();
        for expected in [
            "item_list",
            "item_get",
            "item_create",
            "item_update",
            "item_delete",
            "search_query",
            "content_type_list",
            "category_list",
            "category_list_tags",
            "gather_run",
            "stage_list",
            "stage_review",
            "stage_publish",
            "stage_discard",
        ] {
            assert!(
                names.iter().any(|n| n == expected),
                "Expected tool '{expected}' to be listed, got {names:?}"
            );
        }
    });
}

// =============================================================================
// Content tools (AC #9b, #9c)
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

        let json = call(
            &ctx.mcp_server(),
            "item_get",
            serde_json::json!({"id": item.id.to_string()}),
        )
        .await
        .expect("item_get should succeed");
        assert_eq!(json["title"], "MCP Test Item");
        // Item.item_type has #[serde(rename = "type")]
        assert_eq!(json["type"], "page");

        Item::delete(ctx.state.db(), item.id).await.ok();
    });
}

#[test]
fn list_items_returns_paginated_results() {
    run_test(async {
        let ctx = shared_app().await;
        let json = call(
            &ctx.mcp_server(),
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
        let server = ctx.mcp_server();

        let args =
            serde_json::json!({"content_type": "page", "title": "MCP Created Item", "status": 1});
        let receipt = call(&server, "item_create", args)
            .await
            .expect("item_create is accepted");
        let created_id = proposal_id(&receipt);
        let before: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE title = 'MCP Created Item'")
                .fetch_one(ctx.state.db())
                .await
                .unwrap();
        let created = apply(&ctx.state, ctx.admin_user.id, created_id)
            .await
            .expect("the person applies the create");
        let item_id = created["id"].as_str().expect("id field").to_string();
        let after: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE title = 'MCP Created Item'")
                .fetch_one(ctx.state.db())
                .await
                .unwrap();
        assert_eq!(after, before + 1, "the create happened when it was applied");

        let receipt = call(&server, "item_delete", serde_json::json!({"id": item_id}))
            .await
            .expect("item_delete is accepted");
        assert_eq!(receipt["effect"], "destructive");
        let still_there: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE id = $1::uuid)")
                .bind(&item_id)
                .fetch_one(ctx.state.db())
                .await
                .unwrap();
        assert!(still_there, "nothing is deleted before a person applies it");
        let deleted = apply(&ctx.state, ctx.admin_user.id, proposal_id(&receipt))
            .await
            .expect("the person applies the delete");
        assert_eq!(deleted["id"], item_id);
        let gone: bool =
            sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM item WHERE id = $1::uuid)")
                .bind(&item_id)
                .fetch_one(ctx.state.db())
                .await
                .unwrap();
        assert!(gone, "the delete happened when it was applied");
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

        let updated = call_applied(
            &ctx.state,
            ctx.admin_user.id,
            &ctx.mcp_server(),
            "item_update",
            serde_json::json!({
                "id": item.id.to_string(),
                "title": "After Update",
                "log": "MCP update test",
            }),
        )
        .await;
        assert_eq!(updated["title"], "After Update");

        Item::delete(ctx.state.db(), item.id).await.ok();
    });
}

// =============================================================================
// Search tool (AC #9c)
// =============================================================================

#[test]
fn search_returns_results() {
    run_test(async {
        let ctx = shared_app().await;
        // Search for any content (may be empty in test DB, just verify no error)
        let json = call(
            &ctx.mcp_server(),
            "search_query",
            serde_json::json!({"query": "test", "limit": 5}),
        )
        .await
        .expect("search should succeed");
        assert!(json["data"].is_array());
        assert_eq!(json["per_page"], 5, "limit is an alias of per_page");
    });
}

// =============================================================================
// Schema tools (AC #9d)
// =============================================================================

#[test]
fn list_content_types_returns_schema() {
    run_test(async {
        let ctx = shared_app().await;
        let json = call(
            &ctx.mcp_server(),
            "content_type_list",
            serde_json::json!({}),
        )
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
        let json = call(&ctx.mcp_server(), "category_list", serde_json::json!({}))
            .await
            .expect("category_list should succeed");
        assert!(json["data"].is_array());
    });
}

// =============================================================================
// Permission enforcement (AC #9e)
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

        // Access denied is mapped to "not found" so the item's existence is
        // not revealed.
        let err = call(
            &ctx.unprivileged_mcp_server(),
            "item_delete",
            serde_json::json!({"id": item.id.to_string()}),
        )
        .await
        .expect_err("should deny delete without permission");
        assert!(
            err.message.contains("not found"),
            "error should say 'not found' to hide item existence: {}",
            err.message
        );

        Item::delete(ctx.state.db(), item.id).await.ok();
    });
}

#[test]
fn permission_denied_create_without_create_content() {
    run_test(async {
        let ctx = shared_app().await;
        let result = call(
            &ctx.unprivileged_mcp_server(),
            "item_create",
            serde_json::json!({"content_type": "page", "title": "Should Fail"}),
        )
        .await;
        assert!(result.is_err(), "should deny create without permission");
    });
}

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

// =============================================================================
// Resource template (AC #5: content-type/{name})
// =============================================================================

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
// Authentication (AC #9f: invalid token rejected)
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
// Helpers
// =============================================================================

/// The tool list as a client sees it over the wire: the server is served on
/// one end of an in-process byte pipe, exactly as `main.rs` serves it on
/// STDIO, and the test speaks raw JSON-RPC on the other end. This is the
/// check that survives an rmcp upgrade, because it does not go through any
/// rmcp API on the client side: if a new rmcp renamed, dropped or added a
/// tool, or stopped answering `tools/list` with the handshake a client sends,
/// this fails where the handler-level test above would not.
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
                "content_type_list",
                "gather_run",
                "item_bulk",
                "item_clone",
                "item_create",
                "item_delete",
                "item_get",
                "item_list",
                "item_publish",
                "item_revert",
                "item_revision_delete",
                "item_unpublish",
                "item_update",
                "proposal_get",
                "search_query",
                "stage_discard",
                "stage_list",
                "stage_publish",
                "stage_review",
            ]
        );
        for tool in tools {
            assert_eq!(
                tool["inputSchema"]["type"], "object",
                "every tool takes a JSON object, got {tool}"
            );
        }

        // The schemas are the registry's: JSON Schema 2020-12, an optional
        // parameter a type union with null, and an output schema on every tool.
        let item_list = tools
            .iter()
            .find(|t| t["name"] == "item_list")
            .expect("item_list is listed");
        let schema = &item_list["inputSchema"];
        assert_eq!(
            schema["properties"]["page"]["type"],
            serde_json::json!(["integer", "null"]),
            "got {schema}"
        );
        assert_eq!(schema["additionalProperties"], false, "got {schema}");
        assert_eq!(
            item_list["outputSchema"]["type"], "object",
            "got {item_list}"
        );
        assert_eq!(
            item_list["annotations"]["readOnlyHint"], true,
            "got {item_list}"
        );

        drop(client_write);
        drop(client_read);
        server.await.unwrap();
    });
}
// =============================================================================
// S4 — the publish permission on the MCP surface
//
// `item_create` and `item_update` pass `status` straight through, so an MCP
// client holding `create content` could put an item on the live site. The
// gate lives in `ItemService`, so the tools inherit it; these pin that the
// refusal reaches the client as a permission error rather than as "not found"
// (which is how an item-level denial is reported, to avoid leaking existence)
// or as a generic internal error.
// =============================================================================

#[test]
fn create_asking_to_publish_is_refused_without_publish_content() {
    run_test(async {
        let ctx = shared_app().await;
        let creator = ctx
            .caller_holding(&["access content", "create content"])
            .await;

        // The write is stored; the gate answers when the person applies it.
        let receipt = call(
            &creator.server,
            "item_create",
            serde_json::json!({"content_type": "page", "title": "MCP publish attempt", "status": 1}),
        )
        .await
        .expect("a create is accepted as a proposal");
        let err = apply(&ctx.state, creator.user_id, proposal_id(&receipt))
            .await
            .expect_err("`status: 1` without `publish content` must be refused");
        assert!(
            err.contains("permission denied"),
            "the person should be told it is a permission problem, got {err}"
        );

        let landed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM item WHERE title = 'MCP publish attempt')",
        )
        .fetch_one(ctx.state.db())
        .await
        .unwrap();
        assert!(!landed, "the refused create must not have landed");
        creator.cleanup(ctx).await;
    });
}

#[test]
fn create_asking_to_publish_succeeds_with_publish_content() {
    run_test(async {
        let ctx = shared_app().await;
        let publisher = ctx
            .caller_holding(&["access content", "create content", "publish content"])
            .await;

        let created = call_applied(
            &ctx.state,
            publisher.user_id,
            &publisher.server,
            "item_create",
            serde_json::json!({"content_type": "page", "title": "MCP publish allowed", "status": 1}),
        )
        .await;
        assert_eq!(created["status"], 1);

        let id: uuid::Uuid = serde_json::from_value(created["id"].clone()).unwrap();
        Item::delete(ctx.state.db(), id).await.ok();
        publisher.cleanup(ctx).await;
    });
}

#[test]
fn a_create_that_says_nothing_about_status_is_a_draft_without_the_permission() {
    run_test(async {
        let ctx = shared_app().await;
        let creator = ctx
            .caller_holding(&["access content", "create content"])
            .await;

        let created = call_applied(
            &ctx.state,
            creator.user_id,
            &creator.server,
            "item_create",
            serde_json::json!({"content_type": "page", "title": "MCP silent create"}),
        )
        .await;

        // `Item::create` defaults a missing status to published, so this is the
        // case where the gate has to answer rather than pass the silence on.
        assert_eq!(
            created["status"], 0,
            "a creator without the permission drafts"
        );

        let id: uuid::Uuid = serde_json::from_value(created["id"].clone()).unwrap();
        Item::delete(ctx.state.db(), id).await.ok();
        creator.cleanup(ctx).await;
    });
}

#[test]
fn update_changing_the_status_is_refused_without_publish_content() {
    run_test(async {
        let ctx = shared_app().await;

        let item = Item::create(
            ctx.state.db(),
            CreateItem {
                item_type: "page".to_string(),
                title: "MCP published page".to_string(),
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

        let editor = ctx
            .caller_holding(&["access content", "edit any content"])
            .await;

        let receipt = call(
            &editor.server,
            "item_update",
            serde_json::json!({"id": item.id.to_string(), "status": 0}),
        )
        .await
        .expect("an update is accepted as a proposal");
        let err = apply(&ctx.state, editor.user_id, proposal_id(&receipt))
            .await
            .expect_err("unpublishing without `publish content` must be refused");
        assert!(
            err.contains("permission denied"),
            "a gate refusal must not be reported as 'not found', got {err}"
        );

        let status: i16 = sqlx::query_scalar("SELECT status FROM item WHERE id = $1")
            .bind(item.id)
            .fetch_one(ctx.state.db())
            .await
            .unwrap();
        assert_eq!(status, 1, "the page must still be published");

        // The same edit that leaves the status alone still saves.
        call_applied(
            &ctx.state,
            editor.user_id,
            &editor.server,
            "item_update",
            serde_json::json!({"id": item.id.to_string(), "title": "MCP edited page"}),
        )
        .await;

        Item::delete(ctx.state.db(), item.id).await.ok();
        editor.cleanup(ctx).await;
    });
}

// =============================================================================
// Problem 7 — `item_list` returned rows, not answers.
//
// It forced `status >= 1` for a non-administrator and then handed back
// `list_filtered` unchanged: no stage filter, no `tap_item_access`, no role
// check. `item_get` routes through `load_for_view_filtered`, so the two tools
// must agree about the same item. `total` stays the pre-filter count, as the
// REST list endpoint already documents.
// =============================================================================

/// A fixture content type of its own, so the assertions can be about exactly
/// two items rather than about whatever else the database holds.
const ACCESS_PROBE: &str = "mcp_access_probe";

async fn ensure_access_probe_type(ctx: &common::TestContext) {
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'MCP Access Probe', '', true, 'Title', 'mcp_test', '{\"fields\": []}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ACCESS_PROBE)
    .execute(ctx.state.db())
    .await
    .expect("seed the probe type");

    ctx.state
        .content_types()
        .replace(
            ACCESS_PROBE,
            "MCP Access Probe",
            None,
            serde_json::json!({ "fields": [] }),
        )
        .await
        .ok();
}

/// A stage of this test's own. `visibility: None` takes the column default,
/// which is internal.
async fn internal_stage(ctx: &common::TestContext) -> uuid::Uuid {
    use trovato_kernel::models::stage::{CreateStage, Stage};

    let suffix = &uuid::Uuid::now_v7().simple().to_string()[..8];
    Stage::create(
        ctx.state.db(),
        CreateStage {
            label: format!("MCP access {suffix}"),
            machine_name: format!("mcp_access_{suffix}"),
            description: None,
            visibility: None,
            is_default: None,
            weight: None,
        },
    )
    .await
    .expect("create an internal stage")
    .id
}

#[test]
fn list_items_hides_what_get_item_would_refuse() {
    run_test(async {
        let ctx = shared_app().await;
        ensure_access_probe_type(ctx).await;

        // The probe type is this test's own, and `total` below is asserted
        // exactly, so start from an empty set: a previous failing run of this
        // test leaves its two items behind.
        sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(ACCESS_PROBE)
            .execute(ctx.state.db())
            .await
            .expect("clear the probe type");

        // Both published; one on an internal stage.
        let stage = internal_stage(ctx).await;
        let hidden = Item::create(
            ctx.state.db(),
            CreateItem {
                item_type: ACCESS_PROBE.to_string(),
                title: "MCP internal stage item".to_string(),
                author_id: ctx.admin_user.id,
                status: Some(1),
                promote: None,
                sticky: None,
                fields: None,
                stage_id: Some(stage),
                language: None,
                log: Some("access probe".to_string()),
            },
        )
        .await
        .expect("create the internal-stage item");

        let shown = Item::create(
            ctx.state.db(),
            CreateItem {
                item_type: ACCESS_PROBE.to_string(),
                title: "MCP live stage item".to_string(),
                author_id: ctx.admin_user.id,
                status: Some(1),
                promote: None,
                sticky: None,
                fields: None,
                stage_id: Some(LIVE_STAGE_ID),
                language: None,
                log: Some("access probe".to_string()),
            },
        )
        .await
        .expect("create the live-stage item");

        let reader = ctx.caller_holding(&["access content"]).await;

        // `item_get` already refuses the internal-stage item.
        let refused = call(
            &reader.server,
            "item_get",
            serde_json::json!({"id": hidden.id.to_string()}),
        )
        .await;
        assert!(
            refused.is_err(),
            "item_get must refuse the internal-stage item, so item_list has to agree"
        );

        let list = serde_json::json!({
            "content_type": ACCESS_PROBE,
            "page": 1,
            "per_page": 50,
        });
        let json = call(&reader.server, "item_list", list.clone())
            .await
            .expect("item_list should succeed");
        let body = json.to_string();
        assert!(
            body.contains("MCP live stage item"),
            "the published live item must still be listed, got {body}"
        );
        assert!(
            !body.contains("MCP internal stage item"),
            "the item item_get refuses must not be listed either, got {body}"
        );
        assert_eq!(
            json["total"], 2,
            "total stays the pre-filter count, as the REST list endpoint documents"
        );

        // An administrator still sees both.
        let body = call(&ctx.mcp_server(), "item_list", list)
            .await
            .expect("item_list should succeed")
            .to_string();
        assert!(
            body.contains("MCP internal stage item") && body.contains("MCP live stage item"),
            "an administrator sees both, got {body}"
        );

        Item::delete(ctx.state.db(), hidden.id).await.ok();
        Item::delete(ctx.state.db(), shown.id).await.ok();
        reader.cleanup(ctx).await;
    });
}

/// The category tools follow the category API's visibility rule (B189): an
/// owned vocabulary, here of an owner type no plugin declares, is neither
/// listed to nor readable by a caller who may not see its owner, and reads
/// exactly like a vocabulary that does not exist; an administrator sees it.
#[test]
fn the_category_tools_hide_an_owned_vocabulary() {
    run_test(async {
        let ctx = shared_app().await;
        let id = format!(
            "b189_mcp_{}",
            &uuid::Uuid::now_v7().simple().to_string()[20..]
        );
        sqlx::query(
            "INSERT INTO category (id, label, owner_type, owner_id) \
             VALUES ($1, 'Owned', 'b189_nobody', 'o1')",
        )
        .bind(&id)
        .execute(ctx.state.db())
        .await
        .unwrap();
        ctx.state
            .categories()
            .create_tag(trovato_kernel::models::CreateTag {
                category_id: id.clone(),
                label: "Hidden term".to_string(),
                description: None,
                slug: None,
                weight: Some(0),
                parent_ids: None,
            })
            .await
            .unwrap();

        let reader = ctx.caller_holding(&["access content"]).await;
        let listed = |server: trovato_mcp::server::TrovatoMcpServer| async move {
            call(&server, "category_list", serde_json::json!({}))
                .await
                .unwrap()
                .to_string()
        };
        let tags = |server: trovato_mcp::server::TrovatoMcpServer, category: String| async move {
            call(
                &server,
                "category_list_tags",
                serde_json::json!({ "category_id": category }),
            )
            .await
            .unwrap()
            .to_string()
        };

        let text = listed(reader.server.clone()).await;
        assert!(!text.contains(&id), "the reader is not listed it: {text}");
        let hidden = tags(reader.server.clone(), id.clone()).await;
        assert!(!hidden.contains("Hidden term"), "{hidden}");
        assert_eq!(
            hidden,
            tags(reader.server.clone(), "b189_no_such_vocabulary".to_string()).await,
            "a hidden vocabulary reads like a missing one"
        );

        let text = listed(ctx.mcp_server()).await;
        assert!(text.contains(&id), "the administrator is listed it");
        let shown = tags(ctx.mcp_server(), id.clone()).await;
        assert!(shown.contains("Hidden term"), "{shown}");

        sqlx::query("DELETE FROM category WHERE id = $1")
            .bind(&id)
            .execute(ctx.state.db())
            .await
            .unwrap();
        reader.cleanup(ctx).await;
    });
}

/// The tool asks for `search content` as the HTTP search routes do: a caller
/// holding `access content` alone is refused, and one holding both searches.
#[test]
fn search_needs_search_content_as_the_http_routes_do() {
    run_test(async {
        let ctx = shared_app().await;
        let args = serde_json::json!({"query": "test", "limit": 5});

        // Every signed in user also holds the `authenticated user` role, which
        // grants `search content` on a stock site; take it off for the length of
        // the refused call, and put it back whether or not the call was refused.
        use trovato_kernel::models::Role;
        let authenticated = trovato_kernel::models::role::well_known::AUTHENTICATED_ROLE_ID;
        let had = Role::remove_permission(ctx.state.db(), authenticated, "search content")
            .await
            .expect("remove from the authenticated role");
        let without = ctx.caller_holding(&["access content"]).await;
        let result = call(&without.server, "search_query", args.clone()).await;
        let listed = without.server.list_tool_models().await.expect("tools/list");
        let offered = listed.iter().any(|t| t.name == "search_query");
        without.cleanup(ctx).await;
        if had {
            Role::add_permission(ctx.state.db(), authenticated, "search content")
                .await
                .expect("restore the authenticated role");
        }
        assert!(
            !offered,
            "a caller who cannot search is not offered the tool"
        );
        let err = result.expect_err("access content alone must not search");
        assert!(
            err.message.contains("search content"),
            "the refusal names the permission: {}",
            err.message
        );

        let with = ctx
            .caller_holding(&["access content", "search content"])
            .await;
        call(&with.server, "search_query", args)
            .await
            .expect("both permissions search");
        with.cleanup(ctx).await;
    });
}

#[test]
fn a_revoked_token_is_refused_the_resource_lists_too() {
    use trovato_kernel::auth_scope::TokenGrant;
    use trovato_kernel::models::api_token::ApiToken;
    run_test(async {
        let ctx = shared_app().await;
        let caller = ctx.caller_holding(&["access content"]).await;
        let (token, raw) = ApiToken::create(
            ctx.state.db(),
            caller.user_id,
            "mcp revoked",
            &TokenGrant::full(),
        )
        .await
        .expect("mint a token");
        let server = trovato_mcp::server::TrovatoMcpServer::new(ctx.state.clone(), raw);
        assert!(server.list_resource_models().await.is_ok());
        assert!(server.list_resource_template_models().await.is_ok());

        ApiToken::delete(ctx.state.db(), token.id, caller.user_id)
            .await
            .expect("revoke");
        assert!(
            server.list_resource_models().await.is_err(),
            "a revoked token lists no resources"
        );
        assert!(
            server.list_resource_template_models().await.is_err(),
            "a revoked token lists no resource templates"
        );
        caller.cleanup(ctx).await;
    });
}
