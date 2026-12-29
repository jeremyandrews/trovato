//! The permissions of the plugins that ship with Trovato, by plugin (B366).
//!
//! A permission belongs to the plugin that declared it first
//! ([`super::permission_registry`]). For a shipped plugin this list is that
//! first declaration: a permission here is its plugin's before the plugin was
//! ever enabled on a site, and a grant made to a role ahead of it (a new
//! site's own roles are given some) can go to no other plugin.
//!
//! **A shipped plugin that declares a new permission adds it here.** To give a
//! permission to another shipped plugin, move its line: the next start gives
//! it to the new plugin with every role's grant. To rename one, change it here
//! and rename it in `role_permissions` with a kernel migration; the old name's
//! row in `plugin_permission` goes when the plugin next answers and no role
//! holds it. To make one the kernel's, take it out here and add it to
//! [`crate::models::role::KERNEL_PERMISSIONS`].
//!
//! The permissions a plugin shares with the kernel are not here: the kernel's
//! own ([`crate::models::role::KERNEL_PERMISSIONS`], which `trovato_ai` and
//! `trovato_categories` repeat), and the ones the kernel makes for every
//! content type ([`crate::content::type_permissions`]), whose names depend on
//! the types of the site. A test holds the list to what the plugins declare.

use super::names;

/// `(plugin, its permissions)`.
pub const SHIPPED_PERMISSIONS: &[(&str, &[&str])] = &[
    (names::AUDIT_LOG, &["view audit log"]),
    (names::BLOCK_EDITOR, &["use block editor"]),
    (names::BOOK, &["administer books"]),
    (names::CAPTCHA, &["administer captcha"]),
    (
        names::COMMENTS,
        &[
            "administer comments",
            "post comments",
            "edit own comments",
            "delete own comments",
            "skip comment approval",
            "set item comment status",
        ],
    ),
    (names::CONFIG_TRANSLATION, &["translate configuration"]),
    (names::CONTACT, &["access site-wide contact form"]),
    (names::CONTENT_LOCKING, &["break content lock"]),
    (names::CONTENT_TRANSLATION, &["translate content"]),
    (names::DOC_INGEST, &["administer doc ingest"]),
    (
        names::FIELD_ACCESS_REF,
        &["view pii", "view salary", "clearance 3", "clearance 5"],
    ),
    (names::GROUPS, &["administer group types"]),
    (names::IMAGE_STYLES, &["administer image styles"]),
    (names::LOCALE, &["administer locale", "translate interface"]),
    (
        names::MEDIA,
        &[
            "access media overview",
            "create media",
            "edit own media",
            "edit any media",
            "delete own media",
            "delete any media",
            "administer media",
            "administer media types",
        ],
    ),
    (names::OAUTH2, &["administer oauth clients"]),
    (names::OIDC_LOGIN, &["administer external login"]),
    (
        names::PAGE_BUILDER,
        &["edit any landing_page", "delete any landing_page"],
    ),
    (names::RECORD_REF, &["view secret_notes"]),
    (
        names::REDIRECTS,
        &["administer redirects", "view redirects"],
    ),
    (names::SCHEDULED_PUBLISHING, &["schedule publishing"]),
    (names::SEO, &["administer seo", "edit seo fields"]),
    (names::SERIES, &["view series navigation"]),
    (names::WEBHOOKS, &["administer webhooks"]),
];

/// The shipped plugin `permission` belongs to.
pub fn owner(permission: &str) -> Option<&'static str> {
    SHIPPED_PERMISSIONS
        .iter()
        .find(|(_, permissions)| permissions.contains(&permission))
        .map(|(plugin, _)| *plugin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// One owner each, only a plugin that no other can pass for, and never a
    /// permission of the kernel's.
    #[test]
    fn a_shipped_permission_has_one_owner() {
        let mut seen = HashSet::new();
        for (plugin, permissions) in SHIPPED_PERMISSIONS {
            assert!(names::is_bundled_only(plugin), "{plugin}");
            for permission in *permissions {
                assert!(seen.insert(permission), "{permission} is listed twice");
                assert!(
                    !crate::models::role::KERNEL_PERMISSIONS.contains(permission),
                    "{permission} is the kernel's"
                );
                assert_eq!(owner(permission), Some(*plugin));
            }
        }
        assert_eq!(owner("take notes"), None);
    }
}
