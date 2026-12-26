//! The worked example of a plugin that adds to the display layer as data.
//!
//! Everything this plugin adds to how pages look is in files, not code:
//! `spreads/ribbon.spread.toml` (a spread), `looks/initials.look.toml` (a
//! look), `lenses/display_example_person.card.toml` (the `card` lens preset
//! for the type below) and `lens_layouts/badge.toml` (a lens layout), with
//! their templates under `templates/` and their stylesheets and the
//! spread's module under `static/`. The kernel reads and checks them at
//! startup and draws them with no call into this module. This module only
//! declares the item type the lens preset is for, since a plugin presets
//! lenses only for its own item types. See `README.md`.

use trovato_sdk::prelude::*;

/// The item type the lens preset is for.
pub const PERSON_TYPE: &str = "display_example_person";

/// Declare the person type: a title (the name) and a role.
#[plugin_tap]
pub fn tap_item_info() -> Vec<ContentTypeDefinition> {
    vec![ContentTypeDefinition {
        machine_name: PERSON_TYPE.into(),
        label: "Person (display example)".into(),
        description: "A person, drawn as a card with their initials".into(),
        title_label: Some("Name".into()),
        fields: vec![
            FieldDefinition::new(
                "field_role",
                FieldType::Text {
                    max_length: Some(120),
                },
            )
            .label("Role"),
        ],
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declares_the_person_type() {
        let types = __inner_tap_item_info();
        assert_eq!(types.len(), 1);
        assert_eq!(types[0].machine_name, PERSON_TYPE);
        assert_eq!(types[0].fields[0].field_name, "field_role");
    }
}
