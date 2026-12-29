//! Tile (block) model for placing content in page regions.

use crate::tenant_scope::scoped_sql as scoped;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::stage::LIVE_STAGE_ID;

/// [`scoped`] for a statement that lists tiles, which outside a scope leaves
/// out what other sites were seeded with.
fn own_tiles(sql: &str) -> String {
    crate::services::site_menu::without_seeded_tiles(&scoped(sql))
}

/// Tile record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Tile {
    pub id: Uuid,
    pub machine_name: String,
    pub label: String,
    pub region: String,
    pub tile_type: String,
    pub config: serde_json::Value,
    pub visibility: serde_json::Value,
    pub weight: i32,
    pub status: i32,
    pub plugin: String,
    /// Stage UUID referencing category_tag(id) in the "stages" category.
    pub stage_id: Uuid,
    #[serde(default = "crate::models::unix_now")]
    pub created: i64,
    #[serde(default = "crate::models::unix_now")]
    pub changed: i64,
    /// A tile item's own field values (BG15 part 13), which its templates
    /// read as `tile.fields`: set only when a tile item is drawn
    /// ([`crate::services::tile::render_tile_item_html`]), never stored in
    /// `tile`, and left out of what a row of `tile` serializes to.
    #[sqlx(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<serde_json::Value>,
}

/// Input for creating a tile.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateTile {
    pub machine_name: String,
    pub label: String,
    pub region: Option<String>,
    pub tile_type: Option<String>,
    pub config: Option<serde_json::Value>,
    pub visibility: Option<serde_json::Value>,
    pub weight: Option<i32>,
    pub status: Option<i32>,
    pub plugin: Option<String>,
    pub stage_id: Option<Uuid>,
}

/// Input for updating a tile.
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateTile {
    pub label: Option<String>,
    pub region: Option<String>,
    pub tile_type: Option<String>,
    pub config: Option<serde_json::Value>,
    pub visibility: Option<serde_json::Value>,
    pub weight: Option<i32>,
    pub status: Option<i32>,
    pub plugin: Option<String>,
    pub stage_id: Option<Uuid>,
}

impl Tile {
    /// Create a new tile.
    pub async fn create(pool: &PgPool, input: CreateTile) -> Result<Self> {
        Self::insert(pool, input).await
    }

    /// [`Self::create`], unless a tile of the request's site already has the
    /// machine name on that stage: `None` then, and nothing is stored. Two
    /// calls at once store one tile.
    ///
    /// Takes the lock a theme takes to place its tiles
    /// (`crate::theme::default_tiles::lock_names`).
    pub async fn create_named(pool: &PgPool, input: CreateTile) -> Result<Option<Self>> {
        let tenant = crate::tenant_scope::write_tenant();
        let mut tx = pool.begin().await.context("failed to begin")?;
        crate::theme::default_tiles::lock_names(&mut tx, tenant).await?;
        let stage_id = input.stage_id.unwrap_or(LIVE_STAGE_ID);
        if Self::name_exists(&mut *tx, &input.machine_name, stage_id).await? {
            return Ok(None);
        }
        let tile = Self::insert(&mut *tx, input).await?;
        tx.commit().await.context("failed to commit the tile")?;
        Ok(Some(tile))
    }

    /// Whether a live tile of the request's site has this machine name.
    pub async fn name_is_taken(pool: &PgPool, machine_name: &str) -> Result<bool> {
        Self::name_exists(pool, machine_name, LIVE_STAGE_ID).await
    }

