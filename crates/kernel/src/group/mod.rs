//! Groups (B298a): group types as config, groups as items, one relationship
//! table, and one access rule with two outputs.
//!
//! - [`types`]: the group type config ([`GroupType`]), its roles in three
//!   scopes ([`RoleScope`]) and the group permissions.
//! - [`rules`]: the rule source. [`GroupRules::decide`] is the item check
//!   `ItemService::check_access` consults; [`GroupRules::predicate`] is the
//!   same rule as SQL, which Gather, search, the REST lists and the sitemap
//!   put inside their queries (B298b), built from each viewer's
//!   [`GroupGrants`], cached per user and group type.
//! - [`service`]: [`GroupService`], the writes: types, groups, content and
//!   members, each with `group_stats` in the same transaction.
//!
//! See `docs/groups.md`.

pub mod conversation;
pub mod flows;
pub mod rules;
pub mod service;
pub mod types;

pub use flows::{ADMINISTER_MEMBERS, CREATE_CONTENT, MemberRow, UserGroup};
pub use rules::{
    BYPASS_GROUP_ACCESS, GroupDecision, GroupFact, GroupFacts, GroupGrants, GroupPredicate,
    GroupRules, GroupTypeSet, PermissionLists, TypeGrants, bypasses, skips_group_facts,
};
pub(crate) use service::GroupSeed;
pub use service::{
    DIRECTORY_GROUPS_PER_TYPE, DirectoryGroup, DirectoryType, EventProbe, GroupError, GroupService,
    GroupStats,
};
pub use types::{
    GROUP_PERMISSIONS, GroupContentType, GroupRole, GroupType, GroupTypeError, GroupVisibility,
    JoinPolicy, MemberState, OPERATIONS, RoleScope, normalize_operation,
};

#[cfg(test)]
mod field_block_props;
