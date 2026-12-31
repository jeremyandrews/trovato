//! The menu link rule (BG15 part 18): how a menu link item (kind
//! [`crate::content::kind::MENU_LINK_CODE`]) is decided, in place of the Kind
//! step's deny.
//!
//! A menu link is decided by this rule alone. No content grant (`view any
//! content`, `edit any menu_link`, `create menu_link content`), no group, no
//! plugin's `tap_item_access` answer and no authorship reaches it:
//!
//! - **view**: the viewer may change the menus of the link's site, or the link
//!   is enabled (published), on Live, and they may follow it: they may view the item
//!   it names, or nothing the kernel knows closes its path to them
//!   ([`crate::menu::navigation::viewer_may_follow`]).
//! - **create, edit, update, delete**: the viewer may change the menus of the
//!   link's site.
//! - Any other operation is denied.
//! - First of all, as for content: an item whose stage cannot be found is
//!   denied, and one on an Internal stage is denied to the anonymous visitor.
//!   A link on any other stage is one that is not published yet: only the people
//!   who may change the menus see it, and nobody else its title.
//!
//! Who may change a site's menus is the holder of one permission, which depends
//! on where the request is ([`crate::services::site_menu::permission_here`]):
//! the caller reads it into [`super::ItemFacts::menu_permission`], and reads
//! none for a link of a site the request is not on, which this rule then opens
//! to nobody. Whether the link may be followed is
//! [`super::ItemFacts::target_viewable`].
//!
//! The same rule is in SQL ([`super::sql::SiteRule::link_sql`]) and in the Lean
//! model (`verification/Trovato/Access.lean`).

use super::decide::{
    AccessDecision, AccessFacts, AccessStep, StageFacts, has_permission, stage_is_internal,
};

/// The operations that change a menu link, which the people who may change the
/// site's menus have, and nobody else.
pub const LINK_WRITES: [&str; 4] = ["create", "edit", "update", "delete"];

/// The menu link step: what the menu link rule decides `facts.operation` on a
/// menu link item for the viewer. Run in place of the Kind step's deny for kind
/// menu link, after the administrator bypass.
pub fn step_link(facts: &AccessFacts) -> AccessDecision {
    let viewer = &facts.viewer;
    if matches!(facts.stage, StageFacts::Missing)
        || (stage_is_internal(&facts.stage) && !viewer.authenticated)
    {
        return AccessDecision::deny(AccessStep::LinkDeny);
    }
    let view = facts.operation == "view";
    if !view && !LINK_WRITES.contains(&facts.operation.as_str()) {
        return AccessDecision::deny(AccessStep::LinkDeny);
    }
    // No permission named: a link of another site, or one whose site could not
    // be read. It is nobody's.
    let Some(permission) = &facts.item.menu_permission else {
        return AccessDecision::deny(AccessStep::LinkDeny);
    };
    if has_permission(viewer, permission) {
        AccessDecision::allow(AccessStep::LinkAdminister)
    } else if view && facts.item.published && facts.item.target_viewable && facts.stage.is_live() {
        AccessDecision::allow(AccessStep::LinkFollow)
    } else {
        AccessDecision::deny(AccessStep::LinkDeny)
    }
}
