//! A plugin's declaration of an item type, merged into the stored type
//! setting by setting (design "Everything is an item", "Editable types").
//!
//! A plugin declares its types at every boot (`tap_item_info`). The registry
//! keeps, beside each field the plugin declared, the plugin's whole last
//! declaration of it in the field's `settings.declared`, and beside the type
//! the type's own (`label`, `description`, `title_label`) and the names of
//! the fields it declared, in the type's `settings.declared`. At the next
//! boot each setting is compared on its own ([`merge_field`],
//! [`merge_type`]):
//!
//! - a setting whose stored value still equals the last declared value takes
//!   the plugin's new value: nobody changed it, so a plugin update reaches it;
//! - a setting whose stored value differs was changed by an administrator, and
//!   stays.
//!
//! A setting is a top-level key of a field definition (`label`, `required`,
//! `cardinality`, `field_type`, `personal_data`), one key of its `settings`
//! (`filterable`, `access`, `editor`, `visible_when`, `rules` and the rest),
//! or one constraint of `settings.constraints`, so an administrator's
//! `max_length` and a plugin's new `pattern` on the same field both survive.
//!
//! One setting of a field the type has is the site's alone: how much of it is
//! translated (`settings.translatable`). A plugin that declares it anew would hide
//! what translations hold, so its value is for a field the type lacks.
//!
//! The first boot after this rule arrived has no record. A value that differs
//! from the plugin's is then taken as an administrator's and kept, and the
//! caller logs it once: losing an edit is worse than a plugin update arriving
//! late. A field the plugin stops declaring stays on the type
//! ([`undeclared_fields`] names it for the plugin page).
//!
//! The record is bookkeeping: the registry reads definitions without it
//! ([`strip_field`]), config export leaves it out and config import keeps
//! the stored one ([`strip_type_settings`], [`carry_records`]).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use trovato_sdk::types::{ContentTypeDefinition, FieldDefinition};

/// The key of the record, in a field's `settings` and in a type's.
pub const KEY: &str = "declared";

/// The path of the setting that says how much of a field is translated
/// (`content::translation::Part`), which a declaration never changes on a
/// field the type has: a translation may hold a value that would not show.
const TRANSLATABLE: &str = "settings.translatable";

/// The title label a type is stored with when its plugin declares none.
pub const DEFAULT_TITLE_LABEL: &str = "Title";

/// The field keys that name a field rather than set it.
const NAME: &str = "field_name";

/// `field` as the serializer writes a [`FieldDefinition`]: a stored field
/// written by an older kernel, with a default left out, compares equal to
/// the same field declared now.
fn normalized(field: &Value) -> Value {
    serde_json::from_value::<FieldDefinition>(field.clone())
        .ok()
        .and_then(|f| serde_json::to_value(f).ok())
        .unwrap_or_else(|| field.clone())
}

/// The settings of a field definition, by path: `label`, `settings.editor`,
/// `settings.constraints.max_length`. The record and the field name are not
/// settings. What a merge compares one by one, and what a config import's
/// dry run lists one by one.
pub fn settings_of(field: &Value) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    let Some(object) = field.as_object() else {
        return out;
    };
    for (key, value) in object {
        if key == NAME {
            continue;
        }
        if key != "settings" {
            out.insert(key.clone(), value.clone());
            continue;
        }
        let Some(settings) = value.as_object() else {
            continue;
        };
        for (key, value) in settings {
            if key == KEY {
                continue;
            }
            match (key.as_str(), value.as_object()) {
                ("constraints", Some(constraints)) => {
                    for (constraint, value) in constraints {
                        out.insert(format!("settings.constraints.{constraint}"), value.clone());
                    }
                }
                _ => {
                    out.insert(format!("settings.{key}"), value.clone());
                }
            }
        }
    }
    out
}

/// Whether two field definitions say the same, whatever either records of a
/// declaration, and whatever a stored one leaves to a default.
fn same_field(one: &Value, other: &Value) -> bool {
    settings_of(&normalized(one)) == settings_of(&normalized(other))
}

/// Whether `field` is as its plugin last declared it, by the field's own record;
/// `false` for one with no record, which no plugin declared.
fn as_recorded(field: &Value) -> bool {
    field
        .get("settings")
        .and_then(|s| s.get(KEY))
        .is_some_and(|record| same_field(field, record))
}

