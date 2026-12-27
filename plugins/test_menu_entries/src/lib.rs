//! B74 fixture: plugin navigation entries with a parent, and (B657) two tabs
//! beside an item's own.
//!
//! Three entries under `/user`, the account menu, each standing for one rule
//! the kernel applies before a plugin entry reaches a template:
//!
//! - `/test-menu-entries/extra` needs [`PERM_EXTRA`], so it is drawn for a
//!   viewer holding it and for nobody else;
//! - `/user/{uid}/test-menu-entries` is the signed-in viewer's own page, drawn
//!   with their id in place of `{uid}` and never for an anonymous visitor;
//! - `/test-menu-entries/{slug}` names a segment nobody can fill, so it is a
//!   link no one can follow and is never drawn.
//!
//! Two local tasks of `/admin/content/:id`, an item's tabs: one needs
//! [`PERM_EXTRA`], one needs nothing.
//!
//! All five are navigation only (`MenuRoute::page`); none is served.

use trovato_sdk::prelude::*;
use trovato_sdk::types::MenuRoute;

/// The permission the gated entry requires.
pub const PERM_EXTRA: &str = "see test menu extra";

/// The parent that makes an entry one of an item's tabs.
const ITEM_TABS: &str = "/admin/content/:id";

/// Declare the permission the gated entry requires.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        PERM_EXTRA,
        "See the gated test entry in the account menu",
    )]
}

/// Register the three account menu entries and the two item tabs.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::page("/test-menu-entries/extra", "Test menu extra")
            .parent("/user")
            .permission(PERM_EXTRA)
            .weight(1),
        MenuRoute::page("/user/{uid}/test-menu-entries", "Test menu mine")
            .parent("/user")
            .permission("")
            .weight(2),
        MenuRoute::page("/test-menu-entries/{slug}", "Test menu unfollowable")
            .parent("/user")
            .permission("")
            .weight(3),
        MenuRoute::page("/admin/content/:id/test-task", "Test gated task")
            .parent(ITEM_TABS)
            .permission(PERM_EXTRA)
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
    fn every_entry_sits_under_the_account_menu() {
        let entries = __inner_tap_menu();
        let (tabs, account): (Vec<_>, Vec<_>) = entries.iter().partition(|e| e.local_task);
        assert_eq!(account.len(), 3);
        assert!(
            account
                .iter()
                .all(|e| e.parent.as_deref() == Some("/user") && e.visible)
        );
        assert_eq!(tabs.len(), 2);
        assert!(
            tabs.iter()
                .all(|e| e.parent.as_deref() == Some(ITEM_TABS) && e.visible)
        );
    }
}
