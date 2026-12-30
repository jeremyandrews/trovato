//! Tile placements (BG15 part 14): where a tile item is drawn. One tile item
//! may be placed any number of times, each placement in one region, for one
//! theme or every theme, with its own weight and [`TileConditions`].
//!
//! Every statement names the request's site
//! ([`crate::tenant_scope::write_tenant`]): a placement of another site is no
//! placement at all. Writes are [`crate::services::tile_placement`]'s, which
//! checks them; the database itself refuses a tile of another site.
//!
//! Every page draws from placements (BG15 part 15): a
//! [`Tile`](super::tile::Tile) is one placement with its tile.

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgExecutor, PgPool, Row};
use uuid::Uuid;

use super::tile_conditions::TileConditions;

/// The most placements a site may have for one theme, or for every theme (the
/// empty one).
pub const MAX_PER_THEME: i64 = 500;

/// One place a tile item is drawn in.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Placement {
    /// Its id.
    pub id: Uuid,
    /// The name its HTML id and class are made of, its site's own. It never
    /// changes.
    pub machine_name: String,
    /// The tile item it draws.
    pub tile_id: Uuid,
    /// The theme it is drawn under, empty for every one.
    pub theme: String,
    /// The region it is drawn in. It may be one the theme does not declare:
    /// the placement is then kept and not drawn.
    pub region: String,
    /// Its place in the region: a lower weight comes first.
    pub weight: i32,
    /// Whether it is drawn at all.
    pub active: bool,
    /// When it is drawn. `None` when what is stored is no [`TileConditions`],
    /// which no save leaves behind: such a placement is never drawn.
    pub conditions: Option<TileConditions>,
}

impl<'r> FromRow<'r, sqlx::postgres::PgRow> for Placement {
    fn from_row(row: &'r sqlx::postgres::PgRow) -> sqlx::Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            machine_name: row.try_get("machine_name")?,
            tile_id: row.try_get("tile_id")?,
            theme: row.try_get("theme")?,
            region: row.try_get("region")?,
            weight: row.try_get("weight")?,
            active: row.try_get::<i16, _>("status")? == 1,
            // One row that cannot be read must not lose a page its others.
            conditions: row
                .try_get::<Json<TileConditions>, _>("conditions")
                .ok()
                .map(|Json(conditions)| conditions),
        })
    }
}

/// What a new placement is to be.
#[derive(Debug, Clone)]
pub struct CreatePlacement {
    /// Its machine name, used by no other placement of the site.
    pub machine_name: String,
    /// The tile item to draw, one of the site's.
    pub tile_id: Uuid,
    /// The theme to draw it under, empty for every one.
    pub theme: String,
    /// The region to draw it in.
    pub region: String,
    /// Its place in the region.
    pub weight: i32,
    /// Whether it is drawn.
    pub active: bool,
    /// Its conditions, as somebody wrote them: checked before they are stored.
    pub conditions: Value,
}

/// What a placement is to become. A field left out stays as it is.
#[derive(Debug, Clone, Default)]
pub struct UpdatePlacement {
    /// Another tile item of the site.
    pub tile_id: Option<Uuid>,
    /// Another theme, empty for every one.
    pub theme: Option<String>,
    /// Another region.
    pub region: Option<String>,
    /// Another weight.
    pub weight: Option<i32>,
    /// Whether it is drawn.
    pub active: Option<bool>,
    /// Other conditions, all of them, checked before they are stored.
    pub conditions: Option<Value>,
}

/// The read of a page's placements: those of the site `$1` for the theme `$2`
/// and for every theme, in the regions `$3`. By `tile_placement_region`.
pub const PAGE_SQL: &str = "SELECT id, machine_name, tile_id, theme, region, weight, status, \
     conditions FROM tile_placement \
     WHERE tenant_id = $1 AND theme IN ('', $2) AND region = ANY($3) AND status = 1";

/// The placements of the request's site that may be drawn in `regions` under
/// `theme`, in no order.
pub(crate) async fn of_page(
    db: impl PgExecutor<'_>,
    theme: &str,
    regions: &[&str],
) -> Result<Vec<Placement>> {
    sqlx::query_as(PAGE_SQL)
        .bind(crate::tenant_scope::write_tenant())
        .bind(theme)
        .bind(regions)
        .fetch_all(db)
        .await
        .context("failed to read the page's tile placements")
}

