//! B81c fixture: a plugin that declares one bulk action.
//!
//! `archive` is listed in the content list's select for a user holding
//! [`PERM_ARCHIVE`]. The kernel hands `tap_bulk_action` one chunk of the item
//! ids the submitting user may edit; the tap retitles each one through the
//! `item-api`, which is judged as that same user, and reports the counts.

use serde_json::{Value, json};
use trovato_sdk::prelude::*;

/// The permission the declared action requires.
pub const PERM_ARCHIVE: &str = "archive test content";

/// The prefix `archive` puts on a title.
pub const ARCHIVED: &str = "Archived: ";

/// Declare the permission the action requires.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        PERM_ARCHIVE,
        "Archive content in bulk (test fixture)",
    )]
}

/// Run one chunk of `archive`: retitle each item as the submitting user.
#[plugin_tap]
pub fn tap_bulk_action(input: Value) -> Value {
    let mut succeeded = 0u64;
    let mut failed = 0u64;
    let ids = input
        .get("item_ids")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for id in ids.iter().filter_map(Value::as_str) {
        let archived = match trovato_sdk::host::get_item(id) {
            Ok(Some(item)) if input.get("action").and_then(Value::as_str) == Some("archive") => {
                trovato_sdk::host::save_item(
                    &json!({ "id": id, "title": format!("{ARCHIVED}{}", item.title) }),
                )
                .map(|saved| saved.is_some())
                .unwrap_or(false)
            }
            _ => false,
        };
        if archived {
            succeeded += 1;
        } else {
            failed += 1;
        }
    }
    json!({ "succeeded": succeeded, "failed": failed })
}
