//! Trovato Page Builder plugin.
//!
//! Provides visual drag-and-drop page composition using Puck as the editor
//! and Tera templates for server-side rendering. Supports 12 component types
//! covering heroes, columns, cards, CTAs, accordions, and more.

use trovato_sdk::prelude::*;

/// Register page builder permissions.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition {
        name: "use page builder".into(),
        description: "Create and edit pages using the visual drag-and-drop page builder".into(),
    }]
}

/// Register page builder menu items.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuDefinition> {
    vec![]
}

#[cfg(test)]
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
