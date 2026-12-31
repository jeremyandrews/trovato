//! Group type configuration (B298a).
//!
//! A group type is config: one `group_type` row, its settings in a JSON
//! document this file reads and writes. The type's machine name is also the
//! item type of its groups: a group is an item of that type.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// The operations group rules can govern. `edit`, the kernel's name for an
/// update on the item pages, is read as `update`.
pub const OPERATIONS: [&str; 3] = ["view", "update", "delete"];

/// Every permission a group role may hold.
///
/// The first four apply to the group item itself, the rest to the items in
/// the group. All are additive: there are no deny rules.
pub const GROUP_PERMISSIONS: &[&str] = &[
    // The group item.
    "view group",
    "view unpublished group",
    "update group",
    "delete group",
    // Items in the group.
    "view content",
    "view unpublished content",
    "view own unpublished content",
    "update any content",
    "update own content",
    "delete any content",
    "delete own content",
    // Add, approve and invite members, and set their roles (B298c).
    "administer members",
    // Create items in the group and put existing ones in it (B298c).
    "create content",
];

/// The kernel operation `op`, as group rules name it, or `None` when group
/// rules never govern it (create, and anything a plugin invents).
pub fn normalize_operation(op: &str) -> Option<&'static str> {
    match op {
        "view" => Some("view"),
        "update" | "edit" => Some("update"),
        "delete" => Some("delete"),
        _ => None,
    }
}

/// Who may see a group type's groups and their content from outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum GroupVisibility {
    /// Outsider roles apply as configured.
    #[default]
    Public,
    /// Outsiders get nothing, whatever their mapped roles say, for the group
    /// item and its content.
    Private,
}

/// How a user becomes a member. Stored now; the flows come in B298c.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum JoinPolicy {
    /// Anyone may join.
    Open,
    /// A user asks, a group administrator approves.
    Request,
    /// Members are invited.
    Invite,
    /// Only an administrator adds members.
    #[default]
    Closed,
}

/// The state of one membership.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberState {
    /// A member: insider and individual roles apply.
    Active,
    /// Asked to join and not yet approved: still an outsider.
    Pending,
    /// Invited and not yet accepted: still an outsider.
    Invited,
}

impl MemberState {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            MemberState::Active => "active",
            MemberState::Pending => "pending",
            MemberState::Invited => "invited",
        }
    }
}

/// The scope a group role applies in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoleScope {
    /// A site user who is not an active member of the group, anonymous
    /// included, holding one of the role's site roles. Ignored in a private
    /// type.
    Outsider,
    /// An active member holding one of the role's site roles.
    Insider,
    /// Assigned to one member in one group.
    Individual,
}

/// One group role of a group type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupRole {
    /// Machine name, unique within the type.
    pub name: String,
    /// What an administrator reads.
    pub label: String,
    /// Where it applies.
    pub scope: RoleScope,
    /// For outsider and insider roles: the site roles it is mapped from
    /// by machine name (`anonymous`, `authenticated`, or any other role's).
    /// A name from before machine names is stored as the machine name it
    /// means ([`GroupType::with_site_role_machine_names`]).
    /// Unused for an individual role.
    #[serde(default)]
    pub site_roles: Vec<String>,
    /// Holds every group permission in its scope.
    #[serde(default)]
    pub admin: bool,
    /// The group permissions it grants ([`GROUP_PERMISSIONS`]).
    #[serde(default)]
    pub permissions: Vec<String>,
}

impl GroupRole {
    /// Whether this role grants `permission`.
    pub fn grants(&self, permission: &str) -> bool {
        self.admin || self.permissions.iter().any(|p| p == permission)
    }
}

/// An item type that may be placed in a group type's groups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupContentType {
    /// The item type.
    pub item_type: String,
    /// How many groups of this type one item may be in. At least 1.
    #[serde(default = "one")]
    pub cardinality: u32,
}

fn one() -> u32 {
    1
}

fn all_operations() -> Vec<String> {
    OPERATIONS.iter().map(|s| s.to_string()).collect()
}

fn default_invite_days() -> u32 {
    14
}

fn yes() -> bool {
    true
}

/// A group type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupType {
    /// Machine name, and the item type of its groups.
    pub machine_name: String,
    /// What an administrator reads.
    pub label: String,
    /// Public or private.
    #[serde(default)]
    pub visibility: GroupVisibility,
    /// How users join (flows in B298c).
    #[serde(default)]
    pub join_policy: JoinPolicy,
    /// Whether the user who creates a group becomes its first member.
    #[serde(default = "yes")]
    pub creator_membership: bool,
    /// The individual roles that first member gets.
    #[serde(default)]
    pub creator_roles: Vec<String>,
    /// The item types its groups may hold, each with its cardinality.
    #[serde(default)]
    pub content_types: Vec<GroupContentType>,
    /// The most active members one group may have.
    #[serde(default)]
    pub max_members: Option<u32>,
    /// How many days an invitation stays open (B298c).
    #[serde(default = "default_invite_days")]
    pub invite_expiry_days: u32,
    /// The path segment a group's pages will be served under (B298c).
    #[serde(default)]
    pub path_key: String,
    /// The operations its rules decide for its groups and their content. An
    /// operation not listed falls back to site access.
    #[serde(default = "all_operations")]
    pub governs: Vec<String>,
    /// Its roles, in all three scopes.
    #[serde(default)]
    pub roles: Vec<GroupRole>,
}

