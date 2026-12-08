//! Trovato Page Builder plugin.
//!
//! Provides visual drag-and-drop page composition using Puck as the editor
//! and Tera templates for server-side rendering. Supports 12 component types
//! covering heroes, columns, cards, CTAs, accordions, and more.

use trovato_sdk::prelude::*;

/// A landing page composed with the visual editor.
#[plugin_tap]
pub fn tap_item_info() -> Vec<ContentTypeDefinition> {
    vec![ContentTypeDefinition {
        machine_name: "landing_page".into(),
        label: "Landing page".into(),
        description: "A page you compose from sections with the page builder.".into(),
        title_label: None,
        fields: vec![
            FieldDefinition::new("layout", FieldType::PageBuilder)
                .label("Page layout")
                .required(),
        ],
    }]
}

/// The Landing page type's permissions, in the names the kernel's access
/// rules read: `create <type> content`, and `edit`/`delete` with `own` or
/// `any` and the type. `use page builder` is the kernel's own permission,
/// enforced whether or not this plugin is enabled.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![
        PermissionDefinition::new("create landing_page content", "Create Landing pages"),
        PermissionDefinition::new("edit own landing_page", "Edit own Landing pages"),
        PermissionDefinition::new("edit any landing_page", "Edit any Landing page"),
        PermissionDefinition::new("delete own landing_page", "Delete own Landing pages"),
        PermissionDefinition::new("delete any landing_page", "Delete any Landing page"),
    ]
}

/// Register page builder menu items.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuDefinition> {
    vec![]
}

#[cfg(test)]
// Tests fail immediately when the declared type is absent.
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn enabled_by_default_with_a_required_landing_page_layout() {
        assert!(
            !include_str!("../trovato_page_builder.info.toml").contains("default_enabled = false")
        );
        let types = __inner_tap_item_info();
        let landing = types
            .iter()
            .find(|ty| ty.machine_name == "landing_page")
            .expect("Landing page");
        assert_eq!(landing.fields.len(), 1);
        let layout = &landing.fields[0];
        assert_eq!(layout.field_name, "layout");
        assert!(layout.required);
        assert!(matches!(layout.field_type, FieldType::PageBuilder));
    }
}