    async fn name_exists(
        db: impl sqlx::PgExecutor<'_>,
        machine_name: &str,
        stage_id: Uuid,
    ) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM tile \
             WHERE tenant_id = $1 AND stage_id = $2 AND machine_name = $3)",
        )
        .bind(crate::tenant_scope::write_tenant())
        .bind(stage_id)
        .bind(machine_name)
        .fetch_one(db)
        .await
        .context("failed to look up the machine name")
    }

    async fn insert(db: impl sqlx::PgExecutor<'_>, input: CreateTile) -> Result<Self> {
        let id = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        let region = input.region.unwrap_or_else(|| "sidebar".to_string());
        let tile_type = input.tile_type.unwrap_or_else(|| "custom_html".to_string());
        let config = input.config.unwrap_or_else(|| serde_json::json!({}));
        let visibility = input.visibility.unwrap_or_else(|| serde_json::json!({}));
        let weight = input.weight.unwrap_or(0);
        let status = input.status.unwrap_or(1);
        let plugin = input
            .plugin
            .unwrap_or_else(|| crate::plugin::names::CORE.to_string());
        let stage_id = input.stage_id.unwrap_or(LIVE_STAGE_ID);

        let tile = sqlx::query_as::<_, Tile>(
            r#"
            INSERT INTO tile (id, machine_name, label, region, tile_type, config, visibility, weight, status, plugin, stage_id, created, changed, tenant_id)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
            RETURNING *
            "#,
        )
        .bind(id)
        .bind(&input.machine_name)
        .bind(&input.label)
        .bind(&region)
        .bind(&tile_type)
        .bind(&config)
        .bind(&visibility)
        .bind(weight)
        .bind(status)
        .bind(&plugin)
        .bind(stage_id)
        .bind(now)
        .bind(now)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_one(db)
        .await
        .context("failed to create tile")?;

        Ok(tile)
    }

    /// Find a tile by ID.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        let tile = sqlx::query_as::<_, Tile>(AssertSqlSafe(scoped(
            "SELECT * FROM tile WHERE id = $1 /*TENANT*/",
        )))
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch tile by id")?;

        Ok(tile)
    }

    /// Find a tile by machine name.
    pub async fn find_by_machine_name(pool: &PgPool, machine_name: &str) -> Result<Option<Self>> {
        let tile = sqlx::query_as::<_, Tile>(AssertSqlSafe(scoped(
            "SELECT * FROM tile WHERE machine_name = $1 /*TENANT*/",
        )))
        .bind(machine_name)
        .fetch_optional(pool)
        .await
        .context("failed to fetch tile by machine_name")?;

        Ok(tile)
    }

    /// List all tiles, ordered by region then weight.
    pub async fn list_all(pool: &PgPool) -> Result<Vec<Self>> {
        let tiles = sqlx::query_as::<_, Tile>(AssertSqlSafe(own_tiles(
            "SELECT * FROM tile WHERE true /*TENANT*//*SEEDED*/ ORDER BY region ASC, weight ASC, label ASC",
        )))
        .fetch_all(pool)
        .await
        .context("failed to list tiles")?;

        Ok(tiles)
    }

    /// List active tiles for a region and stage, ordered by weight.
    pub async fn list_by_region(pool: &PgPool, region: &str, stage_id: Uuid) -> Result<Vec<Self>> {
        let tiles = sqlx::query_as::<_, Tile>(AssertSqlSafe(own_tiles(
            r#"
            SELECT * FROM tile
            WHERE region = $1 AND stage_id = $2 AND status = 1 /*TENANT*//*SEEDED*/
            ORDER BY weight ASC, label ASC
            "#,
        )))
        .bind(region)
        .bind(stage_id)
        .fetch_all(pool)
        .await
        .context("failed to list tiles by region")?;

        Ok(tiles)
    }

    /// List every active tile of a stage in one statement, ordered by weight
    /// then label: the page groups them by region (`TileService::render_regions`).
    pub async fn list_active(pool: &PgPool, stage_id: Uuid) -> Result<Vec<Self>> {
        let tiles = sqlx::query_as::<_, Tile>(AssertSqlSafe(own_tiles(
            r#"
            SELECT * FROM tile
            WHERE stage_id = $1 AND status = 1 /*TENANT*//*SEEDED*/
            ORDER BY weight ASC, label ASC
            "#,
        )))
        .bind(stage_id)
        .fetch_all(pool)
        .await
        .context("failed to list active tiles")?;

        Ok(tiles)
    }

    /// Update a tile.
    ///
    /// Uses COALESCE in a single query to apply partial updates atomically,
    /// avoiding a separate SELECT + UPDATE race condition.
    pub async fn update(pool: &PgPool, id: Uuid, input: UpdateTile) -> Result<Option<Self>> {
        Self::update_where(pool, id, None, input).await
    }

    /// [`Self::update`] of a tile whose type, config and visibility are still
    /// those of `before`: `None` when they are not, or the tile is gone. For a
    /// write whose new settings were made from the ones in `before`.
    pub async fn update_from(
        pool: &PgPool,
        before: &Self,
        input: UpdateTile,
    ) -> Result<Option<Self>> {
        Self::update_where(pool, before.id, Some(before), input).await
    }

    async fn update_where(
        pool: &PgPool,
        id: Uuid,
        before: Option<&Self>,
        input: UpdateTile,
    ) -> Result<Option<Self>> {
        let now = chrono::Utc::now().timestamp();

        let updated = sqlx::query_as::<_, Tile>(AssertSqlSafe(scoped(
            r#"
            UPDATE tile
            SET label      = COALESCE($1, label),
                region     = COALESCE($2, region),
                tile_type  = COALESCE($3, tile_type),
                config     = COALESCE($4, config),
                visibility = COALESCE($5, visibility),
                weight     = COALESCE($6, weight),
                status     = COALESCE($7, status),
                plugin     = COALESCE($8, plugin),
                stage_id   = COALESCE($9, stage_id),
                changed    = $10
            WHERE id = $11 /*TENANT*/
              AND ($12::text IS NULL
                   OR (tile_type = $12 AND config = $13 AND visibility = $14))
            RETURNING *
            "#,
        )))
        .bind(input.label)
        .bind(input.region)
        .bind(input.tile_type)
        .bind(input.config)
        .bind(input.visibility)
        .bind(input.weight)
        .bind(input.status)
        .bind(input.plugin)
        .bind(input.stage_id)
        .bind(now)
        .bind(id)
        .bind(before.map(|tile| &tile.tile_type))
        .bind(before.map(|tile| &tile.config))
        .bind(before.map(|tile| &tile.visibility))
        .fetch_optional(pool)
        .await
        .context("failed to update tile")?;

        Ok(updated)
    }

    /// Delete a tile.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(scoped(
            "DELETE FROM tile WHERE id = $1 /*TENANT*/",
        )))
        .bind(id)
        .execute(pool)
        .await
        .context("failed to delete tile")?;

        Ok(result.rows_affected() > 0)
    }

    /// [`Self::delete`] inside the caller's transaction.
    pub async fn delete_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(scoped(
            "DELETE FROM tile WHERE id = $1 /*TENANT*/",
        )))
        .bind(id)
        .execute(&mut **tx)
        .await
        .context("failed to delete tile")?;

        Ok(result.rows_affected() > 0)
    }

    /// Check if this tile is visible for a given request path, user roles,
    /// signed-in state and the type of the item the page shows, if any.
    ///
    /// Visibility rules in JSON:
    /// - `{ "paths": ["/admin/*", "/user/*"] }` — show only on matching paths
    /// - `{ "paths_exclude": ["/admin/*"] }` — hide on matching paths
    /// - `{ "roles": ["authenticated", "administrator"] }` — show only to users with one of these roles
    /// - `{ "audience": "anonymous" }` — show only to signed-out visitors (the
    ///   login tile's case); `{ "audience": "authenticated" }` — show only to
    ///   signed-in users. Decided from the viewer's actual signed-in state,
    ///   not from `user_roles` — every viewer, signed in or not, carries the
    ///   `anonymous` role there, so a role rule alone cannot mean
    ///   "anonymous only".
    /// - `{ "item_types": ["article", "recipe"] }` — show only on a page
    ///   showing an item of one of these types (B186). A page showing no item
    ///   — a gather listing, the front page, an admin screen — never matches:
    ///   `item_type` is `None` there, not a type the rule could name. An empty
    ///   list is no rule, as the tile form's blank field is.
    /// - `{}` — always visible
    pub fn is_visible(
        &self,
        path: &str,
        user_roles: &[String],
        authenticated: bool,
        item_type: Option<&str>,
    ) -> bool {
        // Audience check
        if let Some(audience) = self.visibility.get("audience").and_then(|v| v.as_str()) {
            match audience {
                "anonymous" if authenticated => return false,
                "authenticated" if !authenticated => return false,
                _ => {}
            }
        }

        // Role check
        if let Some(roles) = self.visibility.get("roles").and_then(|v| v.as_array()) {
            let role_match = roles.iter().any(|r| {
                let required = r.as_str().unwrap_or("");
                user_roles.iter().any(|ur| ur == required)
            });
            if !role_match {
                return false;
            }
        }

        // Item type check (B186). An empty list is no rule, the way the tile
        // form shows and saves it ("blank for every page"): otherwise a tile
        // imported with `[]` would be hidden everywhere until an unrelated
        // edit saved the blank field and made it visible everywhere.
        if let Some(item_types) = self
            .visibility
            .get("item_types")
            .and_then(|v| v.as_array())
            .filter(|types| !types.is_empty())
        {
            let type_match =
                item_type.is_some_and(|t| item_types.iter().any(|v| v.as_str() == Some(t)));
            if !type_match {
                return false;
            }
        }

        // Path check
        if let Some(paths) = self.visibility.get("paths").and_then(|v| v.as_array()) {
            return paths.iter().any(|p| {
                let pattern = p.as_str().unwrap_or("");
                path_matches(pattern, path)
            });
        }

        if let Some(paths) = self
            .visibility
            .get("paths_exclude")
            .and_then(|v| v.as_array())
        {
            return !paths.iter().any(|p| {
                let pattern = p.as_str().unwrap_or("");
                path_matches(pattern, path)
            });
        }

        true
    }
}

