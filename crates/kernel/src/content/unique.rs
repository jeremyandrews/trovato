//! Unique fields: which fields of a type are unique, and the key each of
//! their values is claimed by in `item_unique`.
//!
//! A field is unique when its definition's `settings.constraints.unique` is
//! `true`, or, for a `Text` field, `{"case_insensitive": true}`. Only six
//! kinds of field take it ([`takes_unique`]): `Text`, `Email`, `Integer`,
//! `Link`, `Telephone` and `Date`.
//!
//! A value's key ([`UniqueField::value_key`]) is its normalized form: trimmed, Unicode
//! NFC, lower cased (and in NFC again) for an `Email` (and for a `Text` whose `unique` says
//! `case_insensitive`), the whole number of an `Integer`, the date of a
//! `Date`, the URI of a `Link` and the E.164 form of a `Telephone`'s entered
//! text ([`crate::content::field_value::telephone_e164`]; the text itself
//! when it has none). The stored key is `v:` and that form when
//! it is at most [`MAX_PLAIN_KEY_BYTES`] bytes, otherwise `h:` and the
//! SHA-256 hex of it: the prefixes are disjoint, so a short value that reads
//! like a digest never equals a long value's key.
//!
//! The claims themselves are written by
//! [`crate::content::item_write::apply_row_effects`].

use std::collections::BTreeSet;

use serde_json::Value;
use sha2::{Digest, Sha256};
use trovato_sdk::types::{FieldDefinition, FieldType};
use unicode_normalization::UnicodeNormalization;

use crate::content::field_value::form_values;

/// The refusal code of a value another item of the type already holds.
pub const UNIQUE: &str = "unique";

/// The longest normalized value stored as itself (`v:`); a longer one is
/// stored as its digest (`h:`).
pub const MAX_PLAIN_KEY_BYTES: usize = 256;

/// The message for a value another item of the type already holds.
pub fn unique_message(label: &str) -> String {
    format!("{label}: another item already holds this value.")
}

/// Whether a field of `field_type` may be unique.
pub fn takes_unique(field_type: &FieldType) -> bool {
    matches!(
        field_type,
        FieldType::Text { .. }
            | FieldType::Email
            | FieldType::Integer
            | FieldType::Link
            | FieldType::Telephone
            | FieldType::Date
    )
}

/// What is wrong with a field's declared `unique`, or `None` when it is
/// usable: `true`, `false`, or for a `Text` field `{"case_insensitive": bool}`,
/// on a field of a kind that takes it.
pub fn setting_problem(field_type: &FieldType, value: &Value) -> Option<String> {
    let shape_ok = match value {
        Value::Bool(_) => true,
        Value::Object(obj) => {
            matches!(field_type, FieldType::Text { .. })
                && obj.keys().all(|k| k == "case_insensitive")
                && obj.get("case_insensitive").is_none_or(Value::is_boolean)
        }
        _ => false,
    };
    if !shape_ok {
        return Some(
            "'unique' must be true or false, or for a Text field {\"case_insensitive\": true}"
                .to_string(),
        );
    }
    if is_on(value) && !takes_unique(field_type) {
        return Some("'unique' does not apply to this field type".to_string());
    }
    None
}

/// Whether a declared `unique` value turns it on: `true` or an object.
fn is_on(value: &Value) -> bool {
    matches!(value, Value::Bool(true) | Value::Object(_))
}

/// Whether a field's `settings` declare it unique.
pub(crate) fn is_declared(settings: &Value) -> bool {
    settings
        .get("constraints")
        .and_then(|constraints| constraints.get("unique"))
        .is_some_and(is_on)
}

/// One unique field of a type, as its values are keyed.
#[derive(Debug, Clone)]
pub struct UniqueField<'a> {
    /// The field's machine name.
    pub name: &'a str,
    /// The field's label, for the refusal.
    pub label: &'a str,
    /// The field's kind.
    pub field_type: &'a FieldType,
    /// Whether a `Text` field's values are compared lower cased.
    pub case_insensitive: bool,
}

impl<'a> UniqueField<'a> {
    /// `field` as a unique field, or `None` when it is not one (no `unique`,
    /// `unique: false`, or a kind that does not take it, which the type save
    /// refuses and a stored one is read without).
    pub fn of(field: &'a FieldDefinition) -> Option<Self> {
        let declared = field.settings.get("constraints")?.get("unique")?;
        if !is_on(declared) || !takes_unique(&field.field_type) {
            return None;
        }
        let case_insensitive = matches!(field.field_type, FieldType::Text { .. })
            && declared.get("case_insensitive") == Some(&Value::Bool(true));
        Some(Self {
            name: &field.field_name,
            label: &field.label,
            field_type: &field.field_type,
            case_insensitive,
        })
    }

