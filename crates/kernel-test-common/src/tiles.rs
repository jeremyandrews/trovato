//! Tiles as the tests read and store them: a placement with the tile item it
//! draws, as the [`Tile`] the kernel reads them as.
//!
//! A test that reads what a request stored, or needs a tile of a site there
//! before its request, comes here rather than to `item` and `tile_placement`,
//! so that what it asserts is said in a tile's own words. A tile is stored as
//! a config import stores one.

use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config_storage::{ConfigEntity, ConfigStorage, DirectConfigStorage};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::tile::Tile;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

/// Removes every tile of site `$1`, with where it is placed.
pub const REMOVE_OF_SITE: &str = "DELETE FROM item WHERE kind = 6 AND tenant_id = $1";

/// Removes the tile `$1`, with every place it is in.
pub const REMOVE: &str =
    "DELETE FROM item WHERE id IN (SELECT tile_id FROM tile_placement WHERE id = $1)";

/// Removes the tile named `$1`, of any site, with every place it is in.
pub const REMOVE_NAMED: &str =
    "DELETE FROM item WHERE id IN (SELECT tile_id FROM tile_placement WHERE machine_name = $1)";

/// A placement with its tile, as `Tile` reads one.
macro_rules! read {
    ($where:literal) => {
        concat!(
            "SELECT p.id, p.machine_name, i.title AS label, p.region, p.weight, \
             (p.status = 1 AND i.status = 1)::int AS status, i.stage_id, i.created, i.changed, \
             p.tile_id, p.theme, p.conditions, i.type AS item_type, i.fields, \
             t.settings->'tile'->>'renderer' AS renderer \
             FROM tile_placement p JOIN item i ON i.id = p.tile_id \
             JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE WHERE ",
            $where
        )
    };
}

/// The tile `id`, if it is there.
///
/// # Panics
///
/// Panics when it cannot be read.
pub async fn by_id(pool: &PgPool, id: Uuid) -> Option<Tile> {
    sqlx::query_as(read!("p.id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("read the tile")
}

/// The tile of this machine name, of any site, if there is one.
///
/// # Panics
///
/// Panics when it cannot be read.
pub async fn named(pool: &PgPool, machine_name: &str) -> Option<Tile> {
    sqlx::query_as(read!("p.machine_name = $1"))
        .bind(machine_name)
        .fetch_optional(pool)
        .await
        .expect("read the tile")
}

/// The tile of this machine name of the site `tenant`, if there is one.
///
/// # Panics
///
/// Panics when it cannot be read.
pub async fn own(pool: &PgPool, tenant: Uuid, machine_name: &str) -> Option<Tile> {
    sqlx::query_as(read!("p.tenant_id = $1 AND p.machine_name = $2"))
        .bind(tenant)
        .bind(machine_name)
        .fetch_optional(pool)
        .await
        .expect("read the tile")
}

/// Every tile of the site `tenant`, by machine name.
///
/// # Panics
///
/// Panics when they cannot be read.
pub async fn of_site(pool: &PgPool, tenant: Uuid) -> Vec<Tile> {
    sqlx::query_as(read!(
        "p.tenant_id = $1 ORDER BY p.machine_name COLLATE \"C\""
    ))
    .bind(tenant)
    .fetch_all(pool)
    .await
    .expect("read the site's tiles")
}

/// [`of_site`] without the tiles of the standard menus every site is made
/// with, which are told by their ids.
///
/// # Panics
///
/// Panics when they cannot be read.
pub async fn made_on(pool: &PgPool, tenant: Uuid) -> Vec<Tile> {
    sqlx::query_as(read!(
        "p.tenant_id = $1 AND p.id <> md5($1::text || ':' || p.machine_name)::uuid \
         ORDER BY p.machine_name COLLATE \"C\""
    ))
    .bind(tenant)
    .fetch_all(pool)
    .await
    .expect("read the tiles made on the site")
}

/// Store a tile on the site `tenant`: a shown one with no settings and no rules
/// in `sidebar`, but for what `tile` says in the words of a tile's config file.
///
/// # Panics
///
/// Panics when it cannot be stored.
pub async fn put(pool: &PgPool, tenant: Uuid, tile: Value) -> Tile {
    let mut whole = json!({
        "id": Uuid::now_v7(), "label": "A tile", "region": "sidebar",
        "tile_type": "custom_html", "config": {}, "visibility": {}, "weight": 0, "status": 1,
        "plugin": "core", "stage_id": LIVE_STAGE_ID, "created": 0, "changed": 0,
    });
    let given = tile.as_object().expect("a tile is an object").clone();
    whole.as_object_mut().expect("an object").extend(given);
    let tile: Tile = serde_json::from_value(whole).expect("the words of a tile");
    store(pool, tenant, tile).await
}

/// Change the tile of this machine name of the site `tenant`.
///
/// # Panics
///
/// Panics when there is none, or it cannot be stored.
pub async fn change(
    pool: &PgPool,
    tenant: Uuid,
    machine_name: &str,
    with: impl FnOnce(&mut Tile),
) -> Tile {
    let mut tile = own(pool, tenant, machine_name)
        .await
        .unwrap_or_else(|| panic!("no tile {machine_name} on {tenant}"));
    with(&mut tile);
    store(pool, tenant, tile).await
}

async fn store(pool: &PgPool, tenant: Uuid, tile: Tile) -> Tile {
    let scope = Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    };
    let (id, name) = (tile.id, tile.machine_name.clone());
    let storage = DirectConfigStorage::new(pool.clone());
    let tile = ConfigEntity::Tile(tile);
    Box::pin(tenant_scope::scope(scope, storage.save(&tile)))
        .await
        .expect("store the tile");
    let stored = by_id(pool, id).await.expect("the stored tile");
    assert_eq!(stored.machine_name, name, "the machine name was free");
    stored
}

/// Remove the tile of this machine name of the site `tenant`.
///
/// # Panics
///
/// Panics when there is none.
pub async fn remove(pool: &PgPool, tenant: Uuid, machine_name: &str) {
    let done = sqlx::query(
        "DELETE FROM item WHERE id IN \
         (SELECT tile_id FROM tile_placement WHERE tenant_id = $1 AND machine_name = $2)",
    )
    .bind(tenant)
    .bind(machine_name)
    .execute(pool)
    .await
    .expect("remove the tile");
    assert_eq!(done.rows_affected(), 1, "one tile {machine_name}");
}