/// The rows a `gather_query` tile shows when its config names no count.
pub const GATHER_TILE_DEFAULT_ITEMS: u32 = 5;

/// The counts a `gather_query` tile's `items` may take.
const GATHER_TILE_ITEMS: std::ops::RangeInclusive<u32> = 1..=50;

/// Why an item count was refused, worded for whoever set it.
const GATHER_TILE_ITEMS_ERROR: &str =
    "The number of items must be a whole number between 1 and 50.";

/// The number of rows a `gather_query` tile shows: its config's `items`, or
/// [`GATHER_TILE_DEFAULT_ITEMS`] when the config has none.
///
/// # Errors
///
/// A message saying why, when `items` is not a whole number from 1 to 50.
pub fn gather_tile_items(config: &serde_json::Value) -> std::result::Result<u32, &'static str> {
    match config.get("items") {
        None | Some(serde_json::Value::Null) => Ok(GATHER_TILE_DEFAULT_ITEMS),
        Some(value) => value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| GATHER_TILE_ITEMS.contains(n))
            .ok_or(GATHER_TILE_ITEMS_ERROR),
    }
}

/// Whether a `gather_query` tile's config sets `"route_args": true`: its
/// gather runs with the arguments of the gather route page it is shown on.
/// Absent, or anything but `true`, is off.
pub fn gather_tile_route_args(config: &serde_json::Value) -> bool {
    config
        .get("route_args")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Whether a `gather_query` tile's config sets `"hide_title_when_empty":
/// true`: its title is left out when its gather has no rows. Absent, or
/// anything but `true`, is off.
pub fn gather_tile_hides_title(config: &serde_json::Value) -> bool {
    config
        .get("hide_title_when_empty")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// The heading element a tile's title is drawn in when its config names none.
pub const TITLE_HEADING_DEFAULT: u8 = 2;

/// Why a tile's `title_heading` was refused, worded for whoever set it.
pub const TITLE_HEADING_ERROR: &str = "The title heading must be h2, h3, h4 or none.";

/// The heading level of a tile's title, from its config's `title_heading`:
/// `h2` (also when it is absent or blank), `h3` or `h4`; `None` for `none`,
/// a tile that shows no title.
///
/// # Errors
///
/// [`TITLE_HEADING_ERROR`] when `title_heading` is anything else.
pub fn tile_title_heading(
    config: &serde_json::Value,
) -> std::result::Result<Option<u8>, &'static str> {
    match config.get("title_heading") {
        None | Some(serde_json::Value::Null) => Ok(Some(TITLE_HEADING_DEFAULT)),
        Some(value) => match value.as_str() {
            Some("" | "h2") => Ok(Some(2)),
            Some("h3") => Ok(Some(3)),
            Some("h4") => Ok(Some(4)),
            Some("none") => Ok(None),
            _ => Err(TITLE_HEADING_ERROR),
        },
    }
}

/// Why a `language_switcher` tile's `languages` was refused, worded for
/// whoever set it.
pub const SWITCHER_LANGUAGES_ERROR: &str =
    "languages must be a list of language codes, such as [\"en\", \"it\"].";

/// The languages a `language_switcher` tile's config chooses (`languages`),
/// as stored; none when it is missing, null or empty, which means every one.
/// A code the network has no language for is kept here and never drawn, so a
/// config moves between installs.
///
/// # Errors
///
/// [`SWITCHER_LANGUAGES_ERROR`] when `languages` is not a list of language
/// codes.
pub fn switcher_languages(
    config: &serde_json::Value,
) -> std::result::Result<Vec<String>, &'static str> {
    let list = match config.get("languages") {
        None | Some(serde_json::Value::Null) => return Ok(Vec::new()),
        Some(value) => value.as_array().ok_or(SWITCHER_LANGUAGES_ERROR)?,
    };
    list.iter()
        .map(|code| {
            code.as_str()
                .filter(|code| super::language::validate_language_id(code).is_ok())
                .map(str::to_string)
                .ok_or(SWITCHER_LANGUAGES_ERROR)
        })
        .collect()
}