    /// The key `value` (one value of the field) is claimed by, or `None`
    /// when it holds nothing to claim (empty, or not of the field's shape,
    /// which the write check refuses on its own).
    pub fn value_key(&self, value: &Value) -> Option<String> {
        let normalized = normalized(self.field_type, self.case_insensitive, value)?;
        Some(stored_key(&normalized))
    }
}

/// The unique fields among `definitions`, in their order.
pub fn unique_fields(definitions: &[FieldDefinition]) -> Vec<UniqueField<'_>> {
    definitions.iter().filter_map(UniqueField::of).collect()
}

/// The `(field, key)` pairs `fields` (an item's field map) holds for
/// `unique`: one per distinct value of each unique field.
pub fn keys_of(unique: &[UniqueField<'_>], fields: &Value) -> BTreeSet<(String, String)> {
    let mut keys = BTreeSet::new();
    for field in unique {
        for value in form_values(fields.get(field.name)) {
            if let Some(key) = field.value_key(value) {
                keys.insert((field.name.to_string(), key));
            }
        }
    }
    keys
}

/// The key of a normalized value: `v:` and the value, or `h:` and its
/// SHA-256 hex when it is longer than [`MAX_PLAIN_KEY_BYTES`].
pub fn stored_key(normalized: &str) -> String {
    if normalized.len() <= MAX_PLAIN_KEY_BYTES {
        format!("v:{normalized}")
    } else {
        format!("h:{}", hex::encode(Sha256::digest(normalized.as_bytes())))
    }
}

/// Trimmed and in Unicode NFC.
fn text_form(text: &str) -> String {
    text.trim().nfc().collect()
}

/// Lower cased and in Unicode NFC again: lower casing can leave a
/// decomposed sequence (`J` and a combining caron lower case to `j` and the
/// caron, where `ǰ` is one code point).
fn lower_form(text: &str) -> String {
    text.to_lowercase().nfc().collect()
}

/// The normalized form of one value of a field of `field_type`, or `None`
/// when it holds nothing.
fn normalized(field_type: &FieldType, case_insensitive: bool, value: &Value) -> Option<String> {
    // No address starts so (`field_value::is_valid_link_uri`).
    if matches!(field_type, FieldType::Link)
        && let Some(id) = crate::content::field_value::link_target(value)
    {
        return Some(format!("item:{id}"));
    }
    let inner = match field_type {
        FieldType::Link => value.get("uri")?,
        _ => value.get("value").unwrap_or(value),
    };
    let form = match field_type {
        FieldType::Integer => crate::content::constraints::integer_of(value)?.to_string(),
        FieldType::Date => crate::content::constraints::date_of(value)?
            .format("%Y-%m-%d")
            .to_string(),
        // From the entered text, whatever `e164` the value carries: a writer
        // that stores a value as given (config import) has none, and the
        // write check refuses one that disagrees with the text.
        FieldType::Telephone => {
            let entered = inner.as_str()?;
            crate::content::field_value::telephone_e164(entered)
                .unwrap_or_else(|| text_form(entered))
        }
        FieldType::Email => lower_form(&text_form(inner.as_str()?)),
        FieldType::Text { .. } => {
            let text = match inner {
                Value::String(s) => text_form(s),
                Value::Number(n) => n.to_string(),
                _ => return None,
            };
            if case_insensitive {
                lower_form(&text)
            } else {
                text
            }
        }
        FieldType::Link => text_form(inner.as_str()?),
        _ => return None,
    };
    (!form.is_empty()).then_some(form)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn field(field_type: FieldType, unique: Value) -> FieldDefinition {
        let mut f = FieldDefinition::new("f", field_type).label("F");
        f.settings = json!({ "constraints": { "unique": unique } });
        f
    }

    fn key(field_type: FieldType, unique: Value, value: Value) -> Option<String> {
        let f = field(field_type, unique);
        UniqueField::of(&f).unwrap().value_key(&value)
    }

    fn text() -> FieldType {
        FieldType::Text { max_length: None }
    }

    #[test]
    fn a_value_is_trimmed_and_nfc() {
        // "é" as one code point and as "e" with a combining accent.
        let composed = key(text(), json!(true), json!(" caf\u{e9} "));
        let decomposed = key(text(), json!(true), json!("cafe\u{301}"));
        assert_eq!(composed.as_deref(), Some("v:caf\u{e9}"));
        assert_eq!(composed, decomposed);
    }

    #[test]
    fn email_is_lower_cased_and_text_only_when_asked() {
        assert_eq!(
            key(FieldType::Email, json!(true), json!("A@Example.COM")).as_deref(),
            Some("v:a@example.com")
        );
        assert_eq!(
            key(text(), json!(true), json!("Abc")).as_deref(),
            Some("v:Abc")
        );
        assert_eq!(
            key(text(), json!({ "case_insensitive": true }), json!("Abc")).as_deref(),
            Some("v:abc")
        );
    }

    #[test]
    fn numbers_dates_links_and_telephones_take_their_canonical_form() {
        assert_eq!(
            key(FieldType::Integer, json!(true), json!("007")),
            key(FieldType::Integer, json!(true), json!(7))
        );
        assert_eq!(
            key(FieldType::Date, json!(true), json!("2026-03-01T10:00:00Z")).as_deref(),
            Some("v:2026-03-01")
        );
        assert_eq!(
            key(
                FieldType::Link,
                json!(true),
                json!({ "uri": " https://example.org/a ", "title": "A" })
            )
            .as_deref(),
            Some("v:https://example.org/a")
        );
        assert_eq!(
            key(
                FieldType::Telephone,
                json!(true),
                json!({ "value": "+41 44 668 18 00", "e164": "+41446681800" })
            )
            .as_deref(),
            Some("v:+41446681800")
        );
        assert_eq!(
            key(FieldType::Telephone, json!(true), json!("044 668 18 00")).as_deref(),
            Some("v:044 668 18 00")
        );
    }

    #[test]
    fn a_telephone_stored_without_its_e164_has_the_key_of_one_stored_with_it() {
        let canonical = key(
            FieldType::Telephone,
            json!(true),
            json!({ "value": "+41 44 668 18 00", "e164": "+41446681800" }),
        );
        assert_eq!(
            key(FieldType::Telephone, json!(true), json!("+41 44 668 18 00")),
            canonical
        );
        assert_eq!(
            key(
                FieldType::Telephone,
                json!(true),
                json!({ "value": "0041 44 668 18 00" })
            ),
            canonical
        );
    }

    #[test]
    fn a_lower_cased_value_is_nfc_again() {
        // `J` and a combining caron has no composed form; lower cased it is
        // `j` and the caron, which composes to `ǰ`.
        let ci = json!({ "case_insensitive": true });
        assert_eq!(
            key(text(), ci.clone(), json!("J\u{30C}")),
            key(text(), ci, json!("\u{1F0}"))
        );
        assert_eq!(
            key(FieldType::Email, json!(true), json!("J\u{30C}@example.com")),
            key(FieldType::Email, json!(true), json!("\u{1F0}@example.com"))
        );
    }

    #[test]
    fn a_long_value_is_keyed_by_its_digest_and_the_prefixes_never_meet() {
        let long = "x".repeat(MAX_PLAIN_KEY_BYTES + 1);
        let digest = hex::encode(Sha256::digest(long.as_bytes()));
        assert_eq!(stored_key(&long), format!("h:{digest}"));
        let exact = "y".repeat(MAX_PLAIN_KEY_BYTES);
        assert_eq!(stored_key(&exact), format!("v:{exact}"));
        // A short value spelled like the long one's key is its own value.
        let lookalike = format!("h:{digest}");
        assert_ne!(stored_key(&lookalike), stored_key(&long));
    }

    #[test]
    fn nothing_is_claimed_for_an_empty_value() {
        assert_eq!(key(text(), json!(true), json!("  ")), None);
        assert_eq!(key(FieldType::Email, json!(true), json!(null)), None);
        assert_eq!(
            key(FieldType::Link, json!(true), json!({ "uri": "" })),
            None
        );
    }

    #[test]
    fn a_repeated_value_is_one_key() {
        let f = field(text(), json!(true));
        let unique = unique_fields(std::slice::from_ref(&f));
        let keys = keys_of(&unique, &json!({ "f": ["a", "b", " a"] }));
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn which_fields_are_unique() {
        assert!(UniqueField::of(&field(text(), json!(false))).is_none());
        assert!(UniqueField::of(&field(FieldType::TextLong, json!(true))).is_none());
        assert!(UniqueField::of(&FieldDefinition::new("f", text())).is_none());
        assert!(UniqueField::of(&field(FieldType::Email, json!(true))).is_some());
    }

    #[test]
    fn the_setting_is_checked() {
        assert!(setting_problem(&text(), &json!(true)).is_none());
        assert!(setting_problem(&text(), &json!({ "case_insensitive": true })).is_none());
        assert!(setting_problem(&FieldType::Email, &json!({ "case_insensitive": true })).is_some());
        assert!(setting_problem(&FieldType::TextLong, &json!(true)).is_some());
        assert!(setting_problem(&FieldType::TextLong, &json!(false)).is_none());
        assert!(setting_problem(&text(), &json!("yes")).is_some());
        assert!(setting_problem(&text(), &json!({ "other": 1 })).is_some());
    }
}
