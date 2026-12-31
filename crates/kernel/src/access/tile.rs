//! The tile rule (BG15 part 13): how a tile item (kind
//! [`crate::content::kind::TILE_CODE`]) is decided outside rendering, in place
//! of the Kind step's deny.
//!
//! A tile item is drawn in a theme's region when it is published and its
//! placement's conditions hold for the page and the viewer
//! ([`crate::services::tile::render_tile_item_html`]). Anywhere else (the JSON
//! API, MCP, `item-api.get-item`, a gather that lists tiles) the role and
//! audience conditions that would decide it are on the placement, not the
//! item, so only the people who may open the site's tile screens here may see
//! it:
//!
//! - **view, create, update** (`update`, `edit`) and **delete**: the site
//!   administrator (step 1), or a holder of the one permission that opens
//!   the tile screens where the request is
//!   ([`crate::services::tile_edit::permission_here`]): `administer site
//!   tiles` on a hosted site's own host, `administer site` on the network's
//!   host and a single site. The caller reads it into
//!   [`super::ItemFacts::tile_permission`], and reads none for a tile of a
//!   site the request is not on, which this rule then opens to nobody.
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

/// The permissions that open a site's tile screens, one on each kind of host.
pub const MANAGE_TILES: [&str; 2] = [ADMINISTER_SITE_TILES, ADMINISTER_SITE];

/// The operations the tile rule can allow.
pub const TILE_OPERATIONS: [&str; 5] = ["view", "create", "update", "edit", "delete"];

/// Whether `viewer` sees and changes every tile item of the site the request
/// is on, outside rendering: the site administrator, or a holder of the
/// permission that opens the tile screens here
/// ([`crate::services::tile_edit::permission_here`]).
pub fn manages_tiles_here(viewer: &ViewerFacts) -> bool {
    viewer.admin || has_permission(viewer, crate::services::tile_edit::permission_here())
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
    if !TILE_OPERATIONS.contains(&facts.operation.as_str()) {
        return AccessDecision::deny(AccessStep::TileDeny);
    }
    // No permission named: a tile of another site, or one whose site could
    // not be read. It is nobody's. One named is one of the two that open
    // tile screens, so no other fact can open a tile.
    match &facts.item.tile_permission {
        Some(permission)
            if MANAGE_TILES.contains(&permission.as_str())
                && has_permission(viewer, permission) =>
        {
            AccessDecision::allow(AccessStep::TileAdminister)
        }
        _ => AccessDecision::deny(AccessStep::TileDeny),
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap freely.
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::access::decide::{GroupAccessFacts, ItemFacts, StageVisibilityFact};
    use uuid::Uuid;

    fn facts(operation: &str, perms: &[&str], here: Option<&str>) -> AccessFacts {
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
                tag_owned: false,
                owner_permission: false,
                menu_permission: None,
                target_viewable: false,
                original: None,
                tile_permission: here.map(str::to_string),
                account_active: false,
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
    fn only_the_tile_screens_permission_here_opens_a_tile() {
        for op in TILE_OPERATIONS {
            for here in MANAGE_TILES {
                assert!(
                    step_tile(&facts(op, &[here], Some(here))).allowed,
                    "{op} {here}"
                );
                // The other host's permission does not open this host's tiles.
                let other = MANAGE_TILES.iter().find(|p| **p != here).unwrap();
                assert!(
                    !step_tile(&facts(op, &[other], Some(here))).allowed,
                    "{op} {other} where {here} opens the tile screens"
                );
                for p in [
                    "access content",
                    "view any content",
                    "edit any content",
                    "administer content",
                    "administer media",
                ] {
                    assert!(!step_tile(&facts(op, &[p], Some(here))).allowed, "{op} {p}");
                }
            }
            // A tile of a site the request is not on is nobody's.
            assert!(!step_tile(&facts(op, &MANAGE_TILES, None)).allowed, "{op}");
        }
        assert!(
            !step_tile(&facts(
                "publish",
                &[ADMINISTER_SITE_TILES],
                Some(ADMINISTER_SITE_TILES)
            ))
            .allowed
        );
    }
}