/// The placement of the request's site that draws the tile `tile`: of several,
/// one that is drawn and under every theme, the one the tile screens show.
/// `None` for a tile that is placed nowhere. By `tile_placement_tile`.
pub(crate) async fn first_of_tile(db: impl PgExecutor<'_>, tile: Uuid) -> Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT id FROM tile_placement WHERE tile_id = $1 AND tenant_id = $2 \
         ORDER BY theme, status DESC, machine_name LIMIT 1",
    )
    .bind(tile)
    .bind(crate::tenant_scope::write_tenant())
    .fetch_optional(db)
    .await
    .context("failed to read where a tile is placed")
}

impl Placement {
    /// Every placement of the request's site, by theme, region and weight.
    pub(crate) async fn list(pool: &PgPool) -> Result<Vec<Self>> {
        sqlx::query_as(
            "SELECT id, machine_name, tile_id, theme, region, weight, status, conditions \
             FROM tile_placement WHERE tenant_id = $1 \
             ORDER BY theme, region, weight, machine_name",
        )
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(pool)
        .await
        .context("failed to list tile placements")
    }

    /// The placement `id` of the request's site, held until the transaction
    /// ends.
    pub(crate) async fn find_for_update(conn: &mut PgConnection, id: Uuid) -> Result<Option<Self>> {
        sqlx::query_as(
            "SELECT id, machine_name, tile_id, theme, region, weight, status, conditions \
             FROM tile_placement WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
        )
        .bind(id)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_optional(conn)
        .await
        .context("failed to read a tile placement")
    }

    /// How many placements the request's site has for `theme`.
    pub(crate) async fn count_for(conn: &mut PgConnection, theme: &str) -> Result<i64> {
        sqlx::query_scalar(
            "SELECT count(*) FROM tile_placement WHERE tenant_id = $1 AND theme = $2",
        )
        .bind(crate::tenant_scope::write_tenant())
        .bind(theme)
        .fetch_one(conn)
        .await
        .context("failed to count tile placements")
    }

    /// Store a checked placement of the request's site; `false` when the site
    /// has one of the name already.
    pub(crate) async fn insert(&self, conn: &mut PgConnection) -> Result<bool> {
        let stored = sqlx::query(
            "INSERT INTO tile_placement \
             (id, tenant_id, machine_name, tile_id, theme, region, weight, status, conditions) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (tenant_id, machine_name) DO NOTHING",
        )
        .bind(self.id)
        .bind(crate::tenant_scope::write_tenant())
        .bind(&self.machine_name)
        .bind(self.tile_id)
        .bind(&self.theme)
        .bind(&self.region)
        .bind(self.weight)
        .bind(i16::from(self.active))
        .bind(Json(self.conditions.clone().unwrap_or_default()))
        .execute(conn)
        .await
        .context("failed to store a tile placement")?;
        Ok(stored.rows_affected() == 1)
    }

    /// Store a checked change of a placement held by [`Self::find_for_update`].
    /// Conditions that could not be read stay as they are.
    pub(crate) async fn store(&self, conn: &mut PgConnection) -> Result<()> {
        sqlx::query(
            "UPDATE tile_placement SET tile_id = $3, theme = $4, region = $5, weight = $6, \
             status = $7, conditions = COALESCE($8, conditions) \
             WHERE id = $1 AND tenant_id = $2",
        )
        .bind(self.id)
        .bind(crate::tenant_scope::write_tenant())
        .bind(self.tile_id)
        .bind(&self.theme)
        .bind(&self.region)
        .bind(self.weight)
        .bind(i16::from(self.active))
        .bind(self.conditions.as_ref().map(Json))
        .execute(conn)
        .await
        .context("failed to change a tile placement")?;
        Ok(())
    }

    /// Delete the placement `id` of the request's site, and give it back.
    pub(crate) async fn delete(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        sqlx::query_as(
            "DELETE FROM tile_placement WHERE id = $1 AND tenant_id = $2 \
             RETURNING id, machine_name, tile_id, theme, region, weight, status, conditions",
        )
        .bind(id)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_optional(pool)
        .await
        .context("failed to delete a tile placement")
    }
}
