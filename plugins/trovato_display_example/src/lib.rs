//! The worked example of a plugin that adds to the display layer as data.
//!
//! Everything this plugin adds to how pages look is in files, not code:
//! `spreads/ribbon.spread.toml` (a spread), `looks/initials.look.toml` (a
//! look), `lenses/display_example_person.card.toml` (the `card` lens preset
//! for the type below) and `lens_layouts/badge.toml` (a lens layout), with
//! their templates under `templates/` and their stylesheets and the
//! spread's module under `static/`. The kernel reads and checks them at
//! startup and draws them with no call into this module. This module declares
//! the item type the lens preset is for, since a plugin presets lenses only
//! for its own item types, and draws the one thing here that is code: the live
//! page builder block `components/recent-people.component.toml` declares. See
//! `README.md`.

use serde_json::json;
use trovato_sdk::escape_html;
use trovato_sdk::host::query_items;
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

/// Draw every `RecentPeople` block of a page. The people are read once,
/// however many blocks show them, and only those the viewer may see.
#[plugin_tap]
pub fn tap_component(request: LiveBlockRequest) -> LiveBlockAnswer {
    let people =
        query_items(&json!({"type": PERSON_TYPE, "status": 1, "limit": 10})).unwrap_or_default();
    let mut answer = LiveBlockAnswer::new();
    for block in &request.blocks {
        let count = block.fields.get("count").and_then(|n| n.as_u64());
        let rows: String = people
            .iter()
            .take(count.unwrap_or(3) as usize)
            .map(|person| {
                format!(
                    r#"<li><a href="/item/{}">{}</a></li>"#,
                    person.id,
                    escape_html(&person.title)
                )
            })
            .collect();
        answer.draw(
            &block.key,
            LiveBlockOutput::html(format!(
                "<h2>{}</h2><ul>{rows}</ul>",
                escape_html(block.text("heading"))
            )),
        );
    }
    answer
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // a test fails by panicking
mod tests {
    use super::*;

    #[test]
    fn every_block_is_answered_by_its_key() {
        let request = serde_json::from_value(json!({"path": "/", "blocks": [
            {"key": "a", "component": "RecentPeople", "fields": {"heading": "<New>"}},
            {"key": "b", "component": "RecentPeople", "fields": {}},
        ]}))
        .unwrap();
        let answer = __inner_tap_component(request);
        assert_eq!(answer.blocks.len(), 2);
        assert!(answer.blocks["a"].body.contains("&lt;New&gt;"));
    }

    #[test]
    fn declares_the_person_type() {
        let types = __inner_tap_item_info();
        assert_eq!(types.len(), 1);
        assert_eq!(types[0].machine_name, PERSON_TYPE);
        assert_eq!(types[0].fields[0].field_name, "field_role");
    }
}
