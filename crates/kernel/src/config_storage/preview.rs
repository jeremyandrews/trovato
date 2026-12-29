//! What a config import would replace in the item types it names, before it
//! writes anything (design "Everything is an item", "Editable types").
//!
//! The file is the truth for what it names: importing an item type replaces
//! its label, description, title settings, kind, rules and fields with the
//! file's. [`item_type_changes`] lists, for one type of an import set, each
//! setting that would change, a new order of the fields, each field that
//! would be added or removed (with how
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
    /// The fields both the stored type and the file hold would be in a
    /// new order (the order the item form shows them in).
    FieldOrder {
        /// Their stored order.
        from: Vec<String>,
        /// The file's order.
        to: Vec<String>,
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
            Change::FieldOrder { from, to } => write!(
                f,
                "{name}: field order {} becomes {}",
                from.join(", "),
                to.join(", ")
            ),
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
    let Some(stored) = stored_type(pool, incoming).await? else {
        return Ok(vec![TypeChange {
            item_type: incoming.type_name.clone(),
            change: Change::NewType,
        }]);
    };
    let site = crate::tenant_scope::site_host_tenant();
    let mut changes = changes_between(&stored, incoming, site.is_none());
    let removed: Vec<String> = changes
        .iter()
        .filter_map(|c| match &c.change {
            Change::FieldRemoved { field, .. } => Some(field.clone()),
            _ => None,
        })
        .collect();
    if !removed.is_empty() {
        let counts =
            type_import::count_holding_in(pool, site, &incoming.type_name, &removed).await?;
        for change in &mut changes {
            if let Change::FieldRemoved { field, holding } = &mut change.change {
                *holding = counts.get(field.as_str()).copied().unwrap_or(0);
            }
        }
    }
    Ok(changes)
}

/// The changes replacing `stored` with `incoming` makes, each removed field
/// with a count of 0 for the caller to fill in. `network`: the write is a
/// network type's, which also replaces the kind (a site's own type keeps
/// its kind).
fn changes_between(stored: &ItemType, incoming: &ItemType, network: bool) -> Vec<TypeChange> {
    let change = |change: Change| TypeChange {
        item_type: incoming.type_name.clone(),
        change,
    };
    let mut stored_settings = stored.settings.clone();
    declared::strip_type_settings(&mut stored_settings);
    let mut file = incoming.settings.clone();
    declared::strip_type_settings(&mut file);
    let mut changes = Vec::new();

    let mut own = vec![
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
            "has_title",
            Some(Value::Bool(stored.has_title)),
            Some(Value::Bool(incoming.has_title)),
        ),
        (
            "title_label",
            stored.title_label.as_deref().map(Value::from),
            incoming.title_label.as_deref().map(Value::from),
        ),
    ];
    if network {
        own.push((
            "kind",
            Some(Value::from(stored.kind.as_str())),
            Some(Value::from(incoming.kind.as_str())),
        ));
    }
    for (key, from, to) in own {
        if from != to {
            changes.push(change(Change::Setting {
                key: key.to_string(),
                from,
                to,
            }));
        }
    }
    let keys: BTreeSet<&String> = stored_settings
        .as_object()
        .into_iter()
        .chain(file.as_object())
        .flat_map(|o| o.keys())
        .filter(|k| k.as_str() != "fields")
        .collect();
    for key in keys {
        let (from, to) = (stored_settings.get(key), file.get(key));
        if from != to {
            changes.push(change(Change::Setting {
                key: key.clone(),
                from: from.cloned(),
                to: to.cloned(),
            }));
        }
    }

    let before = fields_by_name(&stored_settings);
    let after = fields_by_name(&file);
    // The fields both hold, in each one's order: a move is a change of the
    // form the type's items are edited in.
    let order = |of: &[(String, Value)], other: &[(String, Value)]| -> Vec<String> {
        of.iter()
            .map(|(n, _)| n.clone())
            .filter(|n| other.iter().any(|(o, _)| o == n))
            .collect()
    };
    let (order_from, order_to) = (order(&before, &after), order(&after, &before));
    if order_from != order_to {
        changes.push(change(Change::FieldOrder {
            from: order_from,
            to: order_to,
        }));
    }
    for (name, field) in &before {
        match after.iter().find(|(n, _)| n == name) {
            None => {
                changes.push(change(Change::FieldRemoved {
                    field: name.clone(),
                    holding: 0,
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
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(settings: Value) -> ItemType {
        ItemType {
            type_name: "event".into(),
            label: "Event".into(),
            description: None,
            has_title: true,
            title_label: Some("Title".into()),
            plugin: "core".into(),
            settings,
            kind: "content".into(),
        }
    }

    /// A change of `has_title`, of the kind, or of the order of the fields is
    /// listed on its own, each with no other change beside it.
    #[test]
    fn has_title_kind_and_field_order_are_each_listed() {
        let fields = json!({ "fields": [{ "field_name": "a" }, { "field_name": "b" }] });
        let stored = event(fields.clone());

        let mut untitled = event(fields.clone());
        untitled.has_title = false;
        let changes = changes_between(&stored, &untitled, true);
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(
            changes[0].to_string(),
            "event: has_title true becomes false"
        );

        let mut media = event(fields.clone());
        media.kind = "media".into();
        let changes = changes_between(&stored, &media, true);
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(
            changes[0].to_string(),
            "event: kind \"content\" becomes \"media\""
        );
        assert!(
            changes_between(&stored, &media, false).is_empty(),
            "a site's own type keeps its kind"
        );

        let reordered = event(json!({ "fields": [{ "field_name": "b" }, { "field_name": "a" }] }));
        let changes = changes_between(&stored, &reordered, true);
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(
            changes[0].to_string(),
            "event: field order a, b becomes b, a"
        );

        let added = event(json!({ "fields": [
            { "field_name": "a" }, { "field_name": "c" }, { "field_name": "b" } ] }));
        let changes = changes_between(&stored, &added, true);
        assert_eq!(
            changes.len(),
            1,
            "an added field alone is no new order: {changes:?}"
        );
    }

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
