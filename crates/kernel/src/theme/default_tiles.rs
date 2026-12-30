//! Tiles a theme places on a site when the site first uses it.
//!
//! A theme's `[[tiles]]` are its placements out of the box: enabling the
//! theme on a site creates each one the site has never been given, and the
//! site remembers the name (`theme_tiles_placed` in its `site_config`). So a
//! placement the owner moved, edited or removed is never put back, by this
//! theme or another declaring the same name, whatever themes the site
//! switches between.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::models::tile::Tile;
use crate::models::tile_store::{StoreError, TileRow, tiles_sql};

/// The `site_config` key listing every default tile a site has been given.
pub const PLACED_KEY: &str = "theme_tiles_placed";

/// One `[[tiles]]` entry of `theme.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultTile {
    /// The tile's machine name, which is also what the site remembers.
    pub machine_name: String,
    /// The tile's label.
    pub label: String,
    /// A region the theme declares.
    pub region: String,
    /// A tile type the kernel renders, `menu` for the docs tiles.
    pub tile_type: String,
    /// The tile's config, as the tile form writes it.
    #[serde(default = "empty_object")]
    pub config: serde_json::Value,
    /// Its weight in the region.
    #[serde(default)]
    pub weight: i32,
}

fn empty_object() -> serde_json::Value {
    serde_json::json!({})
}

/// Check a theme's `[[tiles]]` against the regions it declares, and a language
/// switcher's chosen languages.
pub(crate) fn check(
    tiles: &[DefaultTile],
    regions: &[super::regions::Region],
) -> Result<(), String> {
    for tile in tiles {
        if !crate::routes::helpers::is_valid_machine_name(&tile.machine_name) {
            return Err(format!(
                "the tile {:?} has no valid machine name",
                tile.machine_name
            ));
        }
        if !regions.iter().any(|r| r.name == tile.region) {
            return Err(format!(
                "the tile {} is placed in {}, a region the theme does not declare",
                tile.machine_name, tile.region
            ));
        }
        if tile.tile_type == "language_switcher" {
            crate::models::tile::switcher_languages(&tile.config)
                .map_err(|message| format!("the tile {}: {message}", tile.machine_name))?;
        }
        if tile.tile_type == "section_menu" {
            crate::models::tile::section_menu_settings(&tile.config)
                .map_err(|message| format!("the tile {}: {message}", tile.machine_name))?;
        }
    }
    Ok(())
}

/// Hold `tenant`'s tile names until `tx` ends: whoever adds a tile looks for
/// its name first, and two at once would both find it free.
pub(crate) async fn lock_names(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: Uuid,
) -> anyhow::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('theme_tiles_placed:' || $1::text))")
        .bind(tenant)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Give `tenant` each of `tiles` it has never been given, on the live stage.
/// A tile of the same name the site made itself is left as it is.
pub async fn place(pool: &sqlx::PgPool, tenant: Uuid, tiles: &[DefaultTile]) -> anyhow::Result<()> {
    if tiles.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    let menus = place_in(&mut tx, tenant, tiles).await?;
    tx.commit().await?;
    if menus {
        // A page drawn before may have had a menu in its template.
        crate::models::site_config::bump_for_key(PLACED_KEY);
    }
    Ok(())
}

