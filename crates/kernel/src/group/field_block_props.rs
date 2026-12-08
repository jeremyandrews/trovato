//! Property tests for the field access block (B485b): the groups holding an
//! item and the viewer's roles in each, as `GroupTypeSet::field_block` builds
//! them, and a field rule evaluated over it the way the reference plugin's
//! `group_role_rules` does (allowed when, in any group of the block, the
//! viewer holds one of the rule's `group_type/role` names).
//!
//! Over random group types, two to four groups of one type, random role
//! assignments per group, random rules and random items it holds that:
//!
//! - (a) a decision on an item held only by group A never changes when the
//!   viewer's standing in any other group changes;
//! - (b) whatever the anonymous visitor may see by a rule, every signed in
//!   viewer may see, member or not;
//! - (c) the decision equals the rule evaluated on the roles the viewer holds
//!   in the item's groups alone, read straight from the type.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;
use uuid::Uuid;

use super::rules::{FieldGroupFact, GroupTypeSet};
use super::types::{GroupRole, GroupType, GroupVisibility, RoleScope};
use crate::access::decide::{
    ANONYMOUS_ROLE, AUTHENTICATED_ROLE, Membership, Standing, ViewerFacts, roles_held,
};
use crate::content::item_service::FieldAccessItem;

const TYPE: &str = "trip";
const SITE_ROLES: [&str; 3] = [ANONYMOUS_ROLE, AUTHENTICATED_ROLE, "editor"];
const ROLE_NAMES: [&str; 5] = ["a", "b", "c", "d", "e"];

/// A random group type: five roles named `a` to `e`, each of a random scope
/// with a random set of site roles it is mapped from.
fn arb_type() -> impl Strategy<Value = GroupType> {
    (
        any::<bool>(),
        proptest::collection::vec(
            (
                prop_oneof![
                    Just(RoleScope::Outsider),
                    Just(RoleScope::Insider),
                    Just(RoleScope::Individual)
                ],
                proptest::collection::vec(0..SITE_ROLES.len(), 0..3),
                any::<bool>(),
            ),
            ROLE_NAMES.len(),
        ),
    )
        .prop_map(|(private, roles)| {
            let visibility = if private {
                GroupVisibility::Private
            } else {
                GroupVisibility::Public
            };
            let mut t = GroupType::new(TYPE, "Trip", visibility);
            t.roles = roles
                .into_iter()
                .enumerate()
                .map(|(i, (scope, site, admin))| GroupRole {
                    name: ROLE_NAMES[i].to_string(),
                    label: ROLE_NAMES[i].to_string(),
                    scope,
                    // Only outsider and insider roles map from site roles.
                    site_roles: if scope == RoleScope::Individual {
                        Vec::new()
                    } else {
                        site.into_iter()
                            .map(|s| SITE_ROLES[s].to_string())
                            .collect()
                    },
                    admin,
                    permissions: Vec::new(),
                })
                .collect();
            t
        })
}

/// The viewer's standing in one group: whether an active member, and the
/// individual role names assigned (some of which the type may not have).
fn arb_standing() -> impl Strategy<Value = (bool, Vec<String>)> {
    (
        any::<bool>(),
        proptest::collection::vec(0..ROLE_NAMES.len() + 1, 0..4).prop_map(|v| {
            v.into_iter()
                .map(|i| ROLE_NAMES.get(i).copied().unwrap_or("ghost").to_string())
                .collect()
        }),
    )
}

/// A viewer: signed in or not, holding some site roles.
fn arb_viewer() -> impl Strategy<Value = ViewerFacts> {
    (any::<bool>(), any::<bool>()).prop_map(|(authenticated, editor)| ViewerFacts {
        id: if authenticated {
            Uuid::from_u128(7)
        } else {
            Uuid::nil()
        },
        authenticated,
        admin: false,
        background: false,
        permissions: Vec::new(),
        site_roles: if editor && authenticated {
            vec!["editor".to_string()]
        } else {
            Vec::new()
        },
    })
}

/// A rule: the `trip/<role>` names a field needs, any one of them.
fn arb_rule() -> impl Strategy<Value = Vec<String>> {
    proptest::collection::vec(0..ROLE_NAMES.len() + 1, 0..4).prop_map(|v| {
        v.into_iter()
            .map(|i| format!("{TYPE}/{}", ROLE_NAMES.get(i).copied().unwrap_or("ghost")))
            .collect()
    })
}

/// The reference plugin's `group_role_rules` verdict over a block.
fn allowed(block: &FieldAccessItem, rule: &[String]) -> bool {
    block.groups.iter().any(|g| {
        g.roles.iter().any(|role| {
            rule.iter()
                .any(|w| *w == format!("{}/{role}", g.group_type))
        })
    })
}

