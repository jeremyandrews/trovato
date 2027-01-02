//! The tag rule (BG11 part 12): how a tag item (kind
//! [`crate::content::kind::TAG_CODE`]) is decided, in place of the Kind
//! step's deny. It is the rule the tags of the `category_tag` table have
//! today, on the category routes, the categories admin and an owner's routes.
//!
//! A tag item is decided by this rule alone. No content grant (`view any
//! content`, `edit any content`, `{op} any {type}`), no group and no
//! `tap_item_access` answer reaches it:
//!
//! - **view**: a tag of a site wide category is seen by anyone, as the
//!   category routes show it today. (Every tag item a tag write makes is
//!   published; one stored unpublished, by an import, is seen with
//!   `administer categories` alone.) A tag of a category a plugin owns is seen
//!   with `administer categories`, with the permission the owner's declaration
//!   names ([`super::ItemFacts::owner_permission`]), or when the owner's
//!   plugin grants a `view` for this owner (`tap_vocabulary_owner_access`);
//!   by nobody else.
//! - **create**, **update** (`update`, `edit`) and **delete**: `administer
//!   categories`. Otherwise, for a site wide category, the operation's term
//!   permission (`create category terms`, `edit category terms`, `delete
//!   category terms`), as the categories admin admits. For an owned category,
//!   as its owner's routes admit: never the anonymous visitor; a Deny from the
//!   owner's plugin denies; its Grant allows; otherwise the owner's declared
//!   permission.
//! - Any other operation is denied.
//! - First of all, as for content: an item whose stage cannot be found is
//!   denied, and one on an Internal stage is denied to the anonymous visitor.
//!   (Tag items are Live only.)
//!
//! [`super::AccessFacts::plugins`] holds the answer of the owner's plugin, for
//! a tag of an owned category: a Grant only when it named this owner, a Deny
//! when it refused, did not know the owner or could not be asked, Neutral
//! otherwise. A viewer whose credential is narrower than their account is
//! opened nothing by a plugin: the caller leaves the Grant out, and a Deny in.
//!
//! The same rule is in the Lean model (`verification/Trovato/Access.lean`).
//! It is not in the site rule's SQL ([`super::sql::site_rule_sql`]), which
//! admits no tag row: nothing lists tag items yet, and an owned category's
//! view needs its owner's answer.

use super::decide::{
    AccessDecision, AccessFacts, AccessStep, PluginVerdict, ViewerFacts, has_permission,
    stage_is_internal,
};

/// Administers every category and its tags.
pub const ADMINISTER_CATEGORIES: &str = "administer categories";
/// Create tags of a site wide category, without `administer categories`.
pub const CREATE_TERMS: &str = "create category terms";
/// Edit tags of a site wide category.
pub const EDIT_TERMS: &str = "edit category terms";
/// Delete tags of a site wide category.
pub const DELETE_TERMS: &str = "delete category terms";

/// The term permission of `operation` on a site wide category, if it has one.
pub fn term_permission(operation: &str) -> Option<&'static str> {
    match operation {
        "create" => Some(CREATE_TERMS),
        "update" | "edit" => Some(EDIT_TERMS),
        "delete" => Some(DELETE_TERMS),
        _ => None,
    }
}

