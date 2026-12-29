//! The Drupal field type to Trovato `FieldType` table.
//!
//! One function, [`map_field_type`], decides every field. A type it does not
//! know is reported, never dropped. [`TABLE`] lists the Drupal types that map,
//! for the design document and for a test that keeps the two in step.

use serde_json::{Value, json};
use trovato_sdk::types::FieldType;

use super::php::PhpValue;

/// Drupal field types that map, with the Trovato kind each becomes.
pub const TABLE: &[(&str, &str)] = &[
    ("string", "Text { max_length }"),
    ("string_long", "TextLong"),
    ("text", "TextLong"),
    ("text_long", "TextLong"),
    ("text_with_summary", "TextLong"),
    ("integer", "Integer"),
    ("float", "Float"),
    ("decimal", "Float (reported: stored as float)"),
    ("boolean", "Boolean"),
    ("email", "Email"),
    ("datetime", "Date"),
    ("timestamp", "Date"),
    (
        "entity_reference",
        "CategoryReference(vocabulary) | RecordReference(item type) | RecordReference(\"user\")",
    ),
    ("image", "File"),
    ("file", "File"),
    (
        "entity_reference_revisions",
        "Compound { allowed_types: paragraph types }",
    ),
    ("link", "Link"),
    ("list_string", "List"),
    ("list_integer", "List"),
    ("list_float", "List"),
    ("telephone", "Telephone"),
];

/// What became of one field.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// Mapped; `notes` are caveats worth listing in the report.
    Mapped {
        /// The Trovato type.
        field_type: FieldType,
        /// The field's `settings` object.
        settings: Value,
        /// `(kind, reason)` pairs for the report's notes.
        notes: Vec<(&'static str, String)>,
    },
    /// Not mapped, with the report's kind and reason.
    Unmapped {
        /// The report kind.
        kind: &'static str,
        /// The report reason.
        reason: String,
    },
}

fn mapped(field_type: FieldType) -> Outcome {
    Outcome::Mapped {
        field_type,
        settings: json!({}),
        notes: Vec::new(),
    }
}

fn unmapped(kind: &'static str, reason: String) -> Outcome {
    Outcome::Unmapped { kind, reason }
}

/// The bundle keys a reference field targets
/// (`settings.handler_settings.target_bundles`).
fn target_bundles(field_settings: &PhpValue) -> Vec<String> {
    let mut keys = field_settings
        .get("handler_settings")
        .and_then(|h| h.get("target_bundles"))
        .map(PhpValue::keys)
        .unwrap_or_default();
    keys.sort();
    keys
}