/// A `gather_query` tile's display overrides (`docs/design/display.md`,
/// section 4, "Elsewhere"): `spread` (a name and settings), `row` (a lens,
/// or fields) and `offset` (rows another spread on the page already shows).
/// Each absent is the gather's own.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GatherTileLayout {
    /// The spread the tile draws with.
    pub spread: Option<crate::gather::SpreadChoice>,
    /// How its rows are drawn.
    pub row: Option<crate::gather::RowChoice>,
    /// Rows skipped.
    pub offset: Option<u32>,
}

/// A `gather_query` tile's display overrides, read from its config.
///
/// # Errors
///
/// A message naming the key, when `spread`, `row` or `offset` is there and
/// not of its shape.
pub fn gather_tile_layout(
    config: &serde_json::Value,
) -> std::result::Result<GatherTileLayout, String> {
    let read = |key: &str| config.get(key).filter(|v| !v.is_null()).cloned();
    let spread = read("spread")
        .map(serde_json::from_value::<crate::gather::SpreadChoice>)
        .transpose()
        .map_err(|e| format!("spread: {e}"))?;
    let row = read("row")
        .map(serde_json::from_value::<crate::gather::RowChoice>)
        .transpose()
        .map_err(|e| format!("row: {e}"))?;
    let offset = match read("offset") {
        None => None,
        Some(v) => Some(
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| "offset: not a whole number".to_string())?,
        ),
    };
    Ok(GatherTileLayout {
        spread,
        row,
        offset,
    })
}