/// [`place`] in the caller's transaction. Answers whether it gave the site
/// anything.
///
/// A standard menu (`services::standard_menus`) is not placed where a tile of
/// the site's own shows it already, where a tile of its tile's name shows
/// something else, or where the site has links in it that no tile was ever
/// given to: those are the owner's to show. One a page template can draw is not
/// taken for placed then, so the template goes on drawing it. Its tile's id says whose it is, as the seeded main menu's does
/// (`services::site_menu`).
pub(crate) async fn place_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: Uuid,
    tiles: &[DefaultTile],
) -> anyhow::Result<bool> {
    // Two saves at once must not both read the list before either writes it.
    lock_names(tx, tenant).await?;
    let mut placed: Vec<String> =
        crate::models::SiteConfig::get_own_for_tenant(&mut **tx, PLACED_KEY, tenant)
            .await?
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
    let missing: Vec<&DefaultTile> = tiles
        .iter()
        .filter(|tile| !placed.contains(&tile.machine_name))
        .collect();
    if missing.is_empty() {
        return Ok(false);
    }
    let standard =
        |tile: &DefaultTile| crate::services::standard_menus::of_tile(&tile.machine_name);
    let mut theirs: Vec<Tile> = Vec::new();
    let mut linked: Vec<String> = Vec::new();
    let mut apart = false;
    if missing.iter().any(|t| standard(t).is_some()) {
        theirs = sqlx::query_as(tiles_sql!(
            "SELECT *",
            "WHERE tenant_id = $1 AND renderer = 'menu'"
        ))
        .bind(tenant)
        .fetch_all(&mut **tx)
        .await?;
        linked =
            sqlx::query_scalar("SELECT DISTINCT menu_name FROM menu_link WHERE tenant_id = $1")
                .bind(tenant)
                .fetch_all(&mut **tx)
                .await?;
        apart = crate::models::SiteConfig::get_own_for_tenant(
            &mut **tx,
            crate::services::standard_menus::APART_KEY,
            tenant,
        )
        .await?
            == Some(serde_json::Value::Bool(true));
    }
    let now = chrono::Utc::now().timestamp();
    for tile in missing {
        let mut id = Uuid::now_v7();
        if let Some(menu) = standard(tile) {
            if menu.in_template {
                if (menu.menu == "account" && apart)
                    || theirs
                        .iter()
                        .any(|tile| tile.status == 1 && menu.shown_by("menu", &tile.config))
                {
                    continue;
                }
            } else if theirs
                .iter()
                .any(|tile| crate::services::standard_menus::menu_of(&tile.config) == menu.menu)
            {
                placed.push(tile.machine_name.clone());
                continue;
            } else if linked.iter().any(|name| name == menu.menu) {
                continue;
            }
            // An id somebody else's row has is not this tile's.
            let (named, seeded): (bool, Option<Uuid>) = sqlx::query_as(
                "SELECT EXISTS (SELECT 1 FROM tile_placement WHERE tenant_id = $1 \
                                AND machine_name = $2), \
                        (SELECT s.id FROM (SELECT md5($1::text || ':' || $2)::uuid AS id) s \
                         WHERE NOT EXISTS (SELECT 1 FROM tile_placement p WHERE p.id = s.id) \
                           AND NOT EXISTS (SELECT 1 FROM item i WHERE i.id = s.id))",
            )
            .bind(tenant)
            .bind(&tile.machine_name)
            .fetch_one(&mut **tx)
            .await?;
            if named {
                continue;
            }
            id = seeded.unwrap_or(id);
        }
        let wanted = Tile {
            id,
            machine_name: tile.machine_name.clone(),
            label: tile.label.clone(),
            region: tile.region.clone(),
            tile_type: tile.tile_type.clone(),
            config: tile.config.clone(),
            visibility: empty_object(),
            weight: tile.weight,
            status: 1,
            plugin: crate::plugin::names::CORE.to_string(),
            stage_id: crate::models::stage::LIVE_STAGE_ID,
            created: now,
            changed: now,
            fields: None,
            placed: None,
        };
        let (row, notes) = TileRow::of(tx, &wanted, tenant, None).await?;
        for note in notes {
            tracing::warn!(tile = %tile.machine_name, site = %tenant, "a theme's tile: {note}");
        }
        match row.insert(tx).await {
            // One the site made itself has the name already: nothing is stored.
            Ok(()) | Err(StoreError::Taken { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        placed.push(tile.machine_name.clone());
    }
    crate::models::SiteConfig::set_in(&mut **tx, PLACED_KEY, serde_json::json!(placed), tenant)
        .await?;
    Ok(true)
}

/// Add `names`, an imported [`PLACED_KEY`], to what the default tenant's site
/// was given.
pub(crate) async fn remember(pool: &sqlx::PgPool, names: &serde_json::Value) -> anyhow::Result<()> {
    let tenant = crate::models::tenant::DEFAULT_TENANT_ID;
    let imported: Vec<String> = serde_json::from_value(names.clone())
        .map_err(|e| anyhow::anyhow!("{PLACED_KEY} must be a list of tile names: {e}"))?;
    let mut tx = pool.begin().await?;
    lock_names(&mut tx, tenant).await?;
    let mut placed: Vec<String> =
        crate::models::SiteConfig::get_own_for_tenant(&mut *tx, PLACED_KEY, tenant)
            .await?
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
    for name in imported {
        if !placed.contains(&name) {
            placed.push(name);
        }
    }
    crate::models::SiteConfig::set_in(&mut *tx, PLACED_KEY, serde_json::json!(placed), tenant)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_language_switchers_malformed_languages_refuse_the_theme() {
        let regions = [super::super::regions::Region {
            name: "header".into(),
            label: "Header".into(),
            landmark: super::super::regions::Landmark::Region,
        }];
        let tile = |languages: serde_json::Value| DefaultTile {
            machine_name: "language_switcher".into(),
            label: "Languages".into(),
            region: "header".into(),
            tile_type: "language_switcher".into(),
            config: serde_json::json!({ "languages": languages }),
            weight: 0,
        };
        assert_eq!(
            check(&[tile(serde_json::json!(["en", "it"]))], &regions),
            Ok(())
        );
        let refused = check(&[tile(serde_json::json!("en"))], &regions).unwrap_err();
        assert!(
            refused.contains("language_switcher") && refused.contains("languages must be a list"),
            "{refused}"
        );
    }
}
