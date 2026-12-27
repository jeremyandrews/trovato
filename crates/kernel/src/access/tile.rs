//! The tile rule (BG15 part 13): how a tile item (kind
//! [`crate::content::kind::TILE_CODE`]) is decided outside rendering, in place
//! of the Kind step's deny.
//!
//! A tile item is drawn in a theme's region when it is published and its
//! placement's conditions hold for the page and the viewer
//! ([`crate::services::tile::render_tile_item_html`]). Anywhere else (the JSON
//! API, MCP, `item-api.get-item`, a gather that lists tiles) the role and
//! audience conditions that would decide it are on the placement, not the
//! item, so only the people who may open the site's tile screens may see it:
//!
//! - **view, create, update** (`update`, `edit`) and **delete**: the site
//!   administrator (step 1), or a holder of the permission that opens the
//!   tile screens where the request is: `administer site tiles` on a hosted
//!   site's own host, `administer site` on the network's host and on a single
//!   site. The rule reads either; the viewer's facts hold only the one that
//!   counts here ([`opens_no_tile_screen_here`]).
//! - Any other operation is denied.
//! - First of all, as for content: an item whose stage cannot be found is
//!   denied, and one on an Internal stage is denied to the anonymous visitor.
//!
//! No content grant (`access content`, `view any content`, `{op} any {type}`),
//! no group, no plugin's `tap_item_access` answer and no stage reaches it.
//!
//! The same rule is in SQL ([`super::sql::site_rule_sql`]) and in the Lean
//! model (`verification/Trovato/Access.lean`), with the theorem
//! `tile_visible_only_if`.

use super::decide::{
    AccessDecision, AccessFacts, AccessStep, StageFacts, ViewerFacts, has_permission,
    stage_is_internal,
};

/// The permission that opens a hosted site's own tile screens on its own
/// host ([`crate::services::tile_edit::ADMINISTER_SITE_TILES`]).
pub const ADMINISTER_SITE_TILES: &str = crate::services::tile_edit::ADMINISTER_SITE_TILES;

/// The permission that opens the network's and a single site's tile screens.
pub const ADMINISTER_SITE: &str = "administer site";

/// The permissions that see and change every tile item of the site.
pub const MANAGE_TILES: [&str; 2] = [ADMINISTER_SITE_TILES, ADMINISTER_SITE];

/// Whether `viewer` sees and changes every tile item of the site outside
/// rendering: the site administrator, or a holder of one of
/// [`MANAGE_TILES`].
pub fn manages_tiles(viewer: &ViewerFacts) -> bool {
    viewer.admin || MANAGE_TILES.iter().any(|p| has_permission(viewer, p))
}

/// Whether `permission` is the tile permission that opens no tile screen
/// where the request is: `administer site tiles` on the network's host and
/// on a single site, `administer site` on a hosted site's own host
/// ([`crate::services::tile_edit::permission_here`]). The viewer's facts
/// ([`super::ViewerFacts::of`]) leave it out, so the tile rule, which reads
/// either, opens a tile item to exactly the people the tile screens open to
/// here. Neither permission is read by any other rule.
pub fn opens_no_tile_screen_here(permission: &str) -> bool {
    MANAGE_TILES.contains(&permission)
        && permission != crate::services::tile_edit::permission_here()
}

/// The tile step: what the tile rule decides `facts.operation` on a tile item
/// for the viewer. Run in place of the Kind step's deny for kind tile, after
/// the administrator bypass.
pub fn step_tile(facts: &AccessFacts) -> AccessDecision {
    let viewer = &facts.viewer;
    // The stage step holds for tiles as for content. (Tile items are Live
    // only until tiles in stages.)
    if matches!(facts.stage, StageFacts::Missing)
        || (stage_is_internal(&facts.stage) && !viewer.authenticated)
    {
        return AccessDecision::deny(AccessStep::TileDeny);
    }
    match facts.operation.as_str() {
        "view" | "create" | "update" | "edit" | "delete"
            if MANAGE_TILES.iter().any(|p| has_permission(viewer, p)) =>
        {
            AccessDecision::allow(AccessStep::TileAdminister)
        }
        _ => AccessDecision::deny(AccessStep::TileDeny),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::decide::{GroupAccessFacts, ItemFacts, StageVisibilityFact};
    use uuid::Uuid;

    fn facts(operation: &str, perms: &[&str]) -> AccessFacts {
        AccessFacts {
            viewer: ViewerFacts {
                id: Uuid::from_u128(7),
                authenticated: true,
                admin: false,
                background: false,
                permissions: perms.iter().map(|s| s.to_string()).collect(),
                site_roles: Vec::new(),
            },
            item: ItemFacts {
                id: Uuid::from_u128(9),
                item_type: "basic".to_string(),
                author_id: Uuid::from_u128(7),
                published: true,
                kind: crate::content::kind::TILE_CODE,
                used_by_viewable: false,
                host_viewable: false,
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
    fn only_the_tile_screens_permissions_open_a_tile() {
        for op in ["view", "create", "update", "edit", "delete"] {
            for p in MANAGE_TILES {
                assert!(step_tile(&facts(op, &[p])).allowed, "{op} {p}");
            }
            for p in [
                "access content",
                "view any content",
                "edit any content",
                "administer content",
                "administer media",
            ] {
                assert!(!step_tile(&facts(op, &[p])).allowed, "{op} {p}");
            }
        }
        assert!(!step_tile(&facts("publish", &[ADMINISTER_SITE_TILES])).allowed);
    }
}