/// The item count typed into the tile form; left blank, the default.
///
/// # Errors
///
/// A message saying why, when the text is not a whole number from 1 to 50.
pub fn parse_gather_tile_items(typed: &str) -> std::result::Result<u32, &'static str> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Ok(GATHER_TILE_DEFAULT_ITEMS);
    }
    typed
        .parse::<u32>()
        .ok()
        .filter(|n| GATHER_TILE_ITEMS.contains(n))
        .ok_or(GATHER_TILE_ITEMS_ERROR)
}

/// A `section_menu` tile's settings (B626), read from its config:
/// `max_level`, the deepest heading it lists (2, the default, or 3), and
/// `min_sections`, the fewest headings a page must have for it to be drawn
/// (default 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionMenuSettings {
    /// 2 for second level headings only, 3 for second and third.
    pub max_level: u8,
    /// The fewest sections that draw the menu.
    pub min_sections: u32,
}

impl Default for SectionMenuSettings {
    fn default() -> Self {
        Self {
            max_level: 2,
            min_sections: SECTION_MENU_DEFAULT_MIN,
        }
    }
}

/// The fewest sections a `section_menu` tile draws for when its config
/// names none.
pub const SECTION_MENU_DEFAULT_MIN: u32 = 2;

/// The values a `section_menu` tile's `min_sections` may take.
const SECTION_MENU_MIN: std::ops::RangeInclusive<u32> = 1..=50;