/// The `fields` of a type's `settings`, by name; `None` when one has no name or
/// two share one, which no writer stores.
fn fields_by_name(settings: &Value) -> Option<BTreeMap<&str, &Value>> {
    let list = match settings.get("fields") {
        Some(fields) => fields.as_array()?.as_slice(),
        None => &[],
    };
    let named: Option<BTreeMap<&str, &Value>> = list
        .iter()
        .map(|f| Some((f.get(NAME)?.as_str()?, f)))
        .collect();
    named.filter(|by_name| by_name.len() == list.len())
}

/// The keys of a type's `settings` but its fields and its record.
fn other_settings(settings: &Value) -> BTreeMap<&String, &Value> {
    settings
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| *key != "fields" && *key != KEY)
        .collect()
}

/// Whether the stored `settings` of a type are the `shipped` ones and nobody's
/// edit. The fields are compared by name: a merge keeps the stored order and
/// adds a plugin's new field at the end, and leaves a field the plugin no
/// longer declares, which counts as shipped while it is as last declared.
pub fn as_shipped(settings: &Value, shipped: &Value) -> bool {
    let (Some(stored), Some(wanted)) = (fields_by_name(settings), fields_by_name(shipped)) else {
        return false;
    };
    other_settings(settings) == other_settings(shipped)
        && wanted
            .iter()
            .all(|(name, field)| stored.get(name).is_some_and(|f| same_field(f, field)))
        && stored
            .iter()
            .all(|(name, field)| wanted.contains_key(name) || as_recorded(field))
}

/// Whether a stored type is as its plugin last declared it, by the records it
/// holds alone: an unedited type of a plugin that is disabled, or was updated
/// since. `false` for a type with no record.
pub fn as_last_declared(stored: Stored<'_>) -> bool {
    let Some(record) = stored.settings.get(KEY) else {
        return false;
    };
    let says = |key: &str| record.get(key).and_then(Value::as_str);
    let Some(fields) = fields_by_name(stored.settings) else {
        return false;
    };
    let declared = record.get("fields").and_then(Value::as_array);
    Some(stored.label) == says("label")
        && stored.description == says("description")
        && stored.title_label == says("title_label").or(Some(DEFAULT_TITLE_LABEL))
        && other_settings(stored.settings).is_empty()
        && fields.values().all(|field| as_recorded(field))
        // One the plugin declares and somebody deleted is an edit.
        && declared
            .into_iter()
            .flatten()
            .all(|name| name.as_str().is_some_and(|name| fields.contains_key(name)))
}

/// The field definition `paths` describe, named `name`.
fn assemble(name: &Value, paths: &BTreeMap<String, Value>) -> Value {
    let mut field = Map::new();
    field.insert(NAME.to_string(), name.clone());
    let mut settings = Map::new();
    let mut constraints = Map::new();
    for (path, value) in paths {
        if let Some(constraint) = path.strip_prefix("settings.constraints.") {
            constraints.insert(constraint.to_string(), value.clone());
        } else if let Some(key) = path.strip_prefix("settings.") {
            settings.insert(key.to_string(), value.clone());
        } else {
            field.insert(path.clone(), value.clone());
        }
    }
    if !constraints.is_empty() {
        settings.insert("constraints".to_string(), Value::Object(constraints));
    }
    field.insert("settings".to_string(), Value::Object(settings));
    Value::Object(field)
}

/// `field` without its record.
pub fn strip_field(field: &mut Value) {
    if let Some(settings) = field.get_mut("settings").and_then(Value::as_object_mut) {
        settings.remove(KEY);
    }
}

/// A type's `settings` without any record: the type's and each field's.
pub fn strip_type_settings(settings: &mut Value) {
    let Some(object) = settings.as_object_mut() else {
        return;
    };
    object.remove(KEY);
    if let Some(fields) = object.get_mut("fields").and_then(Value::as_array_mut) {
        for field in fields {
            strip_field(field);
        }
    }
}

/// Copy the records `stored` holds into `incoming`, a type's settings about
/// to replace them (a config import): the type's own record, and each
/// field's by name. A record says what the plugin last declared, which a
/// file does not change; the file's values are compared with it at the next
/// boot like an administrator's.
pub fn carry_records(stored: &Value, incoming: &mut Value) {
    strip_type_settings(incoming);
    let Some(object) = incoming.as_object_mut() else {
        return;
    };
    if let Some(record) = stored.get(KEY) {
        object.insert(KEY.to_string(), record.clone());
    }
    let stored_fields = stored
        .get("fields")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(fields) = object.get_mut("fields").and_then(Value::as_array_mut) else {
        return;
    };
    for field in fields {
        let Some(record) = stored_fields
            .iter()
            .find(|s| s.get(NAME).is_some() && s.get(NAME) == field.get(NAME))
            .and_then(|s| s.get("settings"))
            .and_then(|s| s.get(KEY))
        else {
            continue;
        };
        if !field.get("settings").is_some_and(Value::is_object) {
            field["settings"] = json!({});
        }
        field["settings"][KEY] = record.clone();
    }
}

