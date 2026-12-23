//! Media plugin for Trovato.
//!
//! Provides a "media" content type wrapping file_managed with
//! alt text, caption, and credit fields.

use trovato_sdk::prelude::*;

#[plugin_tap]
pub fn tap_item_info() -> Vec<ContentTypeDefinition> {
    vec![ContentTypeDefinition {
        machine_name: "media".into(),
        label: "Media".into(),
        description: "A media entity with file, alt text, caption, and credit".into(),
        title_label: None,
        fields: vec![
            FieldDefinition::new("field_file", FieldType::File)
                .required()
                .label("File"),
            FieldDefinition::new("field_alt_text", FieldType::Text { max_length: None })
                .label("Alt Text"),
            FieldDefinition::new("field_caption", FieldType::TextLong).label("Caption"),
            FieldDefinition::new("field_credit", FieldType::Text { max_length: None })
                .label("Credit"),
        ],
    }]
}

/// The media permissions (BG15 part 4), read by the kernel's media rule
/// (`crates/kernel/src/access/media.rs`), and the four per type permissions of
/// the older `media` content type, which stay until the files move into media
/// renames the role grants that hold them.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    let mut perms = vec![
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
    ];
    perms.extend(PermissionDefinition::crud_for_type("media"));
    perms
}

#[plugin_tap]
pub fn tap_item_access(input: ItemAccessInput) -> AccessResult {
    if input.item_type != "media" {
        return AccessResult::Neutral;
    }
    // The author's own media, for a signed-in author only. The anonymous
    // visitor's id is the nil uuid, which is also the author of every media
    // item written without one (config import, the CLI), so comparing ids
    // alone granted every such draft, and its file, to anonymous visitors.
    // The explicit unpublished grant: the author's own drafts too, which a
    // plain Grant does not open (B411).
    if input.user_authenticated && input.user_id == input.author_id {
        return AccessResult::GrantUnpublished;
    }
    AccessResult::Neutral
}

#[plugin_tap]
pub fn tap_menu() -> Vec<MenuDefinition> {
    vec![
        MenuDefinition::new("/media", "Media").permission("access content"),
        MenuDefinition::new("/admin/media", "Media")
            .permission("view media content")
            .parent("/admin"),
    ]
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn item_info_returns_one_type() {
        let types = __inner_tap_item_info();
        assert_eq!(types.len(), 1);
        assert_eq!(types[0].machine_name, "media");
    }

    #[test]
    fn perm_returns_the_media_permissions_and_the_four_old_ones() {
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
                "view media content",
                "create media content",
                "edit media content",
                "delete media content",
            ]
        );
    }

    #[test]
    fn fields_has_file_required() {
        let types = __inner_tap_item_info();
        let file_field = types[0]
            .fields
            .iter()
            .find(|f| f.field_name == "field_file")
            .unwrap();
        assert!(file_field.required);
    }

    fn access_input(
        item_type: &str,
        operation: &str,
        author_id: Uuid,
        user_id: Uuid,
    ) -> ItemAccessInput {
        ItemAccessInput {
            item_id: Uuid::nil(),
            item_type: item_type.into(),
            author_id,
            operation: operation.into(),
            user_id,
            user_authenticated: true,
            user_permissions: vec![],
            stage_id: None,
            stage_machine_name: None,
            status: Some(0),
            fields: Default::default(),
        }
    }

    #[test]
    fn access_grant_for_author() {
        let author = Uuid::nil();
        let input = access_input("media", "edit", author, author);
        assert_eq!(
            __inner_tap_item_access(input),
            AccessResult::GrantUnpublished
        );
    }

    #[test]
    fn access_neutral_for_anonymous_on_media_without_an_author() {
        // Anonymous carries the nil id, the author of media written with no
        // author: that is no authorship, so the role rules decide.
        let mut input = access_input("media", "view", Uuid::nil(), Uuid::nil());
        input.user_authenticated = false;
        assert_eq!(__inner_tap_item_access(input), AccessResult::Neutral);
    }

    #[test]
    fn access_neutral_for_non_media() {
        let input = access_input("blog", "edit", Uuid::nil(), Uuid::nil());
        assert_eq!(__inner_tap_item_access(input), AccessResult::Neutral);
    }

    #[test]
    fn menu_returns_two_routes() {
        let menus = __inner_tap_menu();
        assert_eq!(menus.len(), 2);
        assert_eq!(menus[0].path, "/media");
    }
}
