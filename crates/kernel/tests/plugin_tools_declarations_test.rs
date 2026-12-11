#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a plugin may declare from `tap_tools` (B419e): the registry refuses a
//! tool whose name is not `<plugin>_<action>`, one that clashes with a kernel
//! tool, a write that cannot describe, and records why, instead of failing a
//! boot. Enabling and disabling a plugin adds and removes its tools live, and
//! counts the change. An Assistant scope may name only registered tools.
//!
//! No database: the declarations are the whole input.

use serde_json::{Value, json};
use trovato_kernel::assistant::AssistantRegistry;
use trovato_kernel::tools::PluginTools;

fn declaration(name: &str, effect: &str, describe: bool) -> Value {
    json!({
        "name": name,
        "title": "A tool",
        "description": "Does a thing, for a test.",
        "input_schema": {"type": "object", "properties": {"x": {"type": "string"}}},
        "output_schema": {"type": "object"},
        "effect": effect,
        "idempotent": effect == "read",
        "permission": "access content",
        "describe": describe,
    })
}

fn declared(plugin: &str, tools: &[Value]) -> Vec<(String, String)> {
    vec![(plugin.to_string(), serde_json::to_string(tools).unwrap())]
}

#[test]
fn a_well_formed_declaration_is_registered() {
    let tools = PluginTools::from_tap_results(declared(
        "widgets",
        &[
            declaration("widgets_list", "read", false),
            declaration("widgets_paint", "write", true),
        ],
    ));
    assert_eq!(tools.names(), ["widgets_list", "widgets_paint"]);
    assert!(tools.rejections().is_empty(), "{:?}", tools.rejections());
}

#[test]
fn a_bad_prefix_a_kernel_clash_and_a_write_without_describe_are_dropped_with_reasons() {
    let tools = PluginTools::from_tap_results(declared(
        "item",
        &[
            // Another plugin's prefix.
            declaration("other_list", "read", false),
            // The kernel's own tool, whose prefix this plugin shares.
            declaration("item_create", "write", true),
            // A write that does not answer describe.
            declaration("item_paint", "write", false),
            // A destructive one, likewise.
            declaration("item_wipe", "destructive", false),
            // The plugin's name alone is not `<plugin>_<action>`.
            declaration("item", "read", false),
            // Fine.
            declaration("item_peek", "read", false),
        ],
    ));
    assert_eq!(tools.names(), ["item_peek"]);
    let reasons: std::collections::BTreeMap<String, String> = tools
        .rejections()
        .iter()
        .map(|r| (r.tool.clone(), r.reason.clone()))
        .collect();
    assert!(reasons["other_list"].contains("item_"), "{reasons:?}");
    assert!(reasons["item_create"].contains("kernel"), "{reasons:?}");
    assert!(reasons["item_paint"].contains("describe"), "{reasons:?}");
    assert!(reasons["item_wipe"].contains("describe"), "{reasons:?}");
    assert!(reasons.contains_key("item"), "{reasons:?}");
    assert!(tools.rejections().iter().all(|r| r.plugin == "item"));
}

#[test]
fn a_duplicate_a_bad_schema_and_unparsed_output_are_dropped_not_fatal() {
    let mut bad_schema = declaration("widgets_bad", "read", false);
    bad_schema["input_schema"] = json!({"type": 12});
    let tools = PluginTools::from_tap_results(declared(
        "widgets",
        &[
            declaration("widgets_a", "read", false),
            declaration("widgets_a", "read", false),
            bad_schema,
        ],
    ));
    assert_eq!(tools.names(), ["widgets_a"]);
    assert_eq!(tools.rejections().len(), 2, "{:?}", tools.rejections());

    let tools = PluginTools::from_tap_results(vec![("widgets".into(), "not json".into())]);
    assert!(tools.names().is_empty());
    assert_eq!(tools.rejections().len(), 1);
}

#[test]
fn disabling_a_plugin_removes_its_tools_and_counts_the_change() {
    let mut results = declared("widgets", &[declaration("widgets_list", "read", false)]);
    results.extend(declared(
        "gadgets",
        &[declaration("gadgets_list", "read", false)],
    ));
    let tools = PluginTools::from_tap_results(results);
    assert_eq!(tools.names(), ["gadgets_list", "widgets_list"]);
    let before = tools.change_count();

    tools.set_plugin_live("widgets", false);
    assert_eq!(tools.names(), ["gadgets_list"]);
    assert!(tools.get("widgets_list").is_none());
    assert!(tools.change_count() > before);

    // Saying the same thing again is not a change.
    let after_disable = tools.change_count();
    tools.set_plugin_live("widgets", false);
    assert_eq!(tools.change_count(), after_disable);

    tools.set_plugin_live("widgets", true);
    assert_eq!(tools.names(), ["gadgets_list", "widgets_list"]);
    assert!(tools.get("widgets_list").is_some());
    assert!(tools.change_count() > after_disable);
}

#[test]
fn an_assistant_scope_naming_an_unknown_tool_is_dropped_with_a_reason() {
    let scopes = json!([
        {"name": "good", "label": "Good", "description": "d", "permission": "administer site",
         "id_kind": "none", "prompt": "p", "tools": ["widgets_list", "item_list"]},
        {"name": "bad", "label": "Bad", "description": "d", "permission": "administer site",
         "id_kind": "none", "prompt": "p", "tools": ["widgets_list", "no_such_tool"]},
    ]);
    let registry = AssistantRegistry::from_tap_results(
        vec![("widgets".to_string(), scopes.to_string())],
        &|name| name == "widgets_list" || name == "item_list",
    );
    assert!(registry.get("good").is_some());
    assert!(registry.get("bad").is_none());
    let rejection = registry
        .rejections()
        .iter()
        .find(|r| r.scope == "bad")
        .expect("recorded");
    assert!(rejection.reason.contains("no_such_tool"), "{rejection:?}");
}
