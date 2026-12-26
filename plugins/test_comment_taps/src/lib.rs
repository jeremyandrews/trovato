//! BG11p8 test fixture: records each comment write tap the kernel calls, with
//! the whole payload, and answers `tap_comment_access` as a test told it to.
//!
//! - `tap_comment_insert`, `_update` and `_delete` append `{tap, payload}` to
//!   the variable `c.<id>`, the comment's id without its dashes (a
//!   `site_config` key holds 64 characters).
//! - `tap_item_insert`, `_update` and `_delete` append the same to `i.<id>`,
//!   so a test can show that a comment item calls none of them.
//! - `tap_comment_access` appends its input to `a.<comment id>` when a test has
//!   made that variable an array, and answers
//!   what the variable `v.<item id>` holds, the item being the one commented
//!   on: `Grant`, `GrantUnpublished` or `Deny`; Neutral otherwise.

use serde_json::{Value, json};
use trovato_sdk::host;
use trovato_sdk::prelude::*;

/// `<prefix>.<id without dashes>`.
fn key(prefix: &str, id: &Value) -> String {
    format!(
        "{prefix}.{}",
        id.as_str().unwrap_or_default().replace('-', "")
    )
}

/// Append `entry` to the JSON array in the variable `name`.
fn append(name: &str, entry: Value) {
    let mut calls: Vec<Value> = host::variables_get(name, "[]")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    calls.push(entry);
    let _ = host::variables_set(name, &Value::Array(calls).to_string());
}

/// Record one write tap under `<prefix>.<id>`.
fn record(prefix: &str, tap: &str, payload: Value) -> Value {
    append(
        &key(prefix, &payload["id"]),
        json!({ "tap": tap, "payload": payload }),
    );
    json!({})
}

#[plugin_tap]
pub fn tap_comment_insert(comment: Value) -> Value {
    record("c", "insert", comment)
}

#[plugin_tap]
pub fn tap_comment_update(comment: Value) -> Value {
    record("c", "update", comment)
}

#[plugin_tap]
pub fn tap_comment_delete(comment: Value) -> Value {
    record("c", "delete", comment)
}

#[plugin_tap]
pub fn tap_item_insert(item: Value) -> Value {
    record("i", "insert", item)
}

#[plugin_tap]
pub fn tap_item_update(item: Value) -> Value {
    record("i", "update", item)
}

#[plugin_tap]
pub fn tap_item_delete(item: Value) -> Value {
    record("i", "delete", item)
}

#[plugin_tap]
pub fn tap_comment_access(input: Value) -> AccessResult {
    let asked = key("a", &input["comment_id"]);
    if host::variables_get(&asked, "").is_ok_and(|v| v.starts_with('[')) {
        append(&asked, input.clone());
    }
    match host::variables_get(&key("v", &input["item_id"]), "")
        .unwrap_or_default()
        .as_str()
    {
        "Grant" => AccessResult::Grant,
        "GrantUnpublished" => AccessResult::GrantUnpublished,
        "Deny" => AccessResult::Deny,
        _ => AccessResult::Neutral,
    }
}