/// `declared` as its record: the declaration without a record of its own.
fn record_of(declared: &Value) -> Value {
    let mut record = normalized(declared);
    strip_field(&mut record);
    record
}

/// `declared`, a field the stored type lacks, as it is stored: with its
/// record.
pub fn new_field(declared: &Value) -> Value {
    let mut field = record_of(declared);
    field["settings"][KEY] = record_of(declared);
    field
}

/// The merge of one field: the field to store, and the settings kept on the
/// first boot because they differ from the declaration (to log once).
#[derive(Debug, Clone, PartialEq)]
pub struct FieldMerge {
    /// The field as it is stored, with the new record.
    pub field: Value,
    /// The settings that differ from the plugin's and were kept with no
    /// record to tell an administrator's change from a plugin update.
    pub assumed: Vec<String>,
}

/// Merge `declared`, the plugin's declaration of a field, into `stored`, the
/// field the type holds, by the rule in the module docs.
pub fn merge_field(stored: &Value, declared: &Value) -> FieldMerge {
    let record = stored.get("settings").and_then(|s| s.get(KEY)).cloned();
    let current = settings_of(&normalized(stored));
    let new = settings_of(&record_of(declared));
    let last = record.as_ref().map(|r| settings_of(&normalized(r)));
    let paths: BTreeSet<&String> = current.keys().chain(new.keys()).collect();
    let mut merged = BTreeMap::new();
    let mut assumed = Vec::new();
    for path in paths {
        let (now, then) = (current.get(path), new.get(path));
        let keep = match &last {
            _ if path == TRANSLATABLE => true,
            Some(last) => now != last.get(path),
            None => {
                let differs = now != then;
                if differs {
                    assumed.push(path.clone());
                }
                differs
            }
        };
        let value = if keep { now } else { then };
        if let Some(value) = value {
            merged.insert(path.clone(), value.clone());
        }
    }
    let name = stored
        .get(NAME)
        .cloned()
        .unwrap_or_else(|| declared.get(NAME).cloned().unwrap_or(Value::Null));
    let mut field = assemble(&name, &merged);
    field["settings"][KEY] = record_of(declared);
    FieldMerge { field, assumed }
}

/// One of a type's own settings a plugin declares: its path in the type's
/// record and the stored value.
fn type_setting(record: Option<&Value>, key: &str) -> Option<Value> {
    record.and_then(|r| r.get(key)).cloned()
}

/// The type as a merge leaves it.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeMerge {
    /// The label to store.
    pub label: String,
    /// The description to store.
    pub description: Option<String>,
    /// The title label to store.
    pub title_label: Option<String>,
    /// The fields to store, the stored order kept and new ones after.
    pub fields: Vec<Value>,
    /// The record of the type to store in its `settings.declared`.
    pub record: Value,
    /// Each setting kept on the first boot: the field (`None` for the type)
    /// and the setting.
    pub assumed: Vec<(Option<String>, String)>,
    /// The fields whose merge left a definition the kernel cannot hold:
    /// each keeps its stored definition and record, to be merged again at
    /// the next boot.
    pub refused: Vec<(String, String)>,
}

/// The stored type, as a merge reads it.
#[derive(Debug, Clone, Copy)]
pub struct Stored<'a> {
    /// The stored label.
    pub label: &'a str,
    /// The stored description.
    pub description: Option<&'a str>,
    /// The stored title label.
    pub title_label: Option<&'a str>,
    /// The stored `settings`.
    pub settings: &'a Value,
}

