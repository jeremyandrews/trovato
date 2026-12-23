//! The media rule (BG15 part 4): how a media item (kind
//! [`crate::content::kind::MEDIA_CODE`]) is decided, in place of the Kind
//! step's deny.
//!
//! A media item is decided by this rule alone. No content grant (`view any
//! content`, `edit any content`, `{op} any {type}`), no group, no plugin's
//! `tap_item_access` answer and no stage reaches it:
//!
//! - **view**: `administer media`; `access media overview` or `edit any
//!   media`, which see every media item of the site, published or not; its
//!   signed in author; or an item the viewer may view uses it
//!   ([`super::ItemFacts::used_by_viewable`]), whatever the media item's
//!   status.
//! - **update** (`update`, `edit`): `administer media`, `edit any media`, or
//!   `edit own media` for its signed in author.
//! - **delete**: `administer media`, `delete any media`, or `delete own
//!   media` for its signed in author. Whether a used media item may then be
//!   deleted is the delete's own check, not this rule's.
//! - **create**: `administer media` or `create media`.
//! - Any other operation is denied.
//! - First of all, as for content: an item whose stage cannot be found is
//!   denied, and one on an Internal stage is denied to the anonymous visitor.
//!
//! "The media the viewer may use" (the library, the browse API, the picker)
//! is the view rule without its used by branch: [`may_use_sql`].
//!
//! The same rule is in SQL ([`super::sql::site_rule_sql`]) and in the Lean
//! model (`verification/Trovato/Access.lean`).

use super::decide::{
    AccessDecision, AccessFacts, AccessStep, StageFacts, ViewerFacts, has_permission,
    stage_is_internal,
};

/// See and edit every media item, and everything the other media
/// permissions grant.
pub const ADMINISTER_MEDIA: &str = "administer media";
/// See every media item of the site: the library and the picker.
pub const ACCESS_MEDIA_OVERVIEW: &str = "access media overview";
/// Create media items of any type.
pub const CREATE_MEDIA: &str = "create media";
/// Edit the media items one uploaded.
pub const EDIT_OWN_MEDIA: &str = "edit own media";
/// Edit, and so see, every media item.
pub const EDIT_ANY_MEDIA: &str = "edit any media";
/// Delete the media items one uploaded.
pub const DELETE_OWN_MEDIA: &str = "delete own media";
/// Delete any media item.
pub const DELETE_ANY_MEDIA: &str = "delete any media";
/// Add and edit media types and their fields.
pub const ADMINISTER_MEDIA_TYPES: &str = "administer media types";

/// The permissions that see every media item of the site, published or not.
pub const SEE_ALL_MEDIA: [&str; 3] = [ADMINISTER_MEDIA, ACCESS_MEDIA_OVERVIEW, EDIT_ANY_MEDIA];

/// Whether `viewer` sees every media item of the site: the site
/// administrator, or a holder of one of [`SEE_ALL_MEDIA`].
pub fn sees_all_media(viewer: &ViewerFacts) -> bool {
    viewer.admin || SEE_ALL_MEDIA.iter().any(|p| has_permission(viewer, p))
}

