//! The comment rule (BG11 part 8): how a comment item (kind
//! [`crate::content::kind::COMMENT_CODE`]) is decided, in place of the Kind
//! step's deny. It is the rule the comments of the `comment` table have.
//!
//! A comment item is decided by this rule alone. No content grant (`view any
//! content`, `edit any content`, `{op} any {type}`), no group of its own and
//! no `tap_item_access` answer reaches it; its host's do, through the host:
//!
//! - **view**: the viewer may view the item it is on
//!   ([`super::ItemFacts::host_viewable`], false too for a reply whose comment
//!   above is deleted), and it is published, or the viewer is its signed in author, or holds `administer comments`. No plugin is
//!   asked, as the comment routes ask none.
//! - **any other operation**: a plugin's Deny from `tap_comment_access`
//!   denies; otherwise a plugin's Grant allows; otherwise the permissions
//!   decide:
//!   - **edit** (`edit`, `update`): `edit own comments` for its signed in
//!     author, `administer comments`, or `edit any comment`.
//!   - **delete**: `delete own comments` for its signed in author,
//!     `administer comments`, or `delete any comment`.
//!   - **create**: `post comments`.
//!   - any other is denied.
//! - First of all, as for content: an item whose stage cannot be found is
//!   denied, and one on an Internal stage is denied to the anonymous visitor.
//!   (Comment items are Live only for now.)
//!
//! [`super::AccessFacts::plugins`] holds the `tap_comment_access` answers of a
//! comment item. [`super::PluginVerdict::GrantUnpublished`] is the item tap's
//! word and counts for nothing here. A viewer whose credential is narrower
//! than their account is opened nothing by a plugin: the caller leaves the
//! Grants out of the facts, and a Deny in.
//!
//! The same rule is in the Lean model (`verification/Trovato/Access.lean`).
//! It is not in the site rule's SQL ([`super::sql::site_rule_sql`]), which
//! admits no comment row: a listing of content never shows a comment. A thread,
//! the moderation list and a listing of the kind `comment` alone ask this
//! rule, the last one row by row over a batch.

use super::decide::{
    AccessDecision, AccessFacts, AccessStep, PluginVerdict, StageFacts, ViewerFacts,
    has_permission, stage_is_internal,
};

/// See, edit and delete every comment of an item one may view.
pub const ADMINISTER_COMMENTS: &str = "administer comments";
/// Post a comment.
pub const POST_COMMENTS: &str = "post comments";
/// Edit the comments one wrote.
pub const EDIT_OWN_COMMENTS: &str = "edit own comments";
/// Delete the comments one wrote.
pub const DELETE_OWN_COMMENTS: &str = "delete own comments";
/// Edit any comment: no plugin declares it, and a site that granted it by
/// hand keeps it.
pub const EDIT_ANY_COMMENT: &str = "edit any comment";
/// Delete any comment, as [`EDIT_ANY_COMMENT`].
pub const DELETE_ANY_COMMENT: &str = "delete any comment";

/// Whether `viewer` may post a comment on an item that takes them: the site
/// administrator, or a holder of `post comments`. The comment routes ask no
/// plugin about a new comment, and neither does this.
pub fn may_post_comment(viewer: &ViewerFacts) -> bool {
    viewer.admin || has_permission(viewer, POST_COMMENTS)
}

/// The comment step: what the comment rule decides `facts.operation` on a
/// comment item for the viewer. Run in place of the Kind step's deny for kind
/// comment, after the administrator bypass.
pub fn step_comment(facts: &AccessFacts) -> AccessDecision {
    let viewer = &facts.viewer;
    if matches!(facts.stage, StageFacts::Missing)
        || (stage_is_internal(&facts.stage) && !viewer.authenticated)
    {
        return AccessDecision::deny(AccessStep::CommentDeny);
    }
    let held = |p: &str| has_permission(viewer, p);
    let own = viewer.is_author(facts.item.author_id);
    if facts.operation == "view" {
        return if !facts.item.host_viewable {
            AccessDecision::deny(AccessStep::CommentDeny)
        } else if facts.item.published {
            AccessDecision::allow(AccessStep::CommentPublished)
        } else if own {
            AccessDecision::allow(AccessStep::CommentOwn)
        } else if held(ADMINISTER_COMMENTS) {
            AccessDecision::allow(AccessStep::CommentAdminister)
        } else {
            AccessDecision::deny(AccessStep::CommentDeny)
        };
    }
    if facts.plugins.contains(&PluginVerdict::Deny) {
        return AccessDecision::deny(AccessStep::CommentPluginDeny);
    }
    if facts.plugins.contains(&PluginVerdict::Grant) {
        return AccessDecision::allow(AccessStep::CommentPluginGrant);
    }
    let (own_permission, any) = match facts.operation.as_str() {
        "edit" | "update" => (EDIT_OWN_COMMENTS, EDIT_ANY_COMMENT),
        "delete" => (DELETE_OWN_COMMENTS, DELETE_ANY_COMMENT),
        "create" if held(POST_COMMENTS) => {
            return AccessDecision::allow(AccessStep::CommentCreate);
        }
        _ => return AccessDecision::deny(AccessStep::CommentDeny),
    };
    if own && held(own_permission) {
        AccessDecision::allow(AccessStep::CommentOwn)
    } else if held(ADMINISTER_COMMENTS) {
        AccessDecision::allow(AccessStep::CommentAdminister)
    } else if held(any) {
        AccessDecision::allow(AccessStep::CommentAny)
    } else {
        AccessDecision::deny(AccessStep::CommentDeny)
    }
}