/// Why a section menu's heading levels were refused, worded for whoever set
/// them.
pub const SECTION_MENU_LEVEL_ERROR: &str =
    "Headings must be 2 (second level only) or 3 (second and third level).";

/// Why a section menu's fewest sections was refused, worded for whoever set
/// it.
pub const SECTION_MENU_MIN_ERROR: &str =
    "The fewest sections must be a whole number between 1 and 50.";

/// A `section_menu` tile's settings from its config, each absent one its
/// default.
///
/// # Errors
///
/// [`SECTION_MENU_LEVEL_ERROR`] or [`SECTION_MENU_MIN_ERROR`] when a value
/// is out of range or not a whole number.
pub fn section_menu_settings(
    config: &serde_json::Value,
) -> std::result::Result<SectionMenuSettings, &'static str> {
    let mut settings = SectionMenuSettings::default();
    match config.get("max_level") {
        None | Some(serde_json::Value::Null) => {}
        Some(value) => {
            settings.max_level = value
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .filter(|n| matches!(n, 2 | 3))
                .ok_or(SECTION_MENU_LEVEL_ERROR)?;
        }
    }
    match config.get("min_sections") {
        None | Some(serde_json::Value::Null) => {}
        Some(value) => {
            settings.min_sections = value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| SECTION_MENU_MIN.contains(n))
                .ok_or(SECTION_MENU_MIN_ERROR)?;
        }
    }
    Ok(settings)
}

/// The fewest sections typed into the tile form; left blank, the default.
///
/// # Errors
///
/// [`SECTION_MENU_MIN_ERROR`] when the text is not a whole number from 1 to 50.
pub fn parse_section_menu_min(typed: &str) -> std::result::Result<u32, &'static str> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Ok(SECTION_MENU_DEFAULT_MIN);
    }
    typed
        .parse::<u32>()
        .ok()
        .filter(|n| SECTION_MENU_MIN.contains(n))
        .ok_or(SECTION_MENU_MIN_ERROR)
}

