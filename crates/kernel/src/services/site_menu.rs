//! The `main` menu every site starts with (BG79).
//!
//! A hosted site is made with a `main` menu of its own: Home, and the posts'
//! page where the site runs `trovato_blog`. A `menu` tile in the `navigation`
//! region draws it, and the site remembers that tile's name
//! ([`crate::theme::default_tiles::PLACED_KEY`]), so a page knows its header
//! draws no main menu ([`super::standard_menus::settle`]), wherever the owner
//! has since put the tile. What the seed is, is the database function
//! `seed_site_main_menu`,
//! which the migration that gave the existing sites theirs also called.
//!
//! The menu is the site's from then on. Nothing puts a link or the tile back,
//! and a config import that brings the site's own `main` links takes the
//! seeded ones' place ([`Replacement`]), drawn in the header as such a menu
//! always was unless the import brings a tile for it.
//!
//! A single site is given nothing: without a `main` menu its header draws the
//! plugins' entries, as it always has.

use std::collections::HashSet;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::middleware::TenantResolution;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::models::tile::Tile;
use crate::models::tile_store::{self, tiles_sql};
use crate::models::{MenuLink, SiteConfig};
use crate::services::standard_menus;
use crate::theme::default_tiles::{PLACED_KEY, lock_names};

/// The permission that edits a hosted site's own menus, on its own host.
/// Every site's `owner` role is seeded with it.
pub const ADMINISTER_SITE_MENUS: &str = "administer site menus";

/// The permission that edits the menus of the network's own site, on the
/// network host, and of a single site. No role of a hosted site holds it.
pub const ADMINISTER_MENUS: &str = "administer menus";

/// The permission that opens the menu screens here: the network's on the
/// network host and a single site, the site's own on a site's own host.
pub fn permission_here() -> &'static str {
    if crate::services::people::site().is_some() {
        ADMINISTER_SITE_MENUS
    } else {
        ADMINISTER_MENUS
    }
}

/// The `site_config` key saying the main site was offered its menu, so a
/// server that starts later does not give it back to an owner who emptied it.
pub const MAIN_SITE_KEY: &str = "main_menu_seeded";

/// The machine name of the tile that draws the seeded menu.
const TILE_NAME: &str = "main_menu";

/// Give `site` its first `main` menu and the tile that draws it, inside the
/// caller's transaction. Answers whether it did: a site with a `main` menu
/// keeps it. The caller invalidates the menus once the transaction commits.
pub(crate) async fn seed_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    site: Uuid,
) -> Result<bool> {
    lock_names(tx, site).await?;
    // On a schema from before the migration that made the function, that
    // migration gives this site its menu with every other.
    let known: bool =
        sqlx::query_scalar("SELECT to_regprocedure('seed_site_main_menu(uuid)') IS NOT NULL")
            .fetch_one(&mut **tx)
            .await
            .context("failed to look for the main menu's seed")?;
    if !known {
        return Ok(false);
    }
    sqlx::query_scalar("SELECT seed_site_main_menu($1)")
        .bind(site)
        .fetch_one(&mut **tx)
        .await
        .context("failed to give the site its main menu")
}

