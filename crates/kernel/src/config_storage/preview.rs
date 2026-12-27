//! What a config import would replace in the item types it names, before it
//! writes anything (design "Everything is an item", "Editable types").
//!
//! The file is the truth for what it names: importing an item type replaces
//! its label, description, title settings, rules and fields with the file's.
//! [`item_type_changes`] lists, for one type of an import set, each setting
//! that would change, each field that would be added or removed (with how
//! many items hold a value in a removed one) and each field setting that
//! would change, compared one by one as a plugin's declaration is
//! ([`crate::content::declared::settings_of`]). `trovato config import
//! --dry-run` prints the list; a screen that previews an import can call the
//! same function.

use std::collections::BTreeSet;

use anyhow::Result;
use serde_json::Value;
use sqlx::PgPool;

use crate::content::{declared, type_import};
use crate::models::ItemType;

/// One change an import would make to an item type.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// The type is not stored yet: the import creates it.
    NewType,
    /// A setting of the type itself (`label`, `description`,
    /// `title_label`, or a key of its `settings` such as `rules` or
    /// `title_constraints`) would change; `None` is no value.
    Setting {
        /// The setting.
        key: String,
        /// The stored value.
        from: Option<Value>,
        /// The file's value.
        to: Option<Value>,
    },
    /// The file adds a field.
    FieldAdded {
        /// The field's machine name.
        field: String,
    },
    /// The file drops a field; `holding` items hold a value in it, and an
    /// import refuses the drop unless that is 0.
    FieldRemoved {
        /// The field's machine name.
        field: String,
        /// The items holding a value in it, open stage revisions included.
        holding: i64,
    },
    /// A setting of a field would change (`label`, `required`,
    /// `settings.constraints.max_length`).
    FieldSetting {
        /// The field's machine name.
        field: String,
        /// The setting's path.
        setting: String,
        /// The stored value.
        from: Option<Value>,
        /// The file's value.
        to: Option<Value>,
    },
}

/// One change, with the type it is to.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeChange {
    /// The item type's machine name.
    pub item_type: String,
    /// What would change.
    pub change: Change,
}

/// A value as a line of the list shows it: text in quotes, anything else as
/// compact JSON, nothing as `(none)`.
fn shown(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "(none)".to_string(),
        Some(Value::String(text)) => format!("\"{text}\""),
        Some(other) => other.to_string(),
    }
}

/// A field setting's path in words: `constraint max_length`, `setting
/// editor`, `label`.
fn setting_words(path: &str) -> String {
    if let Some(constraint) = path.strip_prefix("settings.constraints.") {
        format!("constraint {constraint}")
    } else if let Some(key) = path.strip_prefix("settings.") {
        format!("setting {key}")
    } else {
        path.to_string()
    }
}

impl std::fmt::Display for TypeChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = &self.item_type;
        match &self.change {
            Change::NewType => write!(f, "{name}: new item type"),
            Change::Setting { key, from, to } => write!(
                f,
                "{name}: {key} {} becomes {}",
                shown(from.as_ref()),
                shown(to.as_ref())
            ),
            Change::FieldAdded { field } => write!(f, "{name}: field {field} added"),
            Change::FieldRemoved { field, holding: 0 } => {
                write!(f, "{name}: field {field} removed (no item holds a value)")
            }
            Change::FieldRemoved { field, holding } => write!(
                f,
                "{name}: field {field} removed, but {holding} item(s) hold a value in it, so \
                 the import refuses it"
            ),
            Change::FieldSetting {
                field,
                setting,
                from,
                to,
            } => write!(
                f,
                "{name}: field {field}, {} {} becomes {}",
                setting_words(setting),
                shown(from.as_ref()),
                shown(to.as_ref())
            ),
        }
    }
}

/// The type of the import's scope with `incoming`'s machine name: the site's
/// own on a site's host, the network's elsewhere.
async fn stored_type(pool: &PgPool, incoming: &ItemType) -> Result<Option<ItemType>> {
    match crate::tenant_scope::site_host_tenant() {
        Some(site) => ItemType::find_own(pool, site, &incoming.type_name).await,
        None => ItemType::find_network(pool, &incoming.type_name).await,
    }
}

