//! B74 fixture: plugin navigation entries with a parent.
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
//! A fourth, `/test-menu-entries/under`, needs [`PERM_UNDER`] and sits under an entry of
//! `test_main_entries`: where that plugin is off, it is in no menu.
//!
//! All four are navigation only (`MenuRoute::page`); none is served.

use trovato_sdk::prelude::*;
use trovato_sdk::types::MenuRoute;

/// The permission the gated entry requires.
pub const PERM_EXTRA: &str = "see test menu extra";

/// The permission the entry under another plugin's requires.
pub const PERM_UNDER: &str = "see test menu under";

/// Declare the permissions the gated entries require.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![
        PermissionDefinition::new(PERM_EXTRA, "See the gated test entry in the account menu"),
        PermissionDefinition::new(PERM_UNDER, "See the test entry under another plugin's"),
    ]
}

/// Register the account menu entries.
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
        MenuRoute::page("/test-menu-entries/under", "Test menu under")
            .parent("/test-main-entries/account")
            .permission(PERM_UNDER)
            .weight(4),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_sits_in_the_account_menu() {
        let entries = __inner_tap_menu();
        assert_eq!(entries.len(), 4);
        assert!(entries.iter().all(|e| e.visible));
        let parents: Vec<Option<&str>> = entries.iter().map(|e| e.parent.as_deref()).collect();
        let (own, under) = (Some("/user"), Some("/test-main-entries/account"));
        assert_eq!(parents, [own, own, own, under]);
    }
}
