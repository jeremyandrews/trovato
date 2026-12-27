//! BG11p5b test fixture: records every item tap the kernel calls, with the
//! whole payload.
//!
//! Each of the seven item taps writes one row to `tit_log`, a table the test
//! creates: the tap, the item's type and the payload. Every item payload says
//! the type (`type` in an item, `item_type` in the presave and access inputs),
//! so a test with types of its own reads its own rows alone. The answers change
//! nothing: no field on presave, no markup on view, no opinion on access.

use serde_json::{Value, json};
use trovato_sdk::prelude::*;

/// Write one row. Best effort: the suite reads the log, not the return.
fn record(tap: &str, payload: &Value) {
    let item_type = payload["item_type"]
        .as_str()
        .or_else(|| payload["type"].as_str())
        .unwrap_or_default();
    let _ = trovato_sdk::host::execute_raw(
        "INSERT INTO tit_log (tap, item_type, payload) VALUES ($1, $2, $3)",
        &[json!(tap), json!(item_type), json!(payload.to_string())],
    );
}

#[plugin_tap]
pub fn tap_item_presave(input: Value) -> Value {
    record("presave", &input);
    json!({})
}

#[plugin_tap]
pub fn tap_item_insert(item: Value) -> Value {
    record("insert", &item);
    json!({})
}

#[plugin_tap]
pub fn tap_item_update(item: Value) -> Value {
    record("update", &item);
    json!({})
}

#[plugin_tap]
pub fn tap_item_update_index(item: Value) -> Value {
    record("update_index", &item);
    json!({})
}

#[plugin_tap]
pub fn tap_item_delete(item: Value) -> Value {
    record("delete", &item);
    json!({})
}

#[plugin_tap]
pub fn tap_item_view(item: Value) -> String {
    record("view", &item);
    String::new()
}

#[plugin_tap]
pub fn tap_item_access(input: Value) -> AccessResult {
    record("access", &input);
    AccessResult::Neutral
}
