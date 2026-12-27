//! Blog plugin for Trovato.
//!
//! Provides a "blog" content type with body and tags fields.
//! Demonstrates the SDK's `#[plugin_tap]` proc macro for tap registration.

use trovato_sdk::prelude::*;

/// Content type definitions for blog posts.
///
/// Called during plugin initialization to register content types.
#[plugin_tap]
pub fn tap_item_info() -> Vec<ContentTypeDefinition> {
    vec![ContentTypeDefinition {
        machine_name: "blog".into(),
        label: "Blog Post".into(),
        description: "A blog entry with body and tags".into(),
        title_label: None,
        fields: vec![
            FieldDefinition {
                settings: serde_json::json!({ "editor": "rich_text" }),
                ..FieldDefinition::new("field_body", FieldType::TextLong)
                    .required()
                    .label("Body")
            },
            FieldDefinition::new(
                "field_tags",
                FieldType::RecordReference("category_term".into()),
            )
            .cardinality(-1)
            .label("Tags"),
        ],
    }]
}

/// Permissions provided by the blog plugin.
///
/// Uses standard CRUD permissions matching the kernel fallback format.
/// "edit blog content" / "delete blog content" serve as "edit any" / "delete any"
/// permissions. Author access ("own" semantics) is handled by `tap_item_access`
/// below, which grants access to the signed in author.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    PermissionDefinition::crud_for_type("blog")
}

/// A signed in author can view, edit and delete their own blog posts,
/// drafts included: the explicit unpublished grant, since a plain `Grant`
/// does not open an unpublished item (B411). An anonymous visitor and a post
/// without an author both carry the nil UUID. Everyone else falls through to
/// the kernel permission checks.
#[plugin_tap]
pub fn tap_item_access(input: ItemAccessInput) -> AccessResult {
    if input.item_type != "blog" {
        return AccessResult::Neutral;
    }

    if input.user_authenticated && input.user_id == input.author_id {
        return AccessResult::GrantUnpublished;
    }

    AccessResult::Neutral
}

/// Menu routes provided by the blog plugin.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuDefinition> {
    vec![
        MenuDefinition::new("/blog", "Blog").permission("access content"),
        MenuDefinition::new("/blog/:slug", "Post").permission("access content"),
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
        assert_eq!(types[0].machine_name, "blog");
    }

    #[test]
    fn perm_returns_four_permissions() {
        let perms = __inner_tap_perm();
        assert_eq!(perms.len(), 4); // 4 per type × 1 type (view/create/edit/delete)
    }

    #[test]
    fn perm_format_matches_kernel_fallback() {
        let perms = __inner_tap_perm();
        for perm in &perms {
            assert!(
                perm.name.ends_with(" blog content"),
                "permission '{}' must end with 'blog content'",
                perm.name
            );
        }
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
    fn access_neutral_for_non_blog() {
        let input = access_input("page", "edit", Uuid::nil(), Uuid::nil());
        assert_eq!(__inner_tap_item_access(input), AccessResult::Neutral);
    }

    #[test]
    fn access_grant_for_author() {
        let author = Uuid::nil();
        let input = access_input("blog", "edit", author, author);
        assert_eq!(
            __inner_tap_item_access(input),
            AccessResult::GrantUnpublished
        );
    }

    #[test]
    fn access_neutral_for_anonymous_on_blog_without_an_author() {
        for operation in ["view", "edit", "delete"] {
            let mut input = access_input("blog", operation, Uuid::nil(), Uuid::nil());
            input.user_authenticated = false;
            assert_eq!(
                __inner_tap_item_access(input),
                AccessResult::Neutral,
                "{operation}"
            );
        }
    }

    #[test]
    fn access_neutral_for_non_author() {
        let input = access_input("blog", "edit", Uuid::from_u128(1), Uuid::from_u128(2));
        assert_eq!(__inner_tap_item_access(input), AccessResult::Neutral);
    }

    #[test]
    fn access_grant_for_author_view() {
        let author = Uuid::nil();
        let input = access_input("blog", "view", author, author);
        assert_eq!(
            __inner_tap_item_access(input),
            AccessResult::GrantUnpublished
        );
    }

    #[test]
    fn access_grant_for_author_delete() {
        let author = Uuid::nil();
        let input = access_input("blog", "delete", author, author);
        assert_eq!(
            __inner_tap_item_access(input),
            AccessResult::GrantUnpublished
        );
    }

    #[test]
    fn menu_returns_two_routes() {
        let menus = __inner_tap_menu();
        assert_eq!(menus.len(), 2);
        assert_eq!(menus[0].path, "/blog");
    }
}
