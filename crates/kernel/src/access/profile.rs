//! The profile rule (BG11 part 14): how a profile item (kind
//! [`crate::content::kind::PROFILE_CODE`]) is decided, in place of the Kind
//! step's deny.
//!
//! A profile is its account's: it is written with the account, goes with it, and
//! is read by whoever may open the account's page (`/user/{id}`):
//!
//! - **view**: the person themselves, a holder of `administer users`, and a
//!   holder of `access user profiles` while the account is active. A blocked
//!   account's profile is closed to the last, as its page is.
//! - **update** (`update`, `edit`) and **delete**: the person themselves, and a
//!   holder of `administer users`. (The kernel deletes a profile with its account
//!   alone, whoever asks: [`crate::content::profile_kind`].)
//! - **create** and any other operation: nobody. The kernel makes a profile with
//!   the account.
//! - First of all, as for content: an item whose stage cannot be found is
//!   denied, and one on an Internal stage is denied to the anonymous visitor.
//!
//! No content grant (`access content`, `view any content`, `{op} any {type}`),
//! no group and no plugin's `tap_item_access` answer reaches it.
//!
//! What of its fields a viewer is shown is not decided here: each has a
//! visibility of its own ([`crate::content::profile_kind::shows_fields_to`]).
//!
//! The same rule is in SQL ([`super::sql::SiteRule::profile_sql`]) and in the
//! Lean model (`verification/Trovato/Access.lean`), with the theorem
//! `profile_visible_only_if`.

use super::decide::{
    AccessDecision, AccessFacts, AccessStep, StageFacts, has_permission, stage_is_internal,
};

/// The permission that opens other people's profiles.
pub const ACCESS_USER_PROFILES: &str = crate::services::user::VIEW_PROFILES_PERMISSION;

/// The permission that administers accounts, and so their profiles.
pub const ADMINISTER_USERS: &str = "administer users";

/// The operations that change or delete a profile.
pub const PROFILE_WRITES: [&str; 3] = ["update", "edit", "delete"];

/// The profile step: what the profile rule decides `facts.operation` on a
/// profile item for the viewer. Run in place of the Kind step's deny for kind
/// profile, after the administrator bypass.
pub fn step_profile(facts: &AccessFacts) -> AccessDecision {
    let viewer = &facts.viewer;
    if matches!(facts.stage, StageFacts::Missing)
        || (stage_is_internal(&facts.stage) && !viewer.authenticated)
    {
        return AccessDecision::deny(AccessStep::ProfileDeny);
    }
    let view = facts.operation == "view";
    if !view && !PROFILE_WRITES.contains(&facts.operation.as_str()) {
        return AccessDecision::deny(AccessStep::ProfileDeny);
    }
    if viewer.is_author(facts.item.author_id) {
        AccessDecision::allow(AccessStep::ProfileOwn)
    } else if has_permission(viewer, ADMINISTER_USERS) {
        AccessDecision::allow(AccessStep::ProfileAdminister)
    } else if view && facts.item.account_active && has_permission(viewer, ACCESS_USER_PROFILES) {
        AccessDecision::allow(AccessStep::ProfileView)
    } else {
        AccessDecision::deny(AccessStep::ProfileDeny)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::decide::{GroupAccessFacts, ItemFacts, StageVisibilityFact, ViewerFacts};
    use uuid::Uuid;

    /// The profile of account 7, asked for by a signed in account.
    fn facts(viewer: u128, operation: &str, active: bool, perms: &[&str]) -> AccessFacts {
        AccessFacts {
            viewer: ViewerFacts {
                id: Uuid::from_u128(viewer),
                authenticated: true,
                admin: false,
                background: false,
                permissions: perms.iter().map(|s| s.to_string()).collect(),
                site_roles: Vec::new(),
            },
            item: ItemFacts {
                id: Uuid::from_u128(9),
                item_type: "profile".to_string(),
                author_id: Uuid::from_u128(7),
                published: true,
                kind: crate::content::kind::PROFILE_CODE,
                used_by_viewable: false,
                host_viewable: false,
                tag_owned: false,
                owner_permission: false,
                menu_permission: None,
                target_viewable: false,
                original: None,
                tile_permission: None,
                account_active: active,
            },
            operation: operation.to_string(),
            stage: StageFacts::Found {
                machine_name: "live".to_string(),
                visibility: StageVisibilityFact::Public,
            },
            groups: GroupAccessFacts::none(),
            plugins: Vec::new(),
        }
    }

    #[test]
    fn a_profile_is_its_persons_and_read_as_the_accounts_page_is() {
        for active in [true, false] {
            for op in ["view", "update", "edit", "delete"] {
                let step = |viewer, perms: &[&str]| step_profile(&facts(viewer, op, active, perms));
                assert_eq!(step(7, &[]).step, AccessStep::ProfileOwn, "{op}");
                let administers = step(8, &[ADMINISTER_USERS]);
                assert_eq!(administers.step, AccessStep::ProfileAdminister, "{op}");
                let reads = step(8, &[ACCESS_USER_PROFILES]);
                assert_eq!(reads.allowed, op == "view" && active, "{op} {active}");
                let content = ["access content", "view any content", "edit any profile"];
                assert!(!step(8, &content).allowed, "{op}");
            }
            for op in ["create", "publish"] {
                let everything = [ADMINISTER_USERS, ACCESS_USER_PROFILES];
                assert!(!step_profile(&facts(7, op, active, &everything)).allowed);
            }
        }
    }
}
