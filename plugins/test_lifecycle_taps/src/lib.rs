//! B611a test fixture: records each lifecycle and category tag tap the kernel
//! calls, so the suite can read back what was called, where and with what.
//!
//! - `tap_install`, `tap_enable`, `tap_disable`, `tap_uninstall` append their
//!   name to the `lifecycle` variable (a JSON array), which is per site. Each
//!   returns `Err(reason)` when the variable `fail_<name>` (`fail_enable`,
//!   ...) holds a reason.
//! - `tap_enable` and `tap_uninstall` record in `enable_table` and
//!   `uninstall_table` whether the plugin's table `tlt_marker` existed when
//!   they ran (`present` or `absent`).
//! - `tap_categories_term_insert`, `_update` and `_delete` append
//!   `{tap, term, committed}` to the `t.<id>` variable (the id without its
//!   dashes: a `site_config` key holds 64 characters), where `committed`
//!   says whether the tag item was already stored when the tap ran: the
//!   tag with its label after an insert or update, no row after a delete.

use serde_json::{Value, json};
use trovato_sdk::host;
use trovato_sdk::plugin_tap_result;
use trovato_sdk::types::TermEventData;

/// Append `entry` to the JSON array in the variable `key`.
fn append(key: &str, entry: Value) {
    let mut calls: Vec<Value> = host::variables_get(key, "[]")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    calls.push(entry);
    let _ = host::variables_set(key, &Value::Array(calls).to_string());
}

/// Whether the plugin's own table exists now: `present` or `absent`.
fn own_table() -> &'static str {
    // A query of a table that is not there fails.
    match host::query_raw("SELECT count(*) AS n FROM tlt_marker", &[]) {
        Ok(_) => "present",
        Err(_) => "absent",
    }
}

/// Record a lifecycle tap, then fail with the reason `fail_<name>` holds.
/// `tap_enable` and `tap_uninstall` also record, in `<name>_table`, whether
/// the plugin's table existed when they ran.
fn lifecycle(name: &str) -> Result<(), String> {
    append("lifecycle", json!(name));
    if name == "enable" || name == "uninstall" {
        let _ = host::variables_set(&format!("{name}_table"), own_table());
    }
    let reason = host::variables_get(&format!("fail_{name}"), "").unwrap_or_default();
    if reason.is_empty() {
        Ok(())
    } else {
        Err(reason)
    }
}

#[plugin_tap_result]
pub fn tap_install() -> Result<(), String> {
    lifecycle("install")
}

#[plugin_tap_result]
pub fn tap_enable() -> Result<(), String> {
    lifecycle("enable")
}

#[plugin_tap_result]
pub fn tap_disable() -> Result<(), String> {
    lifecycle("disable")
}

#[plugin_tap_result]
pub fn tap_uninstall() -> Result<(), String> {
    lifecycle("uninstall")
}

/// The label tag `id` holds now, `None` when there is no such tag: the title
/// of its tag item (BG11 part 13), or the label of a workflow stage, which
/// stays a row of `category_tag`.
fn stored_label(id: &str) -> Option<String> {
    let read = |sql: &str| -> Option<String> {
        let raw = host::query_raw(sql, &[json!(id)]).ok()?;
        let rows: Vec<Value> = serde_json::from_str(&raw).ok()?;
        rows.first()?.get("label")?.as_str().map(str::to_string)
    };
    read("SELECT title AS label FROM item WHERE id = $1::uuid AND kind = 2").or_else(|| {
        read("SELECT label FROM category_tag WHERE id = $1::uuid AND category_id = 'stages'")
    })
}

/// The variable a tag's calls are recorded in.
fn term_key(id: &str) -> String {
    format!("t.{}", id.replace('-', ""))
}

fn term_written(tap: &str, term: TermEventData) -> Result<(), String> {
    let committed = stored_label(&term.id).as_deref() == Some(term.label.as_str());
    let key = term_key(&term.id);
    append(
        &key,
        json!({ "tap": tap, "term": term, "committed": committed }),
    );
    Ok(())
}

#[plugin_tap_result]
pub fn tap_categories_term_insert(term: TermEventData) -> Result<(), String> {
    term_written("insert", term)
}

#[plugin_tap_result]
pub fn tap_categories_term_update(term: TermEventData) -> Result<(), String> {
    term_written("update", term)
}

#[plugin_tap_result]
pub fn tap_categories_term_delete(term_id: String) -> Result<(), String> {
    let committed = stored_label(&term_id).is_none();
    append(
        &term_key(&term_id),
        json!({ "tap": "delete", "term": term_id, "committed": committed }),
    );
    Ok(())
}