/// The tag step: what the tag rule decides `facts.operation` on a tag item
/// for the viewer. Run in place of the Kind step's deny for kind tag, after
/// the administrator bypass.
pub fn step_tag(facts: &AccessFacts) -> AccessDecision {
    let viewer: &ViewerFacts = &facts.viewer;
    if facts.stage.is_missing() || (stage_is_internal(&facts.stage) && !viewer.authenticated) {
        return AccessDecision::deny(AccessStep::TagDeny);
    }
    let held = |p: &str| has_permission(viewer, p);
    let owned = facts.item.tag_owned;
    if facts.operation == "view" {
        // Every tag of today is published; one an import stored unpublished
        // is for the category administrators alone.
        return if !facts.item.published {
            if held(ADMINISTER_CATEGORIES) {
                AccessDecision::allow(AccessStep::TagAdminister)
            } else {
                AccessDecision::deny(AccessStep::TagDeny)
            }
        } else if !owned {
            AccessDecision::allow(AccessStep::TagSiteWide)
        } else if held(ADMINISTER_CATEGORIES) {
            AccessDecision::allow(AccessStep::TagAdminister)
        } else if facts.item.owner_permission {
            AccessDecision::allow(AccessStep::TagOwnerPermission)
        } else if facts.plugins.contains(&PluginVerdict::Grant) {
            AccessDecision::allow(AccessStep::TagOwnerGrant)
        } else {
            AccessDecision::deny(AccessStep::TagDeny)
        };
    }
    let Some(term) = term_permission(&facts.operation) else {
        return AccessDecision::deny(AccessStep::TagDeny);
    };
    if held(ADMINISTER_CATEGORIES) {
        return AccessDecision::allow(AccessStep::TagAdminister);
    }
    if !owned {
        return if held(term) {
            AccessDecision::allow(AccessStep::TagTermPermission)
        } else {
            AccessDecision::deny(AccessStep::TagDeny)
        };
    }
    if !viewer.authenticated {
        AccessDecision::deny(AccessStep::TagDeny)
    } else if facts.plugins.contains(&PluginVerdict::Deny) {
        AccessDecision::deny(AccessStep::TagOwnerDeny)
    } else if facts.plugins.contains(&PluginVerdict::Grant) {
        AccessDecision::allow(AccessStep::TagOwnerGrant)
    } else if facts.item.owner_permission {
        AccessDecision::allow(AccessStep::TagOwnerPermission)
    } else {
        AccessDecision::deny(AccessStep::TagDeny)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::decide::StageFacts;
    use crate::access::decide::{GroupAccessFacts, ItemFacts, decide_item_access};
    use uuid::Uuid;

    fn facts(operation: &str, perms: &[&str], authenticated: bool, owned: bool) -> AccessFacts {
        AccessFacts {
            operation: operation.to_string(),
            viewer: ViewerFacts {
                id: Uuid::from_u128(7),
                authenticated,
                admin: false,
                background: false,
                permissions: perms.iter().map(|s| s.to_string()).collect(),
                site_roles: Vec::new(),
            },
            item: ItemFacts {
                id: Uuid::from_u128(1),
                item_type: "tag".to_string(),
                author_id: Uuid::from_u128(7),
                published: true,
                kind: crate::content::kind::TAG_CODE,
                used_by_viewable: false,
                host_viewable: false,
                tag_owned: owned,
                owner_permission: false,
                menu_permission: None,
                target_viewable: false,
                original: None,
                tile_permission: None,
                account_active: false,
            },
            stage: StageFacts::live(),
            groups: GroupAccessFacts::none(),
            plugins: Vec::new(),
        }
    }

    #[test]
    fn a_site_wide_tag_is_seen_by_anyone_and_written_by_the_term_permissions() {
        assert!(decide_item_access(&facts("view", &[], false, false)).allowed);
        for (op, perm) in [
            ("create", CREATE_TERMS),
            ("update", EDIT_TERMS),
            ("edit", EDIT_TERMS),
            ("delete", DELETE_TERMS),
        ] {
            assert!(decide_item_access(&facts(op, &[perm], true, false)).allowed);
            assert!(decide_item_access(&facts(op, &[ADMINISTER_CATEGORIES], true, false)).allowed);
            assert!(!decide_item_access(&facts(op, &["edit any content"], true, false)).allowed);
        }
        assert!(
            !decide_item_access(&facts("publish", &[ADMINISTER_CATEGORIES], true, false)).allowed
        );
    }

    #[test]
    fn an_owned_tag_asks_its_owner() {
        let mut f = facts("view", &["view any content"], true, true);
        assert!(!decide_item_access(&f).allowed);
        f.plugins = vec![PluginVerdict::Grant];
        assert_eq!(decide_item_access(&f).step, AccessStep::TagOwnerGrant);
        let mut f = facts("update", &[], true, true);
        f.item.owner_permission = true;
        assert!(decide_item_access(&f).allowed);
        f.plugins = vec![PluginVerdict::Deny];
        assert_eq!(decide_item_access(&f).step, AccessStep::TagOwnerDeny);
        let mut f = facts("update", &[ADMINISTER_CATEGORIES], true, true);
        f.plugins = vec![PluginVerdict::Deny];
        assert!(
            decide_item_access(&f).allowed,
            "administer categories admits"
        );
        let mut f = facts("delete", &[], false, true);
        f.plugins = vec![PluginVerdict::Grant];
        assert!(
            !decide_item_access(&f).allowed,
            "never the anonymous visitor"
        );
    }
}
