//! The `Media` field (BG15 part 10): its values and its two settings.
//!
//! A value is a media item's id, or a list of them when the field's
//! cardinality is not 1, exactly as a `RecordReference`
//! ([`trovato_sdk::types::FieldType::Media`]). The settings are `media_types`,
//! the media types the field takes (none for every type), and `image_style`,
//! the image style its images are drawn through.
//!
//! What a write may name is judged with the items its links name
//! ([`crate::content::field_values::link_targets`]) and, for the writer's own
//! view of them, by `ItemService`. The uses go to the item reference index as
//! a reference's do ([`crate::content::references`]). A page reads all its
//! media at once ([`crate::content::media_load`]).

use serde_json::Value;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

/// The setting naming the media types a field takes.
pub const MEDIA_TYPES_SETTING: &str = "media_types";
/// The setting naming the image style a field's images are drawn through.
pub const IMAGE_STYLE_SETTING: &str = "image_style";

/// Whether `field` is a `Media` field.
pub fn is_media_field(field: &FieldDefinition) -> bool {
    matches!(field.field_type, FieldType::Media)
}

/// The media items the stored `value` names, in order, each once.
pub fn ids(value: Option<&Value>) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for id in crate::content::file_refs::uuid_values(value) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// The media items every `Media` field of `fields` names.
pub fn ids_in<'a>(
    fields: &'a Value,
    definitions: &'a [FieldDefinition],
) -> impl Iterator<Item = Uuid> + 'a {
    definitions
        .iter()
        .filter(|d| is_media_field(d))
        .flat_map(|d| ids(fields.get(&d.field_name)))
}

/// The media types `field` takes, by machine name; none for every type.
pub fn allowed_types(field: &FieldDefinition) -> Vec<String> {
    field
        .settings
        .get(MEDIA_TYPES_SETTING)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// The image style `field`'s images are drawn through, when it names one.
pub fn image_style(field: &FieldDefinition) -> Option<&str> {
    field
        .settings
        .get(IMAGE_STYLE_SETTING)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|style| !style.is_empty())
}

/// Why the settings of the `Media` field `field` cannot be used, or `None`.
/// A list of types that is not one would read as "every type".
pub fn settings_problem(field: &FieldDefinition) -> Option<String> {
    if !is_media_field(field) {
        return None;
    }
    let absent_or = |name: &str, ok: fn(&Value) -> bool| {
        field
            .settings
            .get(name)
            .is_none_or(|v| v.is_null() || ok(v))
    };
    if !absent_or(MEDIA_TYPES_SETTING, |v| {
        v.as_array()
            .is_some_and(|types| types.iter().all(Value::is_string))
    }) {
        return Some(format!(
            "its {MEDIA_TYPES_SETTING} setting must be a list of media type names."
        ));
    }
    (!absent_or(IMAGE_STYLE_SETTING, Value::is_string))
        .then(|| format!("its {IMAGE_STYLE_SETTING} setting must be the name of an image style."))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn field(settings: Value) -> FieldDefinition {
        let mut field = FieldDefinition::new("m", FieldType::Media).label("Media");
        field.settings = settings;
        field
    }

    #[test]
    fn a_value_names_each_media_item_once_in_order() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        assert_eq!(ids(Some(&json!([b, a, b, "x", 3]))), [b, a]);
        assert_eq!(ids(Some(&json!(a.to_string()))), [a]);
        assert!(ids(Some(&Value::Null)).is_empty());
        assert!(ids(None).is_empty());
    }

    #[test]
    fn settings_are_read_and_a_wrong_shape_is_refused() {
        let good = field(json!({ "media_types": ["image"], "image_style": " w400 " }));
        assert_eq!(allowed_types(&good), ["image"]);
        assert_eq!(image_style(&good), Some("w400"));
        assert_eq!(settings_problem(&good), None);
        assert_eq!(settings_problem(&field(json!({}))), None);
        assert!(allowed_types(&field(json!({}))).is_empty());
        for bad in [
            json!({ "media_types": "image" }),
            json!({ "media_types": [1] }),
            json!({ "image_style": ["w400"] }),
        ] {
            assert!(settings_problem(&field(bad.clone())).is_some(), "{bad}");
        }
    }
}
