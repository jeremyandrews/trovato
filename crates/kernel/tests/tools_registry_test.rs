//! The tool registry and invoker (B419a).
//!
//! These are committed before `crates/kernel/src/tools/` exists, so this file
//! fails to compile until the registry, the invoker and the audit table are
//! built: that is the point. Once they exist, nothing here may change — a
//! test that looks wrong at that point is a stop-and-report, not an edit.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{run_test, shared_app};
use serde_json::json;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tools::{
    self, Channel, Effect, InvokeMode, RegistryError, ToolContext, ToolDef, ToolError,
    ToolRegistryBuilder,
};
use uuid::Uuid;

/// A throwaway write tool with no `describe`, for the registry validation
/// tests: it must never reach a running registry.
fn write_tool_without_describe(name: &'static str) -> ToolDef {
    ToolDef::builder::<serde_json::Value, serde_json::Value>(
        name,
        "A tool",
        "A tool with no describe",
    )
    .effect(Effect::Write)
    .permission("administer site")
    .execute(|_ctx, input: serde_json::Value| async move { Ok(input) })
    .build()
}

// =============================================================================
// The registry refuses at boot.
// =============================================================================

#[test]
fn a_write_tool_with_no_describe_is_refused() {
    let err = ToolRegistryBuilder::new()
        .register(write_tool_without_describe("no_describe_write"))
        .build()
        .expect_err("a write tool with no describe must not build");
    assert!(matches!(err, RegistryError::MissingDescribe(name) if name == "no_describe_write"));
}

#[test]
fn a_destructive_tool_with_no_describe_is_refused() {
    let def = ToolDef::builder::<serde_json::Value, serde_json::Value>(
        "no_describe_destroy",
        "A tool",
        "A destructive tool with no describe",
    )
    .effect(Effect::Destructive)
    .permission("administer site")
    .execute(|_ctx, input: serde_json::Value| async move { Ok(input) })
    .build();

    let err = ToolRegistryBuilder::new()
        .register(def)
        .build()
        .expect_err("a destructive tool with no describe must not build");
    assert!(matches!(err, RegistryError::MissingDescribe(name) if name == "no_describe_destroy"));
}

#[test]
fn a_read_tool_needs_no_describe() {
    let def = ToolDef::builder::<serde_json::Value, serde_json::Value>(
        "a_read_tool",
        "A tool",
        "A read tool",
    )
    .effect(Effect::Read)
    .permission("access content")
    .execute(|_ctx, input: serde_json::Value| async move { Ok(input) })
    .build();

    let registry = ToolRegistryBuilder::new()
        .register(def)
        .build()
        .expect("a read tool needs no describe");
    assert!(registry.get("a_read_tool").is_some());
}

#[test]
fn a_bad_tool_name_is_refused() {
    for bad in ["BadName", "bad-name", "1bad", "bad.name", ""] {
        let name: &'static str = Box::leak(bad.to_string().into_boxed_str());
        let def = ToolDef::builder::<serde_json::Value, serde_json::Value>(
            name,
            "A tool",
            "A tool with a bad name",
        )
        .effect(Effect::Read)
        .permission("access content")
        .execute(|_ctx, input: serde_json::Value| async move { Ok(input) })
        .build();

        let err = ToolRegistryBuilder::new()
            .register(def)
            .build()
            .expect_err(&format!("'{bad}' must be refused"));
        assert!(
            matches!(err, RegistryError::InvalidName(_)),
            "{bad}: {err:?}"
        );
    }
}

#[test]
fn a_duplicate_tool_name_is_refused() {
    let one = ToolDef::builder::<serde_json::Value, serde_json::Value>(
        "dup_tool",
        "A tool",
        "The first of two",
    )
    .effect(Effect::Read)
    .permission("access content")
    .execute(|_ctx, input: serde_json::Value| async move { Ok(input) })
    .build();
    let two = ToolDef::builder::<serde_json::Value, serde_json::Value>(
        "dup_tool",
        "A tool",
        "The second of two",
    )
    .effect(Effect::Read)
    .permission("access content")
    .execute(|_ctx, input: serde_json::Value| async move { Ok(input) })
    .build();

    let err = ToolRegistryBuilder::new()
        .register(one)
        .register(two)
        .build()
        .expect_err("a duplicate tool name must be refused");
    assert!(matches!(err, RegistryError::DuplicateName(name) if name == "dup_tool"));
}

// =============================================================================
// The real registry: the ten operations this part registers.
// =============================================================================

