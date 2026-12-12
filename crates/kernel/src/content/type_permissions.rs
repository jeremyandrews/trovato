//! The permissions every content type has (B597).
//!
//! A content type made by config, by an import or by the admin UI has no
//! plugin to declare its permissions. They are derived from the type name
//! instead, here, so that the import check, the permission grid and the
//! access rule all read one list. The `{op} {type} content` names are the
//! ones `PermissionDefinition::crud_for_type` in the SDK produces; a test
//! keeps the two in step. The `own` names are the shapes the item access rule
//! already reads (`{op} own {type}`).

/// One derived permission: its name and a line of help for the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedPermission {
    /// The permission name.
    pub name: String,
    /// What it allows, for the permission grid.
    pub description: String,
}

/// Every permission derived for a content type named `type_name`, shown
/// as `label` in descriptions.
pub fn for_type(type_name: &str, label: &str) -> Vec<DerivedPermission> {
    let p = |name: String, description: String| DerivedPermission { name, description };
    vec![
        p(
            format!("view {type_name} content"),
            format!("View unpublished {label} items"),
        ),
        p(
            format!("create {type_name} content"),
            format!("Create new {label} items"),
        ),
        p(
            format!("edit {type_name} content"),
            format!("Edit any {label} item"),
        ),
        p(
            format!("delete {type_name} content"),
            format!("Delete any {label} item"),
        ),
        p(
            format!("view own {type_name}"),
            format!("View your own {label} items at any stage"),
        ),
        p(
            format!("edit own {type_name}"),
            format!("Edit your own {label} items"),
        ),
        p(
            format!("delete own {type_name}"),
            format!("Delete your own {label} items"),
        ),
        p(
            format!("clone {type_name} content"),
            format!("Clone a {label} into a new draft."),
        ),
    ]
}

/// Just the names of [`for_type`].
pub fn names_for_type(type_name: &str) -> Vec<String> {
    for_type(type_name, type_name)
        .into_iter()
        .map(|p| p.name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SDK helper plugins call and the kernel must name the same
    /// permissions, so a plugin declaring them again changes nothing.
    #[test]
    fn the_sdk_crud_names_are_all_derived() {
        let derived = names_for_type("news");
        for def in trovato_sdk::types::PermissionDefinition::crud_for_type("news") {
            assert!(derived.contains(&def.name), "missing {}", def.name);
        }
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
}

#[cfg(test)]
mod blog_tests {
    use super::*;

    /// A blog's role may hold every derived name: none is network only, so
    /// `trovato blog role` and `config import --blog` accept them for a
    /// blog's own types.
    #[test]
    fn no_derived_name_is_network_only() {
        for name in names_for_type("blog_news") {
            assert!(!crate::models::role::is_network_only(&name), "{name}");
        }
    }
}
