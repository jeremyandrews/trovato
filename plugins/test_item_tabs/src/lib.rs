//! B657 fixture: two tabs beside an item's own.
//!
//! Both are local tasks of `/admin/content/:id`: one needs [`PERM_TASK`], one
//! needs nothing. They are navigation only (`MenuRoute::page`) and neither is
//! served, so only a test on a database of its own enables this plugin: on a
//! shared one its tabs would be admin menu entries that answer 404.

use trovato_sdk::prelude::*;
use trovato_sdk::types::MenuRoute;

/// The permission the gated tab requires.
pub const PERM_TASK: &str = "see test item tab";

/// The parent that makes an entry one of an item's tabs.
const ITEM_TABS: &str = "/admin/content/:id";

/// Declare the permission the gated tab requires.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        PERM_TASK,
        "See the gated test tab beside an item's own",
    )]
}

/// Register the two tabs.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::page("/admin/content/:id/test-task", "Test gated task")
            .parent(ITEM_TABS)
            .permission(PERM_TASK)
            .local_task()
            .weight(10),
        MenuRoute::page("/admin/content/:id/test-task-open", "Test open task")
            .parent(ITEM_TABS)
            .permission("")
            .local_task()
            .weight(11),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_entries_are_tabs_of_an_item() {
        let entries = __inner_tap_menu();
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .all(|e| e.local_task && e.visible && e.parent.as_deref() == Some(ITEM_TABS))
        );
    }
}