fn group_id(i: usize) -> Uuid {
    Uuid::from_u128(1000 + i as u128)
}

/// The block of an item held by exactly the groups `held`, from the facts the
/// query would return: only the item's own groups' rows.
fn block(
    set: &GroupTypeSet,
    viewer: &ViewerFacts,
    standings: &[(bool, Vec<String>)],
    held: &[usize],
) -> FieldAccessItem {
    let facts: Vec<FieldGroupFact> = held
        .iter()
        .map(|&g| FieldGroupFact {
            item_id: Uuid::from_u128(1),
            group_id: group_id(g),
            group_type: TYPE.to_string(),
            is_self: false,
            member: standings[g].0,
            roles: standings[g].1.clone(),
        })
        .collect();
    set.field_block(&facts, viewer)
}

/// A group type, the viewer's standing in each of its two to four groups, the
/// groups one item is held by, a rule and a viewer.
type World = (
    GroupType,
    Vec<(bool, Vec<String>)>,
    Vec<usize>,
    Vec<String>,
    ViewerFacts,
);

fn arb_world() -> impl Strategy<Value = World> {
    (arb_type(), 2usize..=4).prop_flat_map(|(t, n)| {
        (
            Just(t),
            proptest::collection::vec(arb_standing(), n),
            proptest::sample::subsequence((0..n).collect::<Vec<_>>(), 0..=n),
            arb_rule(),
            arb_viewer(),
        )
    })
}

proptest! {
    /// (a) Changing the viewer's roles in any other group never changes a
    /// decision on an item held only by group A.
    #[test]
    fn cross_group_independence(
        (t, standings, _held, rule, viewer) in arb_world(),
        others in proptest::collection::vec(arb_standing(), 4),
    ) {
        let set = GroupTypeSet::new([t]);
        let before = block(&set, &viewer, &standings, &[0]);
        let mut changed = standings.clone();
        for (g, other) in others.into_iter().enumerate().skip(1) {
            if g < changed.len() {
                changed[g] = other;
            }
        }
        let after = block(&set, &viewer, &changed, &[0]);
        prop_assert_eq!(&before, &after);
        prop_assert_eq!(allowed(&before, &rule), allowed(&after, &rule));
    }

    /// (b) The anonymous floor: what the anonymous visitor may see by a rule,
    /// every signed in viewer may see, member or not, on any item.
    #[test]
    fn the_anonymous_floor(
        (t, standings, held, rule, viewer) in arb_world(),
    ) {
        let set = GroupTypeSet::new([t]);
        let anonymous = ViewerFacts {
            id: Uuid::nil(),
            authenticated: false,
            admin: false,
            background: false,
            permissions: Vec::new(),
            site_roles: Vec::new(),
        };
        // The anonymous visitor is no member of anything and has no roles.
        let nobody: Vec<(bool, Vec<String>)> =
            standings.iter().map(|_| (false, Vec::new())).collect();
        let by_anonymous = allowed(&block(&set, &anonymous, &nobody, &held), &rule);
        let signed_in = ViewerFacts {
            authenticated: true,
            id: Uuid::from_u128(7),
            ..viewer
        };
        let by_signed_in = allowed(&block(&set, &signed_in, &standings, &held), &rule);
        let by_non_member = allowed(&block(&set, &signed_in, &nobody, &held), &rule);
        prop_assert!(!by_anonymous || by_signed_in, "member or not, with any roles");
        prop_assert!(!by_anonymous || by_non_member, "signed in, member of nothing");
    }

    /// (c) The decision is the rule evaluated on the roles the viewer holds in
    /// the item's groups alone, read straight from the type, whatever other
    /// groups exist.
    #[test]
    fn the_decision_is_the_rule_on_the_roles_in_the_items_groups(
        (t, standings, held, rule, viewer) in arb_world(),
    ) {
        let set = GroupTypeSet::new([t.clone()]);
        let by_block = allowed(&block(&set, &viewer, &standings, &held), &rule);
        let facts = crate::access::decide::GroupTypeFacts::from(&t);
        let by_roles = held.iter().any(|&g| {
            let standing = Standing {
                membership: if standings[g].0 {
                    Membership::Active
                } else {
                    Membership::NotMember
                },
                roles: standings[g].1.clone(),
            };
            roles_held(&facts, &viewer, &standing)
                .iter()
                .any(|role| rule.iter().any(|w| *w == format!("{TYPE}/{role}")))
        });
        prop_assert_eq!(by_block, by_roles);
        // Every group of the item has an entry, every other group none.
        let b = block(&set, &viewer, &standings, &held);
        prop_assert_eq!(b.groups.len(), held.len());
    }
}
