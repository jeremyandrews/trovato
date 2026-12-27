//! The permissions every content type has (B597).
//!
//! A content type made by config, by an import or by the admin UI has no
//! plugin to declare its permissions. They are derived from the type name
//! instead, here, so that the import check, the permission grid and the
//! access rule all read one list. The `{op} {type} content` names are taken
//! from `PermissionDefinition::crud_for_type` in the SDK, so the two cannot
//! drift. The `own` names are the shapes the item access rule already reads
//! (`{op} own {type}`).

use trovato_sdk::types::PermissionDefinition;

/// One derived permission: its name and a line of help for the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedPermission {
    /// The permission name.
    pub name: String,
    /// What it allows, for the permission grid.
    pub description: String,
}

/// Whether `name` is one of the site wide grants (`{op} any content`,
/// `{op} own content`) that every content type shares. A type named `any`,
/// `own` or `content` would derive such a name, and holding it would then
/// reach every type, so it is never derived. `create` is not among them:
/// creating is decided per type alone, so `create any content` is the grant of
/// a type named `any` and reaches nothing else.
fn is_site_wide(name: &str) -> bool {
    ["view", "edit", "delete", "clone"]
        .iter()
        .any(|op| name == format!("{op} any content") || name == format!("{op} own content"))
}

/// Every permission derived for a content type named `type_name`, shown
/// as `label` in descriptions.
pub fn for_type(type_name: &str, label: &str) -> Vec<DerivedPermission> {
    let crud_help = [
        format!("View unpublished {label} items"),
        format!("Create new {label} items"),
        format!("Edit any {label} item"),
        format!("Delete any {label} item"),
    ];
    let crud = PermissionDefinition::crud_for_type(type_name)
        .into_iter()
        .map(|d| d.name)
        .zip(crud_help);
    let rest = [
        (
            format!("view own {type_name}"),
            format!("View your own {label} items at any stage"),
        ),
        (
            format!("edit own {type_name}"),
            format!("Edit your own {label} items"),
        ),
        (
            format!("delete own {type_name}"),
            format!("Delete your own {label} items"),
        ),
        (
            format!("clone {type_name} content"),
            format!("Clone a {label} into a new draft."),
        ),
    ];
    crud.chain(rest)
        .filter(|(name, _)| !is_site_wide(name))
        .map(|(name, description)| DerivedPermission { name, description })
        .collect()
}

/// The permission that creates an item of `type_name`, a content type.
pub fn create_permission(type_name: &str) -> String {
    format!("create {type_name} content")
}

/// Just the names of [`for_type`].
pub fn names_for_type(type_name: &str) -> Vec<String> {
    PermissionDefinition::crud_for_type(type_name)
        .into_iter()
        .map(|d| d.name)
        .chain([
            format!("view own {type_name}"),
            format!("edit own {type_name}"),
            format!("delete own {type_name}"),
            format!("clone {type_name} content"),
        ])
        .filter(|name| !is_site_wide(name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// The derived set is exactly the SDK's CRUD names plus the own names
    /// and clone: a name added to or removed from either side shows here.
    #[test]
    fn the_derived_set_is_the_sdk_set_plus_own_and_clone() {
        let mut expected: BTreeSet<String> = PermissionDefinition::crud_for_type("news")
            .into_iter()
            .map(|d| d.name)
            .collect();
        expected.extend(
            [
                "view own news",
                "edit own news",
                "delete own news",
                "clone news content",
            ]
            .map(String::from),
        );
        let derived: BTreeSet<String> = names_for_type("news").into_iter().collect();
        assert_eq!(derived, expected);
        let described: BTreeSet<String> = for_type("news", "News")
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(described, expected);
    }

    #[test]
    fn the_own_names_are_the_ones_the_access_rule_reads() {
        use crate::access::decide::{ROLE_GRANTS, RolePattern};
        let derived = names_for_type("news");
        for g in ROLE_GRANTS
            .iter()
            .filter(|g| matches!(g.pattern, RolePattern::OwnType))
        {
            for op in ["view", "edit", "delete"] {
                assert!(derived.contains(&g.permission(op, "news")));
            }
        }
    }

    /// A type named for a word of the site wide grants never derives one:
    /// the grant would reach every type.
    #[test]
    fn a_type_named_any_own_or_content_derives_no_site_wide_grant() {
        for ty in ["any", "own", "content"] {
            for name in names_for_type(ty) {
                assert!(!is_site_wide(&name), "{ty} derives {name}");
            }
        }
        assert!(!names_for_type("any").contains(&"view any content".to_string()));
        assert!(!names_for_type("content").contains(&"edit own content".to_string()));
        assert!(!names_for_type("own").contains(&"delete own content".to_string()));
    }
}
