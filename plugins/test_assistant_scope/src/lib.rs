//! 0.102 e2e fixture: a plugin that can be **configured by conversation**.
//!
//! The smallest thing that exercises an Assistant scope, its context tap and
//! the plugin tools a scope names, end to end. It owns one piece of state, a
//! widget's colour, in a plugin variable, and declares three tools:
//!
//! - `test_assistant_scope_read_widget`, a read the invoker runs as soon as the
//!   model calls it;
//! - `test_assistant_scope_set_widget_color`, a write the invoker turns into a
//!   proposal, so the variable must still be unchanged after the model asks for
//!   it and only change once a person applies;
//! - `test_assistant_scope_fail_loudly`, a read that fails on purpose, because a
//!   tool saying no has to reach the model as a result rather than killing the
//!   turn.
//!
//! It also declares a **deliberately invalid** third scope (it names a tool no
//! plugin registered), so the registry's drop-and-warn path is exercised by a
//! real plugin rather than only by a unit test: a site with one bad scope
//! declaration must still boot, and must still register the good scope beside
//! it.

use trovato_sdk::host;
use trovato_sdk::prelude::*;

/// Permission the scope and its tools are gated on. An administrator passes
/// without it.
const PERM: &str = "configure test widget";

/// The plugin variable holding the widget's colour.
const COLOR_VAR: &str = "color";

/// What the widget's colour is before anyone sets one.
const UNSET: &str = "unset";

const READ: &str = "test_assistant_scope_read_widget";
const SET_COLOR: &str = "test_assistant_scope_set_widget_color";
const FAIL: &str = "test_assistant_scope_fail_loudly";

/// The widget's current colour.
fn current_color() -> String {
    host::variables_get(COLOR_VAR, UNSET).unwrap_or_else(|_| UNSET.to_string())
}

/// Declare the permission the scope and its tools need.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(PERM, "Configure the test widget")]
}

/// Declare what can be configured by conversation.
#[plugin_tap]
pub fn tap_assistant_scopes() -> Vec<AssistantScope> {
    vec![
        AssistantScope::new("test_widget", "Test widget", PERM, AssistantIdKind::String)
            .description("Configure a test widget")
            .prompt("You configure a test widget.")
            .suggestions(["What colour is the widget?", "Make it teal"])
            .tools([READ, SET_COLOR, FAIL]),
        // An item scope, so the kernel's automatic launcher on an item page has
        // something to attach to. `conference` is a content type the kernel's
        // own test fixture seeds, so this needs no other plugin enabled.
        AssistantScope::new(
            "test_conference",
            "Test conference",
            PERM,
            AssistantIdKind::Item,
        )
        .description("Configure a conference")
        .item_types(["conference"])
        .prompt("You configure a conference.")
        .tool(READ),
        // Invalid on purpose: a tool no plugin registered. The registry must
        // drop this scope, keep the one above, and record why.
        AssistantScope::new(
            "broken_widget",
            "Broken widget",
            PERM,
            AssistantIdKind::String,
        )
        .prompt("This scope should never be registered.")
        .tool("test_assistant_scope_no_such_tool"),
    ]
}

/// Declare the tools the scopes name.
#[plugin_tap]
pub fn tap_tools() -> Vec<ToolDeclaration> {
    vec![
        ToolDeclaration::read(
            READ,
            "Read the widget",
            "Read the widget's current colour.",
            PERM,
        )
        .output_schema(serde_json::json!({
            "type": "object",
            "properties": {"color": {"type": "string"}},
            "required": ["color"]
        })),
        ToolDeclaration::write(
            SET_COLOR,
            "Set the widget colour",
            "Set the widget's colour.",
            PERM,
        )
        .idempotent(true)
        .input_schema(serde_json::json!({
            "type": "object",
            "required": ["color"],
            "properties": {
                "color": {"type": "string"},
                // Never stored in the tool audit record.
                "note": {"type": "string", "x-sensitive": true}
            }
        }))
        .output_schema(serde_json::json!({
            "type": "object",
            "properties": {"color": {"type": "string"}},
            "required": ["color"]
        })),
        ToolDeclaration::read(FAIL, "Fail loudly", "Always fails, on purpose.", PERM),
    ]
}

/// Describe the widget being configured.
#[plugin_tap]
pub fn tap_assistant_context(request: AssistantContextRequest) -> AssistantContext {
    let id = request.scope_id.unwrap_or_default();
    let color = current_color();
    if request.scope == "test_conference" {
        return AssistantContext::new(
            format!("Conference {id}"),
            format!("Conference {id} exists. The widget colour is {color}."),
        )
        .link("View conference", format!("/item/{id}"));
    }
    AssistantContext::new(
        format!("Widget {id}"),
        format!("Widget {id} has color {color}."),
    )
    .link("View widget", format!("/widget/{id}"))
}

/// Answer one tool call.
#[plugin_tap]
pub fn tap_tool(request: ToolRequest) -> ToolResponse {
    // The belt over the invoker's braces: the invoker already checked the
    // tool's permission, and this checks again at the moment of the call,
    // because that is where the change happens.
    if !host::current_user_has_permission(PERM) {
        return ToolResponse::forbidden("You do not have permission to configure the widget.");
    }

    match request.tool.as_str() {
        READ => ToolResponse::output(serde_json::json!({"color": current_color()})),
        FAIL => ToolResponse::failed("conflict", "as requested"),
        SET_COLOR => set_widget_color(&request),
        other => ToolResponse::not_found(format!("no such tool: {other}")),
    }
}

/// The one write: describe, then (once applied) carry out.
fn set_widget_color(request: &ToolRequest) -> ToolResponse {
    let Some(color) = request.input.get("color").and_then(|v| v.as_str()) else {
        return ToolResponse::invalid("set_widget_color needs a `color` string");
    };

    match request.mode {
        // Describe changes nothing. That is the whole contract: what the person
        // reads on the proposal card is produced without the change happening.
        ToolMode::Describe => ToolResponse::described(format!("Set widget color to {color}")),
        ToolMode::Execute => match host::variables_set(COLOR_VAR, color) {
            Ok(()) => ToolResponse::output_with_summary(
                serde_json::json!({"color": color}),
                format!("Widget color is now {color}"),
            ),
            Err(code) => ToolResponse::failed(
                "internal",
                format!("could not write the widget colour (host error {code})"),
            ),
        },
    }
}