/// The media step: what the media rule decides `facts.operation` on a media
/// item for the viewer. Run in place of the Kind step's deny for kind media,
/// after the administrator bypass.
pub fn step_media(facts: &AccessFacts) -> AccessDecision {
    let viewer = &facts.viewer;
    // The stage step holds for media as for content: a stage that cannot be
    // found never opens an item, nor an Internal one to the anonymous
    // visitor. (Media items are Live only until the stage work.)
    if matches!(facts.stage, StageFacts::Missing)
        || (stage_is_internal(&facts.stage) && !viewer.authenticated)
    {
        return AccessDecision::deny(AccessStep::MediaDeny);
    }
    let held = |p: &str| has_permission(viewer, p);
    let own = viewer.is_author(facts.item.author_id);
    let (any, own_permission) = match facts.operation.as_str() {
        "view" => {
            return if held(ADMINISTER_MEDIA) {
                AccessDecision::allow(AccessStep::MediaAdminister)
            } else if held(ACCESS_MEDIA_OVERVIEW) || held(EDIT_ANY_MEDIA) {
                AccessDecision::allow(AccessStep::MediaAny)
            } else if own {
                AccessDecision::allow(AccessStep::MediaOwn)
            } else if facts.item.used_by_viewable {
                AccessDecision::allow(AccessStep::MediaUsedBy)
            } else {
                AccessDecision::deny(AccessStep::MediaDeny)
            };
        }
        "create" => {
            return if held(ADMINISTER_MEDIA) {
                AccessDecision::allow(AccessStep::MediaAdminister)
            } else if held(CREATE_MEDIA) {
                AccessDecision::allow(AccessStep::MediaCreate)
            } else {
                AccessDecision::deny(AccessStep::MediaDeny)
            };
        }
        "update" | "edit" => (EDIT_ANY_MEDIA, EDIT_OWN_MEDIA),
        "delete" => (DELETE_ANY_MEDIA, DELETE_OWN_MEDIA),
        _ => return AccessDecision::deny(AccessStep::MediaDeny),
    };
    if held(ADMINISTER_MEDIA) {
        AccessDecision::allow(AccessStep::MediaAdminister)
    } else if held(any) {
        AccessDecision::allow(AccessStep::MediaAny)
    } else if own && held(own_permission) {
        AccessDecision::allow(AccessStep::MediaOwn)
    } else {
        AccessDecision::deny(AccessStep::MediaDeny)
    }
}

/// "The media the viewer may use", as SQL over the `item` row, as
/// [`may_use_sql`] builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MayUse {
    sql: String,
    reads_author: bool,
}

impl MayUse {
    /// The expression.
    pub fn as_sql(&self) -> &str {
        &self.sql
    }

    /// Whether the expression reads the author placeholder, so its caller
    /// must bind the viewer's id there.
    pub fn reads_author(&self) -> bool {
        self.reads_author
    }
}

/// The media the viewer may use (the library, the browse API and the
/// picker): every media item, published or not, for the site administrator
/// and a holder of `administer media`, `access media overview` or `edit any
/// media`; for any other signed in person, the media items they uploaded;
/// for anyone else, none. The view rule without its used by branch, so every
/// media item a viewer may use they may also view.
///
/// Constant text but for the viewer's id at `author_param` (such as `$2`),
/// which the caller binds when [`MayUse::reads_author`]. The tenant filter
/// is the caller's, as on every statement over `item`.
pub fn may_use_sql(viewer: &ViewerFacts, author_param: &str) -> MayUse {
    let media = crate::content::kind::media_predicate_qualified();
    if sees_all_media(viewer) {
        MayUse {
            sql: media.to_string(),
            reads_author: false,
        }
    } else if viewer.signed_in_person() {
        MayUse {
            sql: format!("({media} AND item.author_id = {author_param})"),
            reads_author: true,
        }
    } else {
        MayUse {
            sql: "FALSE".to_string(),
            reads_author: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn viewer(authenticated: bool, perms: &[&str]) -> ViewerFacts {
        ViewerFacts {
            id: Uuid::from_u128(7),
            authenticated,
            admin: false,
            background: false,
            permissions: perms.iter().map(|s| s.to_string()).collect(),
            site_roles: Vec::new(),
        }
    }

    #[test]
    fn the_three_that_see_all_media_see_every_media_item() {
        for p in SEE_ALL_MEDIA {
            let rule = may_use_sql(&viewer(true, &[p]), "$2");
            assert_eq!(rule.as_sql(), "item.kind = 5", "{p}");
            assert!(!rule.reads_author());
        }
    }

    #[test]
    fn anyone_else_signed_in_uses_their_own_and_the_anonymous_none() {
        let own = may_use_sql(&viewer(true, &["view any content"]), "$2");
        assert_eq!(own.as_sql(), "(item.kind = 5 AND item.author_id = $2)");
        assert!(own.reads_author());
        let anonymous = may_use_sql(&viewer(false, &["access content"]), "$2");
        assert_eq!(anonymous.as_sql(), "FALSE");
        let mut background = viewer(true, &[]);
        background.background = true;
        assert_eq!(may_use_sql(&background, "$2").as_sql(), "FALSE");
    }
}