#[test]
fn the_real_registry_has_the_ten_registered_operations() {
    let expected = [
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
    for name in expected {
        let tool = tools::registry()
            .get(name)
            .unwrap_or_else(|| panic!("'{name}' must be registered"));
        assert!(
            !tool.input_schema().is_null(),
            "{name} needs an input schema"
        );
        assert!(
            !tool.output_schema().is_null(),
            "{name} needs an output schema"
        );
        if matches!(tool.effect(), Effect::Write | Effect::Destructive) {
            assert!(
                tool.has_describe(),
                "{name} is a write/destructive tool and needs describe"
            );
        }
    }
}

// =============================================================================
// The guard: nothing but `tools::invoke` may run a handler.
// =============================================================================

#[test]
fn calling_a_handler_directly_trips_the_guard() {
    run_test(async {
        let app = shared_app().await;
        let tool = tools::registry()
            .get("content_type_list")
            .expect("content_type_list is registered");
        let ctx = ToolContext {
            state: app.state.clone(),
            principal: UserContext::administrator(Uuid::now_v7(), vec![]),
            channel: Channel::HttpToken,
        };
        let result = tool.execute(ctx, json!({})).await;
        assert!(
            matches!(result, Err(ToolError::Internal)),
            "a handler called outside tools::invoke must refuse: {result:?}"
        );
    });
}

// =============================================================================
// `tools::invoke` itself.
// =============================================================================

#[test]
fn an_unknown_tool_name_is_not_found() {
    run_test(async {
        let app = shared_app().await;
        let principal = UserContext::administrator(Uuid::now_v7(), vec![]);
        let result = tools::invoke(
            &app.state,
            &principal,
            Channel::HttpToken,
            "no_such_tool",
            json!({}),
            InvokeMode::Normal,
        )
        .await;
        assert!(matches!(result, Err(ToolError::NotFound)), "{result:?}");
    });
}

#[test]
fn invalid_input_is_refused_with_a_json_pointer() {
    run_test(async {
        let app = shared_app().await;
        // Anonymous: input is validated before the permission check, so this
        // still reports the bad input rather than "unauthenticated".
        let principal = UserContext::anonymous();
        let result = tools::invoke(
            &app.state,
            &principal,
            Channel::HttpToken,
            "item_create",
            json!({"title": "Missing the content type"}),
            InvokeMode::Normal,
        )
        .await;
        match result {
            Err(ToolError::InvalidInput { pointer, message }) => {
                assert!(!pointer.is_empty(), "the pointer must name the bad value");
                assert!(!message.is_empty());
            }
            other => panic!("expected InvalidInput, got {other:?}"),
        }
    });
}

#[test]
fn an_anonymous_caller_is_unauthenticated_not_forbidden() {
    run_test(async {
        let app = shared_app().await;
        let principal = UserContext::anonymous();
        let result = tools::invoke(
            &app.state,
            &principal,
            Channel::HttpToken,
            "item_create",
            json!({"content_type": "page", "title": "Anon item"}),
            InvokeMode::Normal,
        )
        .await;
        assert!(
            matches!(result, Err(ToolError::Unauthenticated)),
            "{result:?}"
        );
    });
}

#[test]
fn a_user_without_the_permission_does_not_see_the_tool_and_is_refused_calling_it() {
    run_test(async {
        let app = shared_app().await;
        let principal =
            UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);

        let visible: Vec<&str> = tools::registry()
            .visible_to(&principal)
            .iter()
            .map(|t| t.name())
            .collect();
        assert!(
            !visible.contains(&"item_create"),
            "a caller without 'create content' must not see item_create: {visible:?}"
        );
        assert!(
            visible.contains(&"item_list"),
            "a caller with 'access content' must see item_list: {visible:?}"
        );

        let result = tools::invoke(
            &app.state,
            &principal,
            Channel::HttpToken,
            "item_create",
            json!({"content_type": "page", "title": "No permission"}),
            InvokeMode::Normal,
        )
        .await;
        match result {
            Err(ToolError::Forbidden { permission }) => assert_eq!(permission, "create content"),
            other => panic!("expected Forbidden, got {other:?}"),
        }
    });
}

// =============================================================================
// One audit row per invocation, sensitive values redacted.
// =============================================================================

#[test]
fn redact_replaces_every_x_sensitive_value() {
    let schema = json!({
        "type": "object",
        "properties": {
            "password": {"type": "string", "x-sensitive": true},
            "name": {"type": "string"},
        },
    });
    let input = json!({"password": "hunter2", "name": "kept"});
    let redacted = tools::audit::redact(&schema, &input);
    assert_eq!(redacted["password"], json!("[redacted]"));
    assert_eq!(redacted["name"], json!("kept"));
}

#[test]
fn one_tool_invocation_row_is_written_per_call() {
    run_test(async {
        let app = shared_app().await;
        let principal = UserContext::administrator(Uuid::now_v7(), vec![]);

        let before: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tool_invocation WHERE tool = $1")
                .bind("content_type_list")
                .fetch_one(&app.db)
                .await
                .unwrap();

        let result = tools::invoke(
            &app.state,
            &principal,
            Channel::HttpToken,
            "content_type_list",
            json!({}),
            InvokeMode::Normal,
        )
        .await;
        assert!(result.is_ok(), "{result:?}");

        let after: i64 = sqlx::query_scalar("SELECT count(*) FROM tool_invocation WHERE tool = $1")
            .bind("content_type_list")
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(after, before + 1, "exactly one row per invocation");

        let (channel, effect, outcome, user_id): (String, String, String, Option<Uuid>) =
            sqlx::query_as(
                "SELECT channel, effect, outcome, user_id FROM tool_invocation \
             WHERE tool = $1 ORDER BY created DESC LIMIT 1",
            )
            .bind("content_type_list")
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(channel, "http_token");
        assert_eq!(effect, "read");
        assert_eq!(outcome, "ok");
        assert_eq!(user_id, Some(principal.id));
    });
}
