//! B378 test fixture: a plugin that says Grant.
//!
//! It answers `tap_item_access` only about items of its own test types, so
//! loading it changes nothing for any other type:
//!
//! - [`OWN_TYPE`]: Grant for every operation when the item's author is the
//!   user asking (`author_id == user_id`), the natural rule "an author may
//!   edit their own item".
//! - [`EDIT_TYPE`]: Grant for `edit` to everyone asked.
//! - [`VIEW_TYPE`]: the explicit unpublished grant for `view` to everyone
//!   asked, so it opens the type's drafts too (a plain Grant would not,
//!   B411).
//! - [`DENIED_TYPE`]: Grant for `edit` to everyone asked, the type the
//!   `test_item_deny` fixture denies edit on, so a test can show that a Deny
//!   wins over a Grant.
//!
//! Neutral about everything else.

use trovato_sdk::prelude::*;

/// Grant every operation to the item's author.
pub const OWN_TYPE: &str = "test_grant_own";

/// Grant `edit` to everyone.
pub const EDIT_TYPE: &str = "test_grant_edit";

/// Grant `view` to everyone, drafts included.
pub const VIEW_TYPE: &str = "test_grant_view";

/// The `test_item_deny` fixture's type: Grant `edit` to everyone.
pub const DENIED_TYPE: &str = "test_edit_denied";

#[plugin_tap]
pub fn tap_item_access(input: ItemAccessInput) -> AccessResult {
    let op = input.operation.as_str();
    let grant = match input.item_type.as_str() {
        // Deliberately unsafe. The kernel test needs a plugin that grants on
        // matching IDs alone so it can prove anonymous writes are refused.
        OWN_TYPE => input.author_id == input.user_id,
        EDIT_TYPE | DENIED_TYPE => op == "edit",
        VIEW_TYPE => op == "view",
        _ => false,
    };
    if !grant {
        AccessResult::Neutral
    } else if input.item_type == VIEW_TYPE {
        AccessResult::GrantUnpublished
    } else {
        AccessResult::Grant
    }
}