/// Merge `def`, a plugin's declaration, into the stored type, field by field
/// and setting by setting by the rule in the module docs.
///
/// `problem` says why a merged field cannot be held (the kernel's own check
/// of a field definition), `None` when it can.
pub fn merge_type(
    stored: Stored<'_>,
    def: &ContentTypeDefinition,
    problem: impl Fn(&FieldDefinition) -> Option<String>,
) -> TypeMerge {
    let record = stored.settings.get(KEY);
    let mut assumed = Vec::new();
    // The type's own settings, by the same rule as a field's. `unset` is what
    // a record without `key` stands for: the value the row was given when the
    // plugin declared none.
    let mut own = |key: &str,
                   now: Option<Value>,
                   then: Option<Value>,
                   unset: Option<Value>|
     -> Option<Value> {
        let keep = match record {
            Some(_) => now != type_setting(record, key).or(unset),
            None => {
                let differs = now != then;
                if differs {
                    assumed.push((None, key.to_string()));
                }
                differs
            }
        };
        if keep { now } else { then }
    };
    let label = own(
        "label",
        Some(Value::from(stored.label)),
        Some(Value::from(def.label.as_str())),
        None,
    )
    .and_then(|v| v.as_str().map(str::to_string))
    .unwrap_or_else(|| def.label.clone());
    let description = own(
        "description",
        stored.description.map(Value::from),
        Some(Value::from(def.description.as_str())),
        None,
    )
    .and_then(|v| v.as_str().map(str::to_string));
    // A declaration without a title label says nothing about it. A type
    // first declared without one was stored with the default.
    let title_label = match def.title_label.as_deref() {
        Some(declared) => own(
            "title_label",
            stored.title_label.map(Value::from),
            Some(Value::from(declared)),
            Some(Value::from(DEFAULT_TITLE_LABEL)),
        )
        .and_then(|v| v.as_str().map(str::to_string)),
        None => stored.title_label.map(str::to_string),
    };

    let declared: Vec<Value> = def
        .fields
        .iter()
        .filter_map(|f| serde_json::to_value(f).ok())
        .collect();
    let stored_fields: Vec<Value> = stored
        .settings
        .get("fields")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut fields = Vec::new();
    let mut refused = Vec::new();
    for field in &stored_fields {
        let Some(name) = field.get(NAME).and_then(Value::as_str) else {
            fields.push(field.clone());
            continue;
        };
        let Some(declaration) = declared
            .iter()
            .find(|d| d.get(NAME).and_then(Value::as_str) == Some(name))
        else {
            // Not declared (any more): left as it is.
            fields.push(field.clone());
            continue;
        };
        let merge = merge_field(field, declaration);
        let usable = serde_json::from_value::<FieldDefinition>(merge.field.clone())
            .map_err(|e| e.to_string())
            .and_then(|f| problem(&f).map_or(Ok(()), Err));
        match usable {
            Ok(()) => {
                assumed.extend(
                    merge
                        .assumed
                        .into_iter()
                        .map(|setting| (Some(name.to_string()), setting)),
                );
                fields.push(merge.field);
            }
            Err(why) => {
                refused.push((name.to_string(), why));
                fields.push(field.clone());
            }
        }
    }
    for declaration in &declared {
        let name = declaration.get(NAME);
        if !stored_fields.iter().any(|f| f.get(NAME) == name) {
            fields.push(new_field(declaration));
        }
    }

    let mut record = json!({
        "label": def.label,
        "description": def.description,
        "fields": def.fields.iter().map(|f| f.field_name.clone()).collect::<Vec<_>>(),
    });
    match def.title_label.as_deref() {
        Some(declared) => record["title_label"] = Value::from(declared),
        // Kept from the last record, so a declaration that names none leaves
        // the comparison of the last one that did.
        None => {
            if let Some(last) = type_setting(stored.settings.get(KEY), "title_label") {
                record["title_label"] = last;
            }
        }
    }
    TypeMerge {
        label,
        description,
        title_label,
        fields,
        record,
        assumed,
        refused,
    }
}

/// The settings of a new type a plugin declares: its fields, each with its
/// record, and the type's record.
pub fn new_type_settings(def: &ContentTypeDefinition) -> Value {
    let fields: Vec<Value> = def
        .fields
        .iter()
        .filter_map(|f| serde_json::to_value(f).ok())
        .map(|f| new_field(&f))
        .collect();
    let mut record = json!({
        "label": def.label,
        "description": def.description,
        "fields": def.fields.iter().map(|f| f.field_name.clone()).collect::<Vec<_>>(),
    });
    if let Some(title_label) = &def.title_label {
        record["title_label"] = Value::from(title_label.as_str());
    }
    json!({ "fields": fields, KEY: record })
}