fn allowed_values(storage_settings: &PhpValue) -> Value {
    let values: Vec<Value> = storage_settings
        .get("allowed_values")
        .map(|list| {
            list.items()
                .iter()
                .filter_map(|(key, item)| match item {
                    // Drupal 8.? and later: a list of {value, label}.
                    PhpValue::Array(_) => {
                        let value = item.get("value")?;
                        let key = scalar_text(value)?;
                        let label = item
                            .get("label")
                            .and_then(scalar_text)
                            .unwrap_or_else(|| key.clone());
                        Some(json!({ "key": key, "label": label }))
                    }
                    // The older map of key to label.
                    other => {
                        let label = scalar_text(other)?;
                        Some(json!({ "key": key.as_text(), "label": label }))
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    Value::Array(values)
}

fn scalar_text(value: &PhpValue) -> Option<String> {
    match value {
        PhpValue::Str(s) => Some(s.clone()),
        PhpValue::Int(i) => Some(i.to_string()),
        PhpValue::Float(f) => Some(f.to_string()),
        PhpValue::Bool(b) => Some(i64::from(*b).to_string()),
        _ => None,
    }
}

/// Map one field.
///
/// `storage_settings` is the field storage's `settings`; `field_settings` the
/// bundle instance's.
pub fn map_field_type(
    source_type: &str,
    storage_settings: &PhpValue,
    field_settings: &PhpValue,
) -> Outcome {
    match source_type {
        "string" => {
            let max = storage_settings
                .get("max_length")
                .and_then(PhpValue::as_i64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(255);
            mapped(FieldType::Text {
                max_length: Some(max),
            })
        }
        "string_long" => mapped(FieldType::TextLong),
        "text" | "text_long" | "text_with_summary" => {
            let formats = field_settings
                .get("allowed_formats")
                .map(PhpValue::string_values)
                .unwrap_or_default();
            let mut notes = Vec::new();
            if source_type == "text_with_summary" {
                notes.push((
                    "text_summary_not_kept",
                    "the summary part of a text with summary has no Trovato field".to_string(),
                ));
            }
            Outcome::Mapped {
                field_type: FieldType::TextLong,
                // The format name is kept as written; an empty list means
                // "every format the editor may use", which is Trovato's default.
                settings: json!({ "allowed_formats": formats }),
                notes,
            }
        }
        "integer" => mapped(FieldType::Integer),
        "float" => mapped(FieldType::Float),
        "decimal" => Outcome::Mapped {
            field_type: FieldType::Float,
            settings: json!({}),
            notes: vec![(
                "decimal_as_float",
                "a decimal field is stored as float".to_string(),
            )],
        },
        "boolean" => mapped(FieldType::Boolean),
        "email" => mapped(FieldType::Email),
        "datetime" | "timestamp" => Outcome::Mapped {
            field_type: FieldType::Date,
            settings: json!({
                "datetime_type": storage_settings
                    .get("datetime_type")
                    .and_then(PhpValue::as_str)
                    .unwrap_or(if source_type == "timestamp" { "timestamp" } else { "datetime" }),
            }),
            notes: Vec::new(),
        },
        "image" | "file" => {
            let extensions = field_settings
                .get("file_extensions")
                .and_then(PhpValue::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let mut notes = Vec::new();
            if !extensions.is_empty() {
                notes.push((
                    "file_restriction_not_kept",
                    format!("the allowed file extensions ({extensions}) are not kept on the field"),
                ));
            }
            Outcome::Mapped {
                // A Drupal file field's values are file ids, not media items.
                #[allow(deprecated)]
                field_type: FieldType::File,
                settings: json!({}),
                notes,
            }
        }
        "link" => mapped(FieldType::Link),
        "telephone" => mapped(FieldType::Telephone),
        "list_string" | "list_integer" | "list_float" => Outcome::Mapped {
            field_type: FieldType::List,
            settings: json!({ "allowed_values": allowed_values(storage_settings) }),
            notes: if source_type == "list_string" {
                Vec::new()
            } else {
                vec![(
                    "list_numbers_as_keys",
                    format!("a {source_type} field's numbers become text keys of a List"),
                )]
            },
        },
        "entity_reference" => {
            let target = storage_settings
                .get("target_type")
                .and_then(PhpValue::as_str)
                .unwrap_or("");
            let bundles = target_bundles(field_settings);
            match (target, bundles.as_slice()) {
                ("taxonomy_term", [one]) => mapped(FieldType::CategoryReference(one.clone())),
                ("taxonomy_term", other) => unmapped(
                    "reference_unmapped",
                    format!(
                        "reference to terms of {} vocabularies, a category field names exactly one",
                        other.len()
                    ),
                ),
                ("node", [one]) => mapped(FieldType::RecordReference(one.clone())),
                ("node", other) => unmapped(
                    "reference_unmapped",
                    format!(
                        "reference to content of {} types, a record reference names exactly one",
                        other.len()
                    ),
                ),
                ("user", _) => Outcome::Mapped {
                    field_type: FieldType::RecordReference("user".to_string()),
                    settings: json!({}),
                    notes: vec![(
                        "user_reference_target",
                        "a reference to users targets \"user\", which is not an item type: \
                         the value is a user id once users are imported"
                            .to_string(),
                    )],
                },
                (other, _) => unmapped(
                    "reference_unmapped",
                    format!("reference to {other:?} entities waits on a Trovato equivalent"),
                ),
            }
        }
        "entity_reference_revisions" => {
            let target = storage_settings
                .get("target_type")
                .and_then(PhpValue::as_str)
                .unwrap_or("");
            let bundles = target_bundles(field_settings);
            if target == "paragraph" && !bundles.is_empty() {
                mapped(FieldType::Compound {
                    allowed_types: bundles,
                    min_items: None,
                    max_items: None,
                })
            } else {
                unmapped(
                    "reference_unmapped",
                    format!("revision reference to {target:?} without a named paragraph type list"),
                )
            }
        }
        other => unmapped("field_type_unmapped", format!("source field type {other}")),
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::drupal::php::unserialize;

    fn php(blob: &str) -> PhpValue {
        unserialize(blob.as_bytes()).unwrap()
    }

    fn empty() -> PhpValue {
        php("a:0:{}")
    }

    fn field_type(o: Outcome) -> FieldType {
        match o {
            Outcome::Mapped { field_type, .. } => field_type,
            other => panic!("not mapped: {other:?}"),
        }
    }

    #[test]
    fn every_table_row_maps_to_its_stated_target() {
        let term = php("a:1:{s:11:\"target_type\";s:13:\"taxonomy_term\";}");
        let paragraph = php("a:1:{s:11:\"target_type\";s:9:\"paragraph\";}");
        let one = php(
            "a:1:{s:16:\"handler_settings\";a:1:{s:14:\"target_bundles\";a:1:{s:4:\"tags\";s:4:\"tags\";}}}",
        );
        for (source, target) in TABLE {
            let outcome = match *source {
                "entity_reference" => map_field_type(source, &term, &one),
                "entity_reference_revisions" => map_field_type(source, &paragraph, &one),
                _ => map_field_type(source, &empty(), &empty()),
            };
            let kind = format!("{:?}", field_type(outcome));
            let variant: String = kind.chars().take_while(|c| c.is_alphanumeric()).collect();
            assert!(
                target
                    .chars()
                    .take_while(|c| c.is_alphanumeric())
                    .collect::<String>()
                    == variant
                    || target.contains(&format!("{variant}(")),
                "{source} maps to {kind} but the table says {target}"
            );
        }
        for other in ["daterange", "comment", "geofield", "path"] {
            assert!(
                matches!(
                    map_field_type(other, &empty(), &empty()),
                    Outcome::Unmapped {
                        kind: "field_type_unmapped",
                        ..
                    }
                ),
                "{other}"
            );
        }
    }

    #[test]
    fn string_keeps_max_length() {
        let s = php("a:1:{s:10:\"max_length\";i:120;}");
        assert!(matches!(
            field_type(map_field_type("string", &s, &empty())),
            FieldType::Text {
                max_length: Some(120)
            }
        ));
    }

    #[test]
    fn decimal_is_float_with_a_note() {
        match map_field_type("decimal", &empty(), &empty()) {
            Outcome::Mapped {
                field_type, notes, ..
            } => {
                assert!(matches!(field_type, FieldType::Float));
                assert_eq!(notes[0].0, "decimal_as_float");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn references() {
        let term = php("a:1:{s:11:\"target_type\";s:13:\"taxonomy_term\";}");
        let one = php(
            "a:1:{s:16:\"handler_settings\";a:1:{s:14:\"target_bundles\";a:1:{s:4:\"tags\";s:4:\"tags\";}}}",
        );
        assert!(matches!(
            field_type(map_field_type("entity_reference", &term, &one)),
            FieldType::CategoryReference(v) if v == "tags"
        ));
        assert!(matches!(
            map_field_type("entity_reference", &term, &empty()),
            Outcome::Unmapped { .. }
        ));
        let node = php("a:1:{s:11:\"target_type\";s:4:\"node\";}");
        let article = php(
            "a:1:{s:16:\"handler_settings\";a:1:{s:14:\"target_bundles\";a:1:{s:7:\"article\";s:7:\"article\";}}}",
        );
        assert!(matches!(
            field_type(map_field_type("entity_reference", &node, &article)),
            FieldType::RecordReference(v) if v == "article"
        ));
        let media = php("a:1:{s:11:\"target_type\";s:5:\"media\";}");
        assert!(matches!(
            map_field_type("entity_reference", &media, &empty()),
            Outcome::Unmapped { .. }
        ));
    }

    #[test]
    fn paragraphs_become_compound() {
        let storage = php("a:1:{s:11:\"target_type\";s:9:\"paragraph\";}");
        let field = php(
            "a:1:{s:16:\"handler_settings\";a:1:{s:14:\"target_bundles\";a:2:{s:4:\"text\";s:4:\"text\";s:5:\"image\";s:5:\"image\";}}}",
        );
        match field_type(map_field_type(
            "entity_reference_revisions",
            &storage,
            &field,
        )) {
            FieldType::Compound { allowed_types, .. } => {
                assert_eq!(allowed_types, vec!["image", "text"]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn list_values_in_both_shapes() {
        let new = php(
            "a:1:{s:14:\"allowed_values\";a:1:{i:0;a:2:{s:5:\"value\";s:1:\"a\";s:5:\"label\";s:5:\"Alpha\";}}}",
        );
        let old = php("a:1:{s:14:\"allowed_values\";a:1:{s:1:\"b\";s:4:\"Beta\";}}");
        match map_field_type("list_string", &new, &empty()) {
            Outcome::Mapped { settings, .. } => {
                assert_eq!(settings["allowed_values"][0]["label"], "Alpha");
            }
            other => panic!("{other:?}"),
        }
        match map_field_type("list_string", &old, &empty()) {
            Outcome::Mapped { settings, .. } => {
                assert_eq!(settings["allowed_values"][0]["key"], "b");
            }
            other => panic!("{other:?}"),
        }
    }
}
