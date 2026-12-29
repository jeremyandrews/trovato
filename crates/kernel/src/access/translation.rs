//! The translation rule (BG167): how a translation item (kind
//! [`crate::content::kind::TRANSLATION_CODE`]) is decided, in place of the Kind
//! step's deny.
//!
//! A translation holds the words of another item, the original, in one
//! language, and its rule is about the original. The answers about the original
//! are facts the caller reads with the item check itself ([`OriginalFacts`]), so
//! whatever decides the original (its kind's rule, its groups, its stage, its
//! plugins) decides the translation:
//!
//! - **view**: a published translation is shown to whoever may view the
//!   original; one that is not published to whoever may translate it.
//! - **create, edit, update**: whoever may translate the original
//!   ([`translation_write`]): they may edit it, or it is content, they may view
//!   it, and they hold `translate content`.
//! - **delete**, for good: whoever may delete the original. Taking a translation
//!   off the site is an update: its words stay in its history.
//! - Any other operation is denied.
//! - First of all, as for content: an item whose stage cannot be found is
//!   denied, and one on an Internal stage is denied to the anonymous visitor.
//!   (A translation is always on its original's stage.)
//!
//! No content grant (`view any content`, `edit any translation`), no group, no
//! plugin's `tap_item_access` answer and no authorship reaches the translation
//! itself: "own" is about the original's author.
//!
//! The same rule is in the Lean model (`verification/Trovato/Access.lean`). It
//! is not in the site rule's SQL ([`super::sql::site_rule_sql`]), which admits
//! no translation row: a gather that lists translations asks this rule.

use super::decide::{
    AccessDecision, AccessFacts, AccessStep, OriginalFacts, StageFacts, ViewerFacts,
    has_permission, stage_is_internal,
};

/// Translate content one may view.
pub const TRANSLATE_CONTENT: &str = "translate content";

/// The operations that write a translation's words.
pub const TRANSLATION_WRITES: [&str; 3] = ["create", "edit", "update"];

/// Whether `viewer` may translate `original`: they may edit it, or it is content
/// they may view and they hold [`TRANSLATE_CONTENT`]. That permission is a
/// content grant, which no other kind's rule lets in.
pub fn translation_write(viewer: &ViewerFacts, original: &OriginalFacts) -> AccessDecision {
    if original.editable {
        AccessDecision::allow(AccessStep::TranslationEdit)
    } else if original.content && original.viewable && has_permission(viewer, TRANSLATE_CONTENT) {
        AccessDecision::allow(AccessStep::TranslationTranslate)
    } else {
        AccessDecision::deny(AccessStep::TranslationDeny)
    }
}

/// The translation step: what the translation rule decides `facts.operation`
/// on a translation item for the viewer. Run in place of the Kind step's deny
/// for kind translation, after the administrator bypass.
pub fn step_translation(facts: &AccessFacts) -> AccessDecision {
    let deny = AccessDecision::deny(AccessStep::TranslationDeny);
    if matches!(facts.stage, StageFacts::Missing)
        || (stage_is_internal(&facts.stage) && !facts.viewer.authenticated)
    {
        return deny;
    }
    let Some(original) = &facts.item.original else {
        return deny;
    };
    let op = facts.operation.as_str();
    if op == "view" && facts.item.published && original.viewable {
        AccessDecision::allow(AccessStep::TranslationPublished)
    } else if op == "view" || TRANSLATION_WRITES.contains(&op) {
        translation_write(&facts.viewer, original)
    } else if op == "delete" && original.deletable {
        AccessDecision::allow(AccessStep::TranslationDelete)
    } else {
        deny
    }
}
