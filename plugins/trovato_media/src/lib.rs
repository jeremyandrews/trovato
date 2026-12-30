//! Media plugin for Trovato.
//!
//! Ships the default media types (image, document, video, audio and remote
//! video), as configuration in its migrations, and declares the media
//! permissions. A media item is an item of kind `media`, decided by the
//! kernel's media rule (`crates/kernel/src/access/media.rs`), which no plugin's
//! `tap_item_access` answer reaches, so this plugin gives none.
//!
//! It used to declare a content type `media`. The files move (BG15 part 5)
//! made that type of a site that had it a media type, in place, so it is
//! declared no more: a new install has the five default types only.

use trovato_sdk::prelude::*;

/// The media permissions (BG15 part 4), read by the kernel's media rule
/// (`crates/kernel/src/access/media.rs`).
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![
        PermissionDefinition::new(
            "access media overview",
            "See the media library and every media item of the site, published or not",
        ),
        PermissionDefinition::new("create media", "Create media items of any type"),
        PermissionDefinition::new("edit own media", "Edit the media items you uploaded"),
        PermissionDefinition::new(
            "edit any media",
            "See and edit every media item of the site",
        ),
        PermissionDefinition::new("delete own media", "Delete the media items you uploaded"),
        PermissionDefinition::new("delete any media", "Delete any media item of the site"),
        PermissionDefinition::new(
            "administer media",
            "See, edit and delete every media item of the site",
        ),
        PermissionDefinition::new(
            "administer media types",
            "Add and edit media types and their fields",
        ),
    ]
}

/// The kernel's media library, under the permission its route asks for. The
/// same list at `/media`, in the site's theme, is no menu entry: it is for
/// editors, and a site's menu is for its readers.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuDefinition> {
    vec![
        MenuDefinition::new("/admin/content/media", "Media")
            .permission("access media overview")
            .parent("/admin"),
    ]
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn perm_returns_the_eight_media_permissions() {
        let perms = __inner_tap_perm();
        let names: Vec<&str> = perms.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "access media overview",
                "create media",
                "edit own media",
                "edit any media",
                "delete own media",
                "delete any media",
                "administer media",
                "administer media types",
            ]
        );
    }

    #[test]
    fn menu_returns_the_media_library_only() {
        let menus = __inner_tap_menu();
        assert_eq!(menus.len(), 1);
        assert_eq!(menus[0].path, "/admin/content/media");
        assert_eq!(menus[0].permission, "access media overview");
    }
}