/// Simple glob-style path matching (supports trailing `*` only).
fn path_matches(pattern: &str, path: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        path.starts_with(prefix)
    } else {
        path == pattern
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn make_tile(visibility: serde_json::Value) -> Tile {
        Tile {
            id: Uuid::nil(),
            machine_name: "test".into(),
            label: "Test".into(),
            region: "sidebar".into(),
            tile_type: "custom_html".into(),
            config: serde_json::json!({}),
            visibility,
            weight: 0,
            status: 1,
            plugin: "core".into(),
            stage_id: LIVE_STAGE_ID,
            created: 0,
            changed: 0,
            fields: None,
        }
    }

    #[test]
    fn switcher_languages_reads_a_list_of_codes_or_none() {
        use serde_json::json;
        for none in [
            json!({}),
            json!({ "languages": null }),
            json!({ "languages": [] }),
        ] {
            assert_eq!(switcher_languages(&none), Ok(Vec::new()), "{none}");
        }
        assert_eq!(
            switcher_languages(&json!({ "languages": ["en", "pt-br"] })),
            Ok(vec!["en".to_string(), "pt-br".to_string()])
        );
        for bad in [
            json!("en"),
            json!(["en", 1]),
            json!(["English"]),
            json!([""]),
        ] {
            assert_eq!(
                switcher_languages(&json!({ "languages": bad })),
                Err(SWITCHER_LANGUAGES_ERROR),
                "{bad}"
            );
        }
    }

    #[test]
    fn empty_visibility_always_visible() {
        let tile = make_tile(serde_json::json!({}));
        assert!(tile.is_visible("/", &[], false, None));
        assert!(tile.is_visible("/admin", &[], false, None));
        assert!(tile.is_visible("/", &[], true, None));
        assert!(tile.is_visible("/admin", &[], true, None));
    }

    #[test]
    fn paths_include_filter() {
        let tile = make_tile(serde_json::json!({ "paths": ["/admin/*"] }));
        assert!(tile.is_visible("/admin/people", &[], false, None));
        assert!(!tile.is_visible("/user/login", &[], false, None));
        assert!(tile.is_visible("/admin/people", &[], true, None));
        assert!(!tile.is_visible("/user/login", &[], true, None));
    }

    #[test]
    fn paths_exclude_filter() {
        let tile = make_tile(serde_json::json!({ "paths_exclude": ["/admin/*"] }));
        assert!(!tile.is_visible("/admin/people", &[], false, None));
        assert!(tile.is_visible("/user/login", &[], false, None));
        assert!(!tile.is_visible("/admin/people", &[], true, None));
        assert!(tile.is_visible("/user/login", &[], true, None));
    }

    #[test]
    fn exact_path_match() {
        let tile = make_tile(serde_json::json!({ "paths": ["/about"] }));
        assert!(tile.is_visible("/about", &[], false, None));
        assert!(!tile.is_visible("/about/team", &[], false, None));
    }

    #[test]
    fn role_visibility_filter() {
        let tile = make_tile(serde_json::json!({ "roles": ["administrator"] }));
        let admin_roles = vec!["authenticated".to_string(), "administrator".to_string()];
        let user_roles = vec!["authenticated".to_string()];
        assert!(tile.is_visible("/", &admin_roles, true, None));
        assert!(!tile.is_visible("/", &user_roles, true, None));
        assert!(!tile.is_visible("/", &[], false, None));
    }

    #[test]
    fn role_and_path_combined() {
        let tile = make_tile(serde_json::json!({
            "roles": ["authenticated"],
            "paths": ["/dashboard*"]
        }));
        let roles = vec!["authenticated".to_string()];
        assert!(tile.is_visible("/dashboard", &roles, true, None));
        assert!(!tile.is_visible("/about", &roles, true, None));
        assert!(!tile.is_visible("/dashboard", &[], false, None));
    }

    #[test]
    fn audience_anonymous_shows_only_to_signed_out_visitors() {
        let tile = make_tile(serde_json::json!({ "audience": "anonymous" }));
        assert!(tile.is_visible("/", &[], false, None));
        assert!(!tile.is_visible("/", &["anonymous".to_string()], true, None));
    }

    #[test]
    fn audience_authenticated_shows_only_to_signed_in_users() {
        let tile = make_tile(serde_json::json!({ "audience": "authenticated" }));
        assert!(!tile.is_visible("/", &[], false, None));
        assert!(tile.is_visible("/", &["authenticated".to_string()], true, None));
    }

    #[test]
    fn audience_ignores_the_anonymous_user_role_every_viewer_carries() {
        // Every viewer, signed in or not, can carry "anonymous" in
        // `user_roles` (see routes::helpers::inject_site_context). `audience`
        // is decided from the `authenticated` flag, not that list, so a
        // signed-in viewer who still carries the role is still excluded.
        let tile = make_tile(serde_json::json!({ "audience": "anonymous" }));
        assert!(!tile.is_visible("/", &["anonymous".to_string()], true, None));
    }

    #[test]
    fn audience_combines_with_paths_and_roles() {
        let tile = make_tile(serde_json::json!({
            "audience": "anonymous",
            "paths": ["/dashboard*"]
        }));
        assert!(tile.is_visible("/dashboard", &[], false, None));
        assert!(!tile.is_visible("/dashboard", &[], true, None));
        assert!(!tile.is_visible("/about", &[], false, None));
    }

    #[test]
    fn unknown_audience_value_is_ignored() {
        let tile = make_tile(serde_json::json!({ "audience": "everyone" }));
        assert!(tile.is_visible("/", &[], false, None));
        assert!(tile.is_visible("/", &[], true, None));
    }

    #[test]
    fn item_types_visibility_shows_only_on_matching_item_pages() {
        let tile = make_tile(serde_json::json!({ "item_types": ["article"] }));
        assert!(tile.is_visible("/item/1", &[], false, Some("article")));
        assert!(!tile.is_visible("/item/2", &[], false, Some("recipe")));
        // A page with no item in view never matches: there is no type to
        // compare the rule against.
        assert!(!tile.is_visible("/", &[], false, None));
    }

    #[test]
    fn empty_item_types_is_no_rule() {
        // The tile form shows `[]` as a blank field and saves a blank field
        // as no rule; the two must mean the same, or saving an unrelated
        // edit flips a tile from hidden everywhere to shown everywhere.
        let tile = make_tile(serde_json::json!({ "item_types": [] }));
        assert!(tile.is_visible("/", &[], false, None));
        assert!(tile.is_visible("/item/1", &[], false, Some("article")));
        let blank = make_tile(serde_json::json!({}));
        for (path, item_type) in [("/", None), ("/item/1", Some("article"))] {
            assert_eq!(
                tile.is_visible(path, &[], false, item_type),
                blank.is_visible(path, &[], false, item_type)
            );
        }
    }

    #[test]
    fn item_types_combines_with_roles() {
        let tile = make_tile(serde_json::json!({
            "item_types": ["article"],
            "roles": ["administrator"]
        }));
        let admin_roles = vec!["administrator".to_string()];
        assert!(tile.is_visible("/item/1", &admin_roles, true, Some("article")));
        assert!(!tile.is_visible("/item/1", &[], false, Some("article")));
        assert!(!tile.is_visible("/item/1", &admin_roles, true, Some("recipe")));
    }

    #[test]
    fn path_matches_glob() {
        assert!(path_matches("/admin/*", "/admin/people"));
        assert!(path_matches("/admin/*", "/admin/"));
        assert!(!path_matches("/admin/*", "/user/login"));
        assert!(path_matches("/about", "/about"));
        assert!(!path_matches("/about", "/about/team"));
    }

    #[test]
    fn gather_tile_items_reads_the_config_or_defaults_to_five() {
        assert_eq!(gather_tile_items(&serde_json::json!({})), Ok(5));
        assert_eq!(
            gather_tile_items(&serde_json::json!({ "items": null })),
            Ok(5)
        );
        assert_eq!(gather_tile_items(&serde_json::json!({ "items": 1 })), Ok(1));
        assert_eq!(
            gather_tile_items(&serde_json::json!({ "items": 50 })),
            Ok(50)
        );
        for bad in [
            serde_json::json!(0),
            serde_json::json!(51),
            serde_json::json!(-1),
            serde_json::json!(2.5),
            serde_json::json!("7"),
        ] {
            assert!(gather_tile_items(&serde_json::json!({ "items": bad })).is_err());
        }
    }

    #[test]
    fn gather_tile_route_args_is_off_unless_set_true() {
        assert!(!gather_tile_route_args(&serde_json::json!({})));
        assert!(!gather_tile_route_args(
            &serde_json::json!({ "route_args": false })
        ));
        assert!(!gather_tile_route_args(
            &serde_json::json!({ "route_args": "true" })
        ));
        assert!(gather_tile_route_args(
            &serde_json::json!({ "route_args": true })
        ));
    }

    #[test]
    fn parse_gather_tile_items_takes_blank_as_the_default() {
        assert_eq!(parse_gather_tile_items(""), Ok(5));
        assert_eq!(parse_gather_tile_items(" 12 "), Ok(12));
        for bad in ["0", "51", "-3", "five", "2.5"] {
            assert!(parse_gather_tile_items(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_section_menu_lists_second_level_headings_and_needs_two_by_default() {
        assert_eq!(
            section_menu_settings(&serde_json::json!({})).unwrap(),
            SectionMenuSettings {
                max_level: 2,
                min_sections: 2
            }
        );
        assert_eq!(
            section_menu_settings(&serde_json::json!({ "max_level": 3, "min_sections": 5 }))
                .unwrap(),
            SectionMenuSettings {
                max_level: 3,
                min_sections: 5
            }
        );
        for bad in [
            serde_json::json!({ "max_level": 4 }),
            serde_json::json!({ "max_level": "3" }),
            serde_json::json!({ "min_sections": 0 }),
            serde_json::json!({ "min_sections": 51 }),
        ] {
            assert!(section_menu_settings(&bad).is_err(), "{bad}");
        }
        assert_eq!(parse_section_menu_min(" "), Ok(2));
        assert_eq!(parse_section_menu_min("3"), Ok(3));
        assert!(parse_section_menu_min("0").is_err());
    }
}
