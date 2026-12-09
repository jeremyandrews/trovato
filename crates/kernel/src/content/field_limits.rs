//! Who may see and change a field, as a site builder sets it (B531).
//!
//! A field operation is open (anyone who can see the item, today's behaviour)
//! or limited. A limit is stored on the field as `settings.access`, for
//! example `{"view": true}`; only `true` keys are written, an absent key is
//! open. Who passes a limit is the permission `view field <type> <field>` or
//! `edit field <type> <field>`, granted to roles like any other permission, so
//! grants travel with roles and the permission grid lists them under "Field
//! access".
//!
//! This is the kernel's, not a plugin's: field access is enforced on every
//! read and write path through one function
//! ([`super::item_service::ItemService::field_access_decisions_for`]), and a
//! screen backed by a plugin variable would put a security rule behind a
//! disabled by default plugin. Plugin votes still apply to every field, deny
//! wins.

use serde_json::Value;

/// The settings key that holds a field's limits.
pub const SETTINGS_KEY: &str = "access";

/// Which operations on a field are limited.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FieldLimits {
    /// Seeing the field needs the `view field` permission.
    pub view: bool,
    /// Changing the field needs the `edit field` permission.
    pub edit: bool,
}

impl FieldLimits {
    /// Whether neither operation is limited.
    pub fn is_open(self) -> bool {
        !self.view && !self.edit
    }

    /// Whether `operation` (`view` or `edit`) is limited.
    pub fn limits(self, operation: &str) -> bool {
        match operation {
            "view" => self.view,
            "edit" => self.edit,
            _ => false,
        }
    }

    /// The limits in a field's `settings`. Anything malformed reads as open,
    /// with one warning, because a rule the kernel cannot read must not take
    /// a field away from everyone; a save refuses it ([`Self::check`]).
    pub fn from_settings(settings: &Value) -> Self {
        match settings.get(SETTINGS_KEY) {
            None | Some(Value::Null) => Self::default(),
            Some(value) => Self::parse(value).unwrap_or_else(|problem| {
                tracing::warn!(problem, "unreadable field access limits read as open");
                Self::default()
            }),
        }
    }

    /// Whether a field's `settings` carry readable limits: the problem if not.
    pub fn check(settings: &Value) -> Result<(), &'static str> {
        match settings.get(SETTINGS_KEY) {
            None | Some(Value::Null) => Ok(()),
            Some(value) => Self::parse(value).map(|_| ()),
        }
    }

    fn parse(value: &Value) -> Result<Self, &'static str> {
        let Some(map) = value.as_object() else {
            return Err("access limits must be an object");
        };
        let mut limits = Self::default();
        for (key, flag) in map {
            let Some(flag) = flag.as_bool() else {
                return Err("access limits must be true or false");
            };
            match key.as_str() {
                "view" => limits.view = flag,
                "edit" => limits.edit = flag,
                _ => return Err("access limits know only view and edit"),
            }
        }
        Ok(limits)
    }

    /// `settings` with these limits stored: only `true` keys, and no `access`
    /// key at all when both are open.
    pub fn store(self, settings: &mut Value) {
        if !settings.is_object() {
            *settings = Value::Object(serde_json::Map::new());
        }
        let Some(map) = settings.as_object_mut() else {
            return;
        };
        if self.is_open() {
            map.remove(SETTINGS_KEY);
            return;
        }
        let mut access = serde_json::Map::new();
        if self.view {
            access.insert("view".into(), Value::Bool(true));
        }
        if self.edit {
            access.insert("edit".into(), Value::Bool(true));
        }
        map.insert(SETTINGS_KEY.into(), Value::Object(access));
    }
}

/// The permission that passes a limited `operation` (`view` or `edit`) on a
/// field. The one place the string is built.
pub fn permission(operation: &str, item_type: &str, field: &str) -> String {
    format!("{operation} field {item_type} {field}")
}

/// Whether `name` is a field permission of `item_type`'s field `field`, of
/// either operation.
pub fn is_permission_of(name: &str, item_type: &str, field: &str) -> bool {
    ["view", "edit"]
        .iter()
        .any(|op| name == permission(op, item_type, field))
}

/// Whether `name` is a field permission of any field of `item_type`.
pub fn is_permission_of_type(name: &str, item_type: &str) -> bool {
    ["view", "edit"].iter().any(|op| {
        name.strip_prefix(&permission(op, item_type, ""))
            .is_some_and(|field| !field.is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn absent_limits_are_open() {
        assert!(FieldLimits::from_settings(&json!({})).is_open());
        assert!(FieldLimits::from_settings(&Value::Null).is_open());
    }

    #[test]
    fn view_edit_and_both_are_read() {
        let v = FieldLimits::from_settings(&json!({"access": {"view": true}}));
        assert!(v.view && !v.edit);
        let e = FieldLimits::from_settings(&json!({"access": {"edit": true}}));
        assert!(!e.view && e.edit);
        let b = FieldLimits::from_settings(&json!({"access": {"view": true, "edit": true}}));
        assert!(b.limits("view") && b.limits("edit") && !b.limits("other"));
    }

    #[test]
    fn malformed_limits_are_refused_and_read_as_open() {
        for bad in [json!("yes"), json!({"view": "yes"}), json!({"read": true})] {
            let settings = json!({ "access": bad });
            assert!(FieldLimits::check(&settings).is_err());
            assert!(FieldLimits::from_settings(&settings).is_open());
        }
    }

    #[test]
    fn store_writes_only_true_keys() {
        let mut s = json!({"other": 1});
        FieldLimits {
            view: true,
            edit: false,
        }
        .store(&mut s);
        assert_eq!(s, json!({"other": 1, "access": {"view": true}}));
        FieldLimits::default().store(&mut s);
        assert_eq!(s, json!({"other": 1}));
    }

    #[test]
    fn permission_names_are_built_in_one_place() {
        assert_eq!(
            permission("view", "trip_day", "budget"),
            "view field trip_day budget"
        );
        assert!(is_permission_of(
            "edit field trip_day budget",
            "trip_day",
            "budget"
        ));
        assert!(!is_permission_of(
            "edit field trip_day budget",
            "trip_day",
            "note"
        ));
        assert!(is_permission_of_type(
            "view field trip_day budget",
            "trip_day"
        ));
        assert!(!is_permission_of_type("view field trip_days x", "trip_day"));
        assert!(!is_permission_of_type("view field trip_day ", "trip_day"));
    }
}
