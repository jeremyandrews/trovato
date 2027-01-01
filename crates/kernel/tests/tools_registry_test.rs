//! The tool registry's boot rules, the one-invoker guard and the audit
//! redaction (B419a). None of these need a database.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use trovato_kernel::tools::{
    Description, Effect, Registry, RegistryError, Tool, ToolError, audit::redact,
};

#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct Echo {
    text: String,
    #[schemars(extend("x-sensitive" = true))]
    secret: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct EchoOut {
    text: String,
}

fn tool(name: &str, effect: Effect) -> Tool {
    Tool::new(
        name,
        "A test tool",
        "Echoes its input back. Used by the registry tests.",
        effect,
        "access content",
        |_ctx, input: Echo| async move { Ok::<_, ToolError>(EchoOut { text: input.text }) },
    )
}

fn with_describe(tool: Tool) -> Tool {
    tool.with_describe(|_ctx, input: Echo| async move {
        Ok::<_, ToolError>(Description {
            summary: format!("would echo {}", input.text),
            details: serde_json::json!({}),
        })
    })
}

#[test]
fn a_write_tool_without_describe_is_refused() {
    let mut registry = Registry::new();
    let err = registry
        .register(tool("probe_write", Effect::Write))
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::MissingDescribe(ref n) if n == "probe_write"),
        "{err:?}"
    );
}

#[test]
fn a_destructive_tool_without_describe_is_refused() {
    let mut registry = Registry::new();
    let err = registry
        .register(tool("probe_destroy", Effect::Destructive))
        .unwrap_err();
    assert!(matches!(err, RegistryError::MissingDescribe(_)), "{err:?}");
}

#[test]
fn a_write_tool_with_describe_and_a_read_tool_without_are_accepted() {
    let mut registry = Registry::new();
    registry
        .register(with_describe(tool("probe_write", Effect::Write)))
        .unwrap();
    registry
        .register(with_describe(tool("probe_destroy", Effect::Destructive)))
        .unwrap();
    registry.register(tool("probe_read", Effect::Read)).unwrap();
    assert_eq!(registry.names().len(), 3);
}

#[test]
fn a_bad_name_is_refused() {
    let too_long = format!("a{}", "b".repeat(64));
    for name in [
        "",
        "Item_create",
        "1item",
        "_item",
        "item.create",
        "item-create",
        "item create",
        too_long.as_str(),
    ] {
        let mut registry = Registry::new();
        let err = registry.register(tool(name, Effect::Read)).unwrap_err();
        assert!(
            matches!(err, RegistryError::BadName(_)),
            "{name:?}: {err:?}"
        );
    }
    // Sixty four characters is allowed.
    let longest = format!("a{}", "b".repeat(63));
    Registry::new()
        .register(tool(&longest, Effect::Read))
        .unwrap();
}

#[test]
fn a_duplicate_name_is_refused() {
    let mut registry = Registry::new();
    registry.register(tool("probe_read", Effect::Read)).unwrap();
    let err = registry
        .register(tool("probe_read", Effect::Read))
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::Duplicate(ref n) if n == "probe_read"),
        "{err:?}"
    );
}

#[test]
fn schemas_are_objects_and_inputs_refuse_extra_properties() {
    let t = tool("probe_read", Effect::Read);
    let input = t.input_schema();
    let output = t.output_schema();
    assert_eq!(input["type"], "object");
    assert_eq!(output["type"], "object");
    assert_eq!(input["additionalProperties"], false, "{input}");
    assert!(
        input["$schema"].as_str().unwrap().contains("2020-12"),
        "{input}"
    );
}

#[test]
fn the_kernel_registers_every_operation() {
    let registry = trovato_kernel::tools::registry();
    let mut names: Vec<_> = registry.names().into_iter().map(str::to_string).collect();
    names.sort();
    let mut expected = vec![
        "category_list",
        "category_list_tags",
        "content_type_list",
        "content_type_restore",
        "field_access_set",
        "image_set_create",
        "image_set_delete",
        "image_set_update",
        "image_style_create",
        "image_style_delete",
        "image_style_update",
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
        "item_translation_delete",
        "item_translation_remove",
        "item_translation_revert",
        "item_translation_save",
        "item_unpublish",
        "item_update",
        "menu_create",
        "menu_delete",
        "menu_get",
        "menu_link_create",
        "menu_link_delete",
        "menu_link_update",
        "menu_list",
        "menu_override_set",
        "menu_update",
        "oauth_client_revoke",
        "oauth_consent_revoke",
        "oauth_registration_set",
        "proposal_get",
        "role_create",
        "role_delete",
        "role_list",
        "role_permissions_set",
        "role_update",
        "search_query",
        "search_weights_restore",
        "stage_discard",
        "stage_list",
        "site_settings_get",
        "site_settings_save",
        "stage_publish",
        "stage_review",
        "theme_images_set",
        "tile_create",
        "tile_delete",
        "tile_get",
        "tile_list",
        "tile_update",
        "undo_stage_publish",
        "undo_stage_publish_review",
        "unique_check_again",
        "unique_check_cancel",
        "user_password_reset_send",
        "user_second_factor_reset",
        "user_unlock",
    ];
    expected.sort();
    assert_eq!(names, expected);
    for name in names {
        let t = registry.get(&name).unwrap();
        if t.effect() != Effect::Read {
            assert!(t.has_describe(), "{name} must carry describe");
        }
    }
}

#[test]
fn redact_replaces_only_sensitive_values() {
    let t = tool("probe_read", Effect::Read);
    let input = serde_json::json!({"text": "hello", "secret": "hunter2"});
    let redacted = redact(&t.input_schema(), &input);
    assert_eq!(redacted["text"], "hello");
    assert_eq!(redacted["secret"], "[redacted]");
    // The original is untouched.
    assert_eq!(input["secret"], "hunter2");
}

/// Nothing outside `tools/invoke.rs` may run a handler: the two entry points
/// the invoker calls are named here, and no other file may mention a call,
/// however it is spelled (method or qualified path).
#[test]
fn only_the_invoker_calls_a_tool_handler() {
    fn scan(dir: &std::path::Path, hits: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                let name = path.file_name().unwrap().to_string_lossy().to_string();
                if name == "target" || name == "node_modules" || name == ".git" {
                    continue;
                }
                scan(&path, hits);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let is_invoker = path.ends_with("crates/kernel/src/tools/invoke.rs")
                    || path.ends_with("crates/kernel/src/tools/definition.rs");
                let is_this_guard = path.ends_with("crates/kernel/tests/tools_registry_test.rs");
                if is_invoker || is_this_guard {
                    continue;
                }
                for needle in ["call_execute(", "call_describe("] {
                    if text.contains(needle) {
                        hits.push(format!("{}: {needle}", path.display()));
                    }
                }
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let mut hits = Vec::new();
    scan(&root, &mut hits);
    assert!(
        hits.is_empty(),
        "handlers called outside the invoker: {hits:?}"
    );
}