/// Give the main site of a hosted network its first `main` menu, once in its
/// life: the first server to start does, and a main site that has a menu then
/// is only recorded as asked. Nothing on an install that hosts no sites.
pub async fn seed_main_site(pool: &PgPool, mode: TenantResolution) -> Result<()> {
    if mode != TenantResolution::Host
        || SiteConfig::get_own_for_tenant(pool, MAIN_SITE_KEY, DEFAULT_TENANT_ID)
            .await?
            .is_some()
    {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    // Two servers starting at once: the second reads what the first recorded.
    lock_names(&mut tx, DEFAULT_TENANT_ID).await?;
    if SiteConfig::get_own_for_tenant(&mut *tx, MAIN_SITE_KEY, DEFAULT_TENANT_ID)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let seeded = seed_in(&mut tx, DEFAULT_TENANT_ID).await?;
    SiteConfig::set_in(&mut *tx, MAIN_SITE_KEY, json!(true), DEFAULT_TENANT_ID).await?;
    tx.commit().await?;
    if seeded {
        crate::menu::invalidate_config_menus();
        tracing::info!("gave the main site its main menu");
    }
    Ok(())
}

/// Whether a tile of this type and config draws the `main` menu itself.
fn draws_main_menu(tile_type: &str, config: &Value) -> bool {
    tile_type == "menu"
        && standard_menus::menu_of(config) == "main"
        && matches!(standard_menus::display_of(config), "" | "main_nav")
}

/// The standard menus but `main` whose seeded tile this one, brought to a
/// site, takes the place of: the one whose tile's name it has, and one it
/// shows, unless the page template can draw that menu and this tile does not
/// show it as the template's stand in.
fn replaces(tile: &Tile) -> impl Iterator<Item = &'static str> + '_ {
    standard_menus::ALL
        .iter()
        .filter(|menu| menu.menu != "main")
        .filter(move |menu| {
            tile.machine_name == menu.tile
                || (tile.status == 1
                    && (menu.shown_by(&tile.tile_type, &tile.config)
                        || (!menu.in_template
                            && tile.tile_type == "menu"
                            && standard_menus::menu_of(&tile.config) == menu.menu)))
        })
        .map(|menu| menu.tile)
}

/// For a read of the menu links (`models::menu_link_store`) made in no site's
/// scope: `sql` with a condition at the marker `/*SEEDED*/` that leaves out the links other sites were
/// seeded with. Such a read (a page of an install not in `host` mode, an
/// export of the network) is of every tenant's rows, and every site there ever
/// was has a link to `/`: a single site would draw them all, and an export
/// could not be loaded anywhere. In a scope, which already reads one site's
/// rows, the marker is dropped.
pub(crate) fn without_seeded_links(sql: &str) -> String {
    without_seeded(sql, "':main_menu:' || written_path")
}

/// [`without_seeded_links`] for a read of `tile`: every standard menu's tile
/// has an id made of its site and its name (`theme::default_tiles`).
pub(crate) fn without_seeded_tiles(sql: &str) -> String {
    without_seeded(sql, "':' || machine_name")
}

fn without_seeded(sql: &str, key: &str) -> String {
    let condition = if crate::tenant_scope::tenant().is_some() {
        String::new()
    } else {
        format!(
            " AND (tenant_id = '{DEFAULT_TENANT_ID}'::uuid \
             OR id <> md5(tenant_id::text || {key})::uuid)"
        )
    };
    sql.replace("/*SEEDED*/", &condition)
}

/// What a set of links and tiles about to be written to a site brings for its
/// main menu, and so which seeded rows it takes the place of.
#[derive(Debug, Default)]
pub struct Replacement {
    /// Every link and tile the set names, so none of them is taken away.
    kept: HashSet<Uuid>,
    /// The links it brings for the `main` menu.
    links: Vec<Uuid>,
    /// The tiles it brings that draw the menu.
    tiles: Vec<Uuid>,
    /// The tiles it brings that take the place of another standard menu's
    /// seeded one, with that one's name.
    standard: Vec<(Uuid, &'static str)>,
    /// The tiles it brings under the name of one of those the page template can
    /// draw, showing something else: the template draws that menu again.
    others: Vec<(Uuid, &'static str)>,
    /// The site keeps the seeded tile though the links are replaced.
    keeps_tile: bool,
}

impl Replacement {
    /// A set of these new links for the `main` menu and nothing else, drawn by
    /// the tile the site has.
    pub(crate) fn of_main_links(links: impl Iterator<Item = Uuid>) -> Self {
        let links: Vec<Uuid> = links.collect();
        Self {
            kept: links.iter().copied().collect(),
            links,
            keeps_tile: true,
            ..Self::default()
        }
    }

    /// Note a link of the set.
    pub fn link(&mut self, link: &MenuLink) {
        if link.menu_name == "main" && link.stage_id == LIVE_STAGE_ID {
            self.links.push(link.id);
        }
        self.kept.insert(link.id);
        self.kept.extend(link.parent_id);
    }

    /// Note a tile of the set. One that is switched off draws nothing.
    pub fn tile(&mut self, tile: &Tile) {
        self.kept.insert(tile.id);
        if tile.stage_id == LIVE_STAGE_ID {
            self.standard
                .extend(replaces(tile).map(|name| (tile.id, name)));
            if let Some(menu) = standard_menus::of_tile(&tile.machine_name)
                && menu.in_template
                && menu.menu != "main"
                && !menu.shown_by(&tile.tile_type, &tile.config)
            {
                self.others.push((tile.id, menu.tile));
            }
        }
        if tile.status == 1
            && tile.stage_id == LIVE_STAGE_ID
            && draws_main_menu(&tile.tile_type, &tile.config)
        {
            self.tiles.push(tile.id);
        }
    }

    /// Take away the rows `site` was seeded with that the set replaces: every
    /// seeded link still leading where it did when the set brings `main` links,
    /// and the seeded tile of a standard menu when it brings one for it. A row the
    /// set itself names stays, to be written over, and so does every link the
    /// owner added.
    ///
    /// Links that come with no tile are drawn as an imported main menu always
    /// was, in the site's header: the seeded tile goes with the seeded links,
    /// unless the owner has moved or hidden it, which was a choice.
    pub async fn apply(&self, pool: &PgPool, site: Uuid) -> Result<()> {
        if self.links.is_empty() && self.tiles.is_empty() && self.standard.is_empty() {
            return Ok(());
        }
        let kept: Vec<Uuid> = self.kept.iter().copied().collect();
        let mut tx = pool.begin().await?;
        lock_names(&mut tx, site).await?;
        let mut gone = 0;
        // A set of the whole network names other sites' rows too, and writes
        // them where they are: those are no menu of this site's.
        let brings_links: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM unnest($2::uuid[]) AS brought (id) \
             WHERE NOT EXISTS (SELECT 1 FROM item m \
                               WHERE m.id = brought.id AND m.tenant_id <> $1))",
        )
        .bind(site)
        .bind(&self.links)
        .fetch_one(&mut *tx)
        .await
        .context("failed to read whose menu links these are")?;
        let brings_tile: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM unnest($2::uuid[]) AS brought (id) \
             WHERE NOT EXISTS (SELECT 1 FROM tile_placement t \
                               WHERE t.id = brought.id AND t.tenant_id <> $1))",
        )
        .bind(site)
        .bind(&self.tiles)
        .fetch_one(&mut *tx)
        .await
        .context("failed to read whose tiles these are")?;
        if brings_links {
            let seeded: Vec<Uuid> = sqlx::query_scalar(concat!(
                "SELECT id FROM ",
                crate::models::menu_link_store::links!(),
                " menu_link WHERE tenant_id = $1 AND menu_name = 'main' \
                 AND id = md5($1::text || ':main_menu:' || written_path)::uuid AND id <> ALL($2)",
            ))
            .bind(site)
            .bind(&kept)
            .fetch_all(&mut *tx)
            .await
            .context("failed to read the seeded menu links")?;
            for id in seeded {
                gone += u64::from(MenuLink::delete_of_site_in(&mut tx, id, site).await?);
            }
        }
        if brings_tile {
            let seeded: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM tile_placement WHERE tenant_id = $1 \
                 AND id = md5($1::text || ':main_menu')::uuid AND id <> ALL($2)",
            )
            .bind(site)
            .bind(&kept)
            .fetch_all(&mut *tx)
            .await
            .context("failed to read the seeded menu tile")?;
            gone += delete_tiles(&mut tx, &seeded, site).await?;
        } else if brings_links && !self.keeps_tile {
            let seeded: Vec<Uuid> = sqlx::query_scalar(tiles_sql!(
                "SELECT id",
                "WHERE tenant_id = $1 \
                 AND id = md5($1::text || ':main_menu')::uuid AND id <> ALL($2) \
                 AND region = 'navigation' AND status = 1"
            ))
            .bind(site)
            .bind(&kept)
            .fetch_all(&mut *tx)
            .await
            .context("failed to read the seeded menu tile")?;
            let untouched = delete_tiles(&mut tx, &seeded, site).await?;
            if untouched > 0 {
                // The header draws the menu again (`standard_menus::settle`).
                sqlx::query(
                    "UPDATE site_config SET value = value - $3::text, updated = NOW() \
                     WHERE tenant_id = $1 AND key = $2",
                )
                .bind(site)
                .bind(PLACED_KEY)
                .bind(TILE_NAME)
                .execute(&mut *tx)
                .await
                .context("failed to give the header its menu back")?;
                gone += untouched;
            }
        }
        if !self.standard.is_empty() {
            let (ids, names): (Vec<Uuid>, Vec<&str>) = self.standard.iter().copied().unzip();
            let seeded: Vec<Uuid> = sqlx::query_scalar(
                "SELECT p.id FROM tile_placement p \
                 JOIN unnest($2::uuid[], $3::text[]) AS brought (id, name) \
                   ON p.id = md5($1::text || ':' || brought.name)::uuid \
                 WHERE p.tenant_id = $1 AND p.id <> ALL($4) \
                   AND NOT EXISTS (SELECT 1 FROM tile_placement t \
                                   WHERE t.id = brought.id AND t.tenant_id <> $1)",
            )
            .bind(site)
            .bind(&ids)
            .bind(&names)
            .bind(&kept)
            .fetch_all(&mut *tx)
            .await
            .context("failed to read the seeded menu tiles")?;
            gone += delete_tiles(&mut tx, &seeded, site).await?;
        }
        if !self.others.is_empty() {
            let (ids, names): (Vec<Uuid>, Vec<&str>) = self.others.iter().copied().unzip();
            gone += sqlx::query(
                "UPDATE site_config SET updated = NOW(), value = value - ARRAY(\
                     SELECT brought.name FROM unnest($3::uuid[], $4::text[]) AS brought (id, name) \
                     WHERE NOT EXISTS (SELECT 1 FROM tile_placement t \
                                       WHERE t.id = brought.id AND t.tenant_id <> $1)) \
                 WHERE tenant_id = $1 AND key = $2 AND value ?| $4",
            )
            .bind(site)
            .bind(PLACED_KEY)
            .bind(&ids)
            .bind(&names)
            .execute(&mut *tx)
            .await
            .context("failed to give the page template its menus back")?
            .rows_affected();
        }
        tx.commit().await?;
        if gone > 0 {
            tile_store::written(site);
            crate::menu::invalidate_config_menus();
            crate::models::site_config::bump_for_key(PLACED_KEY);
        }
        Ok(())
    }
}

/// Delete the placements `ids` of `site`, each with its tile when nothing else
/// places it, and say how many there were.
async fn delete_tiles(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ids: &[Uuid],
    site: Uuid,
) -> Result<u64> {
    let gone = tile_store::delete(tx, ids, Some(site)).await?;
    Ok(u64::try_from(gone.len()).unwrap_or(u64::MAX))
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Only a tile that lists the `main` menu itself stands in for the seeded
    /// one: not another menu's, and not a docs tile of the same menu.
    #[test]
    fn a_tile_that_draws_the_main_menu_is_known() {
        for (tile_type, config, draws) in [
            ("menu", json!({ "menu_name": "main" }), true),
            ("menu", json!({}), true),
            ("menu", json!({ "menu_name": "main", "display": "" }), true),
            (
                "menu",
                json!({ "menu_name": "main", "display": "main_nav" }),
                true,
            ),
            ("menu", json!({ "menu_name": "footer" }), false),
            (
                "menu",
                json!({ "menu_name": "main", "display": "docs_tree" }),
                false,
            ),
            ("custom_html", json!({}), false),
        ] {
            assert_eq!(
                draws_main_menu(tile_type, &config),
                draws,
                "{tile_type} {config}"
            );
        }
    }
}