/// The fields of a type's `settings`, by machine name, in order.
fn fields_by_name(settings: &Value) -> Vec<(String, Value)> {
    settings
        .get("fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|f| {
            f.get("field_name")
                .and_then(Value::as_str)
                .map(|name| (name.to_string(), f.clone()))
        })
        .collect()
}

/// Every change importing `incoming` would make to the stored type of its
/// machine name, in the order of the type's own settings, then its fields.
/// Reads only. The record of a plugin's last declaration is never compared.
///
/// # Errors
///
/// When the stored type or a count of values cannot be read.
pub async fn item_type_changes(pool: &PgPool, incoming: &ItemType) -> Result<Vec<TypeChange>> {
    let change = |change: Change| TypeChange {
        item_type: incoming.type_name.clone(),
        change,
    };
    let Some(mut stored) = stored_type(pool, incoming).await? else {
        return Ok(vec![change(Change::NewType)]);
    };
    declared::strip_type_settings(&mut stored.settings);
    let mut file = incoming.settings.clone();
    declared::strip_type_settings(&mut file);
    let mut changes = Vec::new();

    for (key, from, to) in [
        (
            "label",
            Some(Value::from(stored.label.as_str())),
            Some(Value::from(incoming.label.as_str())),
        ),
        (
            "description",
            stored.description.as_deref().map(Value::from),
            incoming.description.as_deref().map(Value::from),
        ),
        (
            "title_label",
            stored.title_label.as_deref().map(Value::from),
            incoming.title_label.as_deref().map(Value::from),
        ),
    ] {
        if from != to {
            changes.push(change(Change::Setting {
                key: key.to_string(),
                from,
                to,
            }));
        }
    }
    let keys: BTreeSet<&String> = stored
        .settings
        .as_object()
        .into_iter()
        .chain(file.as_object())
        .flat_map(|o| o.keys())
        .filter(|k| k.as_str() != "fields")
        .collect();
    for key in keys {
        let (from, to) = (stored.settings.get(key), file.get(key));
        if from != to {
            changes.push(change(Change::Setting {
                key: key.clone(),
                from: from.cloned(),
                to: to.cloned(),
            }));
        }
    }

    let before = fields_by_name(&stored.settings);
    let after = fields_by_name(&file);
    let site = crate::tenant_scope::site_host_tenant();
    for (name, field) in &before {
        match after.iter().find(|(n, _)| n == name) {
            None => {
                let holding =
                    type_import::count_holding(pool, site, &incoming.type_name, name).await?;
                changes.push(change(Change::FieldRemoved {
                    field: name.clone(),
                    holding,
                }));
            }
            Some((_, new)) => {
                let (from, to) = (declared::settings_of(field), declared::settings_of(new));
                let paths: BTreeSet<&String> = from.keys().chain(to.keys()).collect();
                for path in paths {
                    if from.get(path) != to.get(path) {
                        changes.push(change(Change::FieldSetting {
                            field: name.clone(),
                            setting: path.clone(),
                            from: from.get(path).cloned(),
                            to: to.get(path).cloned(),
                        }));
                    }
                }
            }
        }
    }
    for (name, _) in &after {
        if !before.iter().any(|(n, _)| n == name) {
            changes.push(change(Change::FieldAdded {
                field: name.clone(),
            }));
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_change_reads_as_one_line() {
        let line = |change| {
            TypeChange {
                item_type: "event".to_string(),
                change,
            }
            .to_string()
        };
        assert_eq!(
            line(Change::Setting {
                key: "label".into(),
                from: Some(json!("Event")),
                to: Some(json!("Meetup")),
            }),
            "event: label \"Event\" becomes \"Meetup\""
        );
        assert_eq!(
            line(Change::FieldSetting {
                field: "venue".into(),
                setting: "settings.constraints.max_length".into(),
                from: Some(json!(5)),
                to: None,
            }),
            "event: field venue, constraint max_length 5 becomes (none)"
        );
        assert_eq!(
            line(Change::FieldRemoved {
                field: "venue".into(),
                holding: 0
            }),
            "event: field venue removed (no item holds a value)"
        );
    }
}