/// Why a group type cannot be saved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GroupTypeError {
    #[error("invalid group type machine name '{0}'")]
    MachineName(String),
    #[error("unknown operation '{0}': group rules govern view, update and delete")]
    Operation(String),
    #[error("role '{0}' appears twice")]
    DuplicateRole(String),
    #[error("invalid role name '{0}'")]
    RoleName(String),
    #[error("role '{role}' names unknown group permission '{permission}'")]
    Permission { role: String, permission: String },
    #[error("creator role '{0}' is not an individual role of this type")]
    CreatorRole(String),
    #[error("creator role '{0}' is listed twice")]
    DuplicateCreatorRole(String),
    #[error("content type '{0}' has cardinality 0")]
    Cardinality(String),
    #[error("content type '{0}' is listed twice")]
    DuplicateContentType(String),
    #[error("a group type cannot hold groups: '{0}' is a group type")]
    Nested(String),
    #[error("a profile belongs to its account: a group type can neither be it nor hold it")]
    Profile,
    #[error("max_members must be at least 1")]
    MaxMembers,
    #[error("invite_expiry_days must be between 1 and 365")]
    InviteExpiry,
}

/// A machine name: lowercase ASCII letters, digits and underscores, starting
/// with a letter, at most 64 characters.
pub(crate) fn valid_machine_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl GroupType {
    /// A type with the defaults: closed join, the creator a member with no
    /// individual role, no content types, no member limit, the machine name
    /// as path key, every operation governed, and no roles.
    pub fn new(machine_name: &str, label: &str, visibility: GroupVisibility) -> Self {
        Self {
            machine_name: machine_name.to_string(),
            label: label.to_string(),
            visibility,
            join_policy: JoinPolicy::default(),
            creator_membership: true,
            creator_roles: Vec::new(),
            content_types: Vec::new(),
            max_members: None,
            invite_expiry_days: default_invite_days(),
            path_key: machine_name.to_string(),
            governs: all_operations(),
            roles: Vec::new(),
        }
    }

    /// Whether its rules decide `op` (already normalized).
    pub fn governs(&self, op: &str) -> bool {
        self.governs.iter().any(|g| g == op)
    }

    /// Whether outsiders are shut out.
    pub fn is_private(&self) -> bool {
        self.visibility == GroupVisibility::Private
    }

    /// The content entry for `item_type`, if its groups may hold it.
    pub fn content_type(&self, item_type: &str) -> Option<&GroupContentType> {
        self.content_types.iter().find(|c| c.item_type == item_type)
    }

    /// The type with every role's site roles named by machine name
    /// ([`crate::models::role::machine_name_of_reference`]), each once: what
    /// is stored, so a caller that names a site role the old way (`authenticated
    /// user`) maps the role it meant.
    pub fn with_site_role_machine_names(&self) -> Self {
        let mut t = self.clone();
        for role in &mut t.roles {
            let mut seen = HashSet::new();
            role.site_roles = role
                .site_roles
                .iter()
                .map(|s| crate::models::role::machine_name_of_reference(s))
                .filter(|s| !s.is_empty() && seen.insert(s.clone()))
                .collect();
        }
        t
    }

    /// The role named `name`.
    pub fn role(&self, name: &str) -> Option<&GroupRole> {
        self.roles.iter().find(|r| r.name == name)
    }

    /// Check the type on its own. `group_types` names every other group
    /// type, for the nesting check.
    pub fn validate(&self, group_types: &HashSet<String>) -> Result<(), GroupTypeError> {
        if !valid_machine_name(&self.machine_name) {
            return Err(GroupTypeError::MachineName(self.machine_name.clone()));
        }
        let profile = crate::content::kind::PROFILE_TYPE;
        if self.machine_name == profile || self.content_type(profile).is_some() {
            return Err(GroupTypeError::Profile);
        }
        for op in &self.governs {
            if !OPERATIONS.contains(&op.as_str()) {
                return Err(GroupTypeError::Operation(op.clone()));
            }
        }
        let mut names = HashSet::new();
        for role in &self.roles {
            if !valid_machine_name(&role.name) {
                return Err(GroupTypeError::RoleName(role.name.clone()));
            }
            if !names.insert(role.name.as_str()) {
                return Err(GroupTypeError::DuplicateRole(role.name.clone()));
            }
            if let Some(p) = role
                .permissions
                .iter()
                .find(|p| !GROUP_PERMISSIONS.contains(&p.as_str()))
            {
                return Err(GroupTypeError::Permission {
                    role: role.name.clone(),
                    permission: p.clone(),
                });
            }
        }
        let mut creator = HashSet::new();
        for name in &self.creator_roles {
            if !creator.insert(name.as_str()) {
                return Err(GroupTypeError::DuplicateCreatorRole(name.clone()));
            }
            if self
                .role(name)
                .is_none_or(|r| r.scope != RoleScope::Individual)
            {
                return Err(GroupTypeError::CreatorRole(name.clone()));
            }
        }
        let mut seen = HashSet::new();
        for c in &self.content_types {
            if c.cardinality == 0 {
                return Err(GroupTypeError::Cardinality(c.item_type.clone()));
            }
            if !seen.insert(c.item_type.as_str()) {
                return Err(GroupTypeError::DuplicateContentType(c.item_type.clone()));
            }
            if c.item_type == self.machine_name || group_types.contains(&c.item_type) {
                return Err(GroupTypeError::Nested(c.item_type.clone()));
            }
        }
        if self.max_members == Some(0) {
            return Err(GroupTypeError::MaxMembers);
        }
        if !(1..=365).contains(&self.invite_expiry_days) {
            return Err(GroupTypeError::InviteExpiry);
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn defaults_govern_everything_and_validate() {
        let t = GroupType::new("team", "Team", GroupVisibility::Private);
        assert!(OPERATIONS.iter().all(|op| t.governs(op)));
        assert!(t.is_private());
        assert!(t.validate(&HashSet::new()).is_ok());
    }

    #[test]
    fn edit_is_update_and_create_is_never_governed() {
        assert_eq!(normalize_operation("edit"), Some("update"));
        assert_eq!(normalize_operation("create"), None);
    }

    #[test]
    fn refuses_unknown_permission_nesting_and_zero_cardinality() {
        let mut t = GroupType::new("team", "Team", GroupVisibility::Public);
        t.roles.push(GroupRole {
            name: "member".into(),
            label: "Member".into(),
            scope: RoleScope::Insider,
            site_roles: vec![],
            admin: false,
            permissions: vec!["deny everything".into()],
        });
        assert!(matches!(
            t.validate(&HashSet::new()),
            Err(GroupTypeError::Permission { .. })
        ));
        t.roles.clear();
        t.content_types.push(GroupContentType {
            item_type: "club".into(),
            cardinality: 1,
        });
        let others: HashSet<String> = ["club".to_string()].into();
        assert_eq!(
            t.validate(&others),
            Err(GroupTypeError::Nested("club".into()))
        );
        t.content_types[0] = GroupContentType {
            item_type: "page".into(),
            cardinality: 0,
        };
        assert_eq!(
            t.validate(&HashSet::new()),
            Err(GroupTypeError::Cardinality("page".into()))
        );
    }

    #[test]
    fn refuses_a_creator_role_listed_twice() {
        let mut t = GroupType::new("team", "Team", GroupVisibility::Public);
        t.roles.push(GroupRole {
            name: "editor".into(),
            label: "Editor".into(),
            scope: RoleScope::Individual,
            site_roles: vec![],
            admin: false,
            permissions: vec![],
        });
        t.creator_roles = vec!["editor".into()];
        assert!(t.validate(&HashSet::new()).is_ok());
        t.creator_roles.push("editor".into());
        assert_eq!(
            t.validate(&HashSet::new()),
            Err(GroupTypeError::DuplicateCreatorRole("editor".into()))
        );
    }

    #[test]
    fn config_round_trips_with_defaults() {
        let t: GroupType =
            serde_json::from_value(serde_json::json!({"machine_name": "a", "label": "A"})).unwrap();
        assert_eq!(t.governs.len(), 3);
        assert!(t.creator_membership);
        assert_eq!(t.visibility, GroupVisibility::Public);
    }

    #[test]
    fn site_roles_are_stored_by_machine_name_whatever_the_caller_named_them() {
        let mut t = GroupType::new("team", "Team", GroupVisibility::Private);
        t.roles.push(GroupRole {
            name: "member".into(),
            label: "Member".into(),
            scope: RoleScope::Insider,
            site_roles: vec![
                "authenticated user".into(),
                "authenticated".into(),
                "Anonymous User".into(),
                "Site editor".into(),
                "editor".into(),
            ],
            admin: false,
            permissions: vec![],
        });
        let stored = t.with_site_role_machine_names();
        assert_eq!(
            stored.roles[0].site_roles,
            ["authenticated", "anonymous", "site_editor", "editor"]
        );
    }
}