/// The fields of a type whose `settings` are given that its plugin declared
/// once and no longer declares: each carries a record, and the type's record
/// of the last boot does not name it. Empty for a type with no record.
pub fn undeclared_fields(settings: &Value) -> Vec<String> {
    let Some(declared) = settings
        .get(KEY)
        .and_then(|r| r.get("fields"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    settings
        .get("fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|f| f.get("settings").and_then(|s| s.get(KEY)).is_some())
        .filter_map(|f| f.get(NAME).and_then(Value::as_str))
        .filter(|name| !declared.iter().any(|d| d.as_str() == Some(*name)))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(label: &str, required: bool) -> Value {
        json!({ "field_name": "body", "field_type": "TextLong", "label": label,
                "required": required, "cardinality": 1, "settings": {},
                "personal_data": false })
    }

    #[test]
    fn a_setting_nobody_changed_takes_the_new_declaration() {
        let stored = new_field(&declared("Body", false));
        let merge = merge_field(&stored, &declared("Text", true));
        assert_eq!(merge.field["label"], "Text");
        assert_eq!(merge.field["required"], true);
        assert!(merge.assumed.is_empty());
        assert_eq!(merge.field["settings"][KEY]["label"], "Text");
    }

    #[test]
    fn an_admins_change_stays_beside_a_plugin_update_of_another_setting() {
        let mut stored = new_field(&declared("Body", false));
        stored["label"] = json!("Story");
        stored["settings"]["constraints"] = json!({ "max_length": 50 });
        let mut next = declared("Body", true);
        next["settings"] = json!({ "constraints": { "min_length": 2 } });
        let merge = merge_field(&stored, &next);
        assert_eq!(merge.field["label"], "Story");
        assert_eq!(merge.field["required"], true);
        assert_eq!(
            merge.field["settings"]["constraints"],
            json!({ "max_length": 50, "min_length": 2 })
        );
    }

    /// A plugin that says anew how much of a field is translated says it for a
    /// site that gets the field, not for one whose translations may hold values
    /// that would not show; nor does it undo what the site or an upgrade set.
    #[test]
    fn how_much_is_translated_stays_the_sites() {
        for (site, last, next) in [
            (None, None, Some(false)),
            (Some(true), None, None),
            (Some(true), None, Some(false)),
            (Some(true), Some(true), Some(false)),
            (Some(true), Some(true), None),
        ] {
            let with = |mut field: Value, setting: Option<bool>| {
                if let Some(setting) = setting {
                    field["settings"]["translatable"] = json!(setting);
                }
                field
            };
            let mut stored = new_field(&with(declared("Body", false), last));
            if let Some(settings) = stored["settings"].as_object_mut() {
                settings.remove("translatable");
            }
            let stored = with(stored, site);
            let merge = merge_field(&stored, &with(declared("Text", false), next));
            let kept = merge.field["settings"].get("translatable");
            assert_eq!(
                kept,
                site.map(Value::from).as_ref(),
                "{site:?} {last:?} {next:?}"
            );
            assert_eq!(merge.field["label"], "Text", "the rest follows the plugin");
        }
        let new = new_field(
            &json!({ "field_name": "f", "label": "F", "field_type": "TextLong",
                                     "settings": { "translatable": false } }),
        );
        assert_eq!(
            new["settings"]["translatable"], false,
            "a field the type lacks"
        );
    }

    #[test]
    fn with_no_record_a_differing_setting_is_kept_and_reported() {
        let mut stored = declared("Story", false);
        stored["settings"] = json!({ "filterable": true });
        let merge = merge_field(&stored, &declared("Body", true));
        assert_eq!(merge.field["label"], "Story");
        assert_eq!(merge.field["required"], false);
        assert_eq!(merge.field["settings"]["filterable"], true);
        assert_eq!(
            merge.assumed,
            vec![
                "label".to_string(),
                "required".to_string(),
                "settings.filterable".to_string()
            ]
        );
    }

    #[test]
    fn records_are_stripped_and_carried() {
        let mut settings = json!({ "fields": [new_field(&declared("Body", false))],
                                   KEY: { "label": "T" } });
        let stored = settings.clone();
        strip_type_settings(&mut settings);
        assert!(settings.get(KEY).is_none());
        assert!(settings["fields"][0]["settings"].get(KEY).is_none());
        carry_records(&stored, &mut settings);
        assert_eq!(settings, stored);
    }

    /// A type first declared without a title label is stored with the
    /// default one. Nobody changed that, so the first title label the plugin
    /// declares later reaches the type; an administrator's own stays.
    #[test]
    fn a_title_label_declared_later_replaces_the_default_nobody_changed() {
        let def = |title_label: Option<&str>| ContentTypeDefinition {
            machine_name: "event".into(),
            label: "Event".into(),
            description: "An event".into(),
            title_label: title_label.map(str::to_string),
            fields: Vec::new(),
        };
        let settings = new_type_settings(&def(None));
        let merged = |title_label: &str| {
            merge_type(
                Stored {
                    label: "Event",
                    description: Some("An event"),
                    title_label: Some(title_label),
                    settings: &settings,
                },
                &def(Some("Headline")),
                |_| None,
            )
            .title_label
        };
        assert_eq!(merged(DEFAULT_TITLE_LABEL).as_deref(), Some("Headline"));
        assert_eq!(merged("Name").as_deref(), Some("Name"));
    }
}
