//! The fields a comment type adds to a comment (BG11 part 10).
//!
//! A comment type is an item type of the kind `comment`. Every one has the
//! three fields a comment is made of ([`OWN`]): `body`, its text, and two the
//! kernel keeps, `parent` and `tombstone`. Whatever else its definition lists
//! is a field of the site's own, written, checked, shown and kept from who may
//! not see it as the fields of any item are. This module says which those are;
//! the forms and pages are `routes::comment_fields`.
//!
//! A content type names the comment type of its items' comments in
//! `settings.comment_type` ([`type_of`]), the kernel's own `comment` when it
//! says nothing. A comment is of the type its item's type named when it was
//! written, and stays of it.

use serde_json::{Map, Value, json};
use trovato_sdk::types::{ContentTypeDefinition, FieldDefinition, FieldType};

use super::comment_kind::COMMENT_TYPE;

/// The setting of a content type that names its comments' type.
pub const COMMENT_TYPE_SETTING: &str = "comment_type";

/// The fields every comment type has: the text, the comment it answers and the
/// mark of an erased one. The last two are the kernel's alone.
pub const OWN: [&str; 3] = ["body", "parent", "tombstone"];

/// Names a comment form uses for its own controls, or a comment for its own
/// values: no field of a comment type may have one.
const RESERVED: [&str; 21] = [
    "author_id",
    "body",
    "body_format",
    "changed",
    "created",
    "depth",
    "fields",
    "id",
    "item_id",
    "op",
    "parent",
    "parent_id",
    "preview",
    "replying",
    "status",
    "subject",
    "thread",
    "title",
    "tombstone",
    "type",
    "words",
];

/// The comment type `settings`, a content type's, name; the kernel's own when
/// they name none.
pub fn type_of(settings: Option<&Value>) -> &str {
    settings
        .and_then(|s| s.get(COMMENT_TYPE_SETTING))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(COMMENT_TYPE)
}

/// Why a comment type has no field of an unsupported kind ([`supports`]).
pub const UNSUPPORTED: &str =
    "A comment type cannot have a field of this kind: comments hold no files or page layouts.";

/// Why no field of a comment type may be called `name`, or `None` when it may.
pub fn name_problem(name: &str) -> Option<String> {
    RESERVED.contains(&name).then(|| {
        format!("A comment already has something named {name}. Give the field another name.")
    })
}

/// Why a comment type cannot have a field, or `None` when it can.
pub fn field_problem(name: &str, field_type: &FieldType) -> Option<String> {
    name_problem(name).or_else(|| (!supports(field_type)).then(|| UNSUPPORTED.to_string()))
}

/// Whether a comment may hold a field of `field_type`: no files yet, and no
/// layout of a page.
pub fn supports(field_type: &FieldType) -> bool {
    #[allow(deprecated)] // `File` is read, and refused, for all of 1.x.
    let refused = matches!(
        field_type,
        FieldType::File
            | FieldType::Media
            | FieldType::PageBuilder
            | FieldType::Blocks
            | FieldType::Compound { .. }
    );
    !refused
}

/// The first field `definitions`, a comment type's, may not have, in words.
pub fn definitions_problem(definitions: &[FieldDefinition]) -> Option<String> {
    definitions
        .iter()
        .filter(|f| !OWN.contains(&f.field_name.as_str()))
        .find_map(|f| {
            field_problem(&f.field_name, &f.field_type)
                .map(|problem| format!("field '{}': {problem}", f.field_name))
        })
}

/// What the database says when it refuses a field that is no `Link` under a name its
/// comment type used for links (the trigger `comment_link_names`), whichever way the
/// type was written; `None` for any other error.
pub(crate) fn used_for_links(error: &anyhow::Error) -> Option<String> {
    let refused = error.downcast_ref::<sqlx::Error>()?.as_database_error()?;
    (refused.constraint() == Some("comment_link_names")).then(|| refused.message().to_string())
}

/// Whether `field` is one the comment type adds: not one of a comment's own, not
/// one only the kernel writes, and one a comment can have.
pub fn is_extra(field: &FieldDefinition) -> bool {
    !crate::content::media::is_system_field(field)
        && !OWN.contains(&field.field_name.as_str())
        && field_problem(&field.field_name, &field.field_type).is_none()
}

/// `definition` with the fields it adds to a comment alone; `None` when it adds
/// none, which is every comment type until a site gives one a field.
pub fn extra_definition(mut definition: ContentTypeDefinition) -> Option<ContentTypeDefinition> {
    definition.fields.retain(is_extra);
    (!definition.fields.is_empty()).then_some(definition)
}

/// Whether `value` is more than what an empty form gives: neither empty nor a box left
/// unticked.
pub(crate) fn says_something(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(values) => !values.is_empty(),
        Value::Object(parts) => !parts.is_empty(),
        _ => true,
    }
}

/// What `fields`, a comment's as stored, hold beside a comment's own.
pub fn extras_of(fields: &Value) -> Map<String, Value> {
    fields
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, value)| !OWN.contains(&name.as_str()) && !value.is_null())
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// The settings a comment type is made with: the kernel's own type's, whose
/// rules let a comment do without a subject or a text, never without both.
pub fn base_settings() -> Value {
    json!({
        "has_page": false,
        "title_label": "Subject",
        "title_constraints": { "max_length": crate::models::comment::SUBJECT_MAX_CHARS },
        "rules": [{ "at_least_one": ["title", "body"] }],
        "fields": [
            { "field_name": "body", "field_type": "TextLong", "label": "Comment",
              "required": false, "cardinality": 1, "settings": {} },
            { "field_name": "parent", "field_type": { "RecordReference": COMMENT_TYPE },
              "label": "In reply to", "required": false, "cardinality": 1,
              "settings": { "system": true } },
            { "field_name": "tombstone", "field_type": "Boolean", "label": "Erased",
              "required": false, "cardinality": 1, "settings": { "system": true } },
        ],
    })
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_type_that_names_none_has_the_kernels_own() {
        for settings in [json!({}), json!({ "comment_type": "" }), json!([])] {
            assert_eq!(type_of(Some(&settings)), COMMENT_TYPE);
        }
        assert_eq!(type_of(None), COMMENT_TYPE);
        assert_eq!(
            type_of(Some(&json!({ "comment_type": "review" }))),
            "review"
        );
    }

    #[test]
    fn the_fields_of_a_new_type_are_a_comments_own() {
        let fields: Vec<FieldDefinition> =
            serde_json::from_value(base_settings()["fields"].clone()).unwrap();
        let names: Vec<&str> = fields.iter().map(|f| f.field_name.as_str()).collect();
        assert_eq!(names, OWN);
        assert!(!fields.iter().any(is_extra));
        assert_eq!(definitions_problem(&fields), None);
    }

    #[test]
    fn a_comment_holds_no_files_and_no_second_subject() {
        let text = FieldType::Text { max_length: None };
        assert_eq!(field_problem("rating", &FieldType::Integer), None);
        assert!(field_problem("subject", &text).is_some());
        assert!(field_problem("picture", &FieldType::Media).is_some());
        assert!(field_problem("layout", &FieldType::PageBuilder).is_some());
    }

    #[test]
    fn a_comments_own_values_are_not_extras() {
        let fields =
            json!({ "body": {}, "parent": "x", "tombstone": true, "rating": 4, "mood": null });
        assert_eq!(Value::Object(extras_of(&fields)), json!({ "rating": 4 }));
        assert!(extras_of(&json!(null)).is_empty());
    }
}
