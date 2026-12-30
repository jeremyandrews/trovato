//! Tile (block) model for placing content in page regions.
//!
//! A [`Tile`] is one placement of a tile item with that item's settings
//! (BG15 part 15): `tile_store.rs` says how the two are stored.

use crate::content::translation;
use crate::tenant_scope::scoped_sql as scoped;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::stage::LIVE_STAGE_ID;
use super::tile_conditions::PageFacts;
use super::tile_placement::{MAX_PER_THEME, Placement};
use super::tile_store::{self, Placed, StoreError, TileRow, tiles_sql};

/// [`scoped`] for a statement that lists tiles, which outside a scope leaves
/// out what other sites were seeded with.
fn own_tiles(sql: &str) -> String {
    crate::services::site_menu::without_seeded_tiles(&scoped(sql))
}

/// Tile record: a placement and the tile it draws.
///
/// Its `id`, `machine_name`, `region`, `weight` and `visibility` are the
/// placement's; its `label`, `tile_type`, `config` and dates the tile's. It is
/// shown (`status` 1) when the placement is and the tile is published. Its
/// `plugin` is always `core` and its `stage_id` Live.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// read as `tile.fields`: set for a tile of a type of the site's own, and
    /// when a tile item is drawn by itself
    /// ([`crate::services::tile::render_tile_item_html`]). Left out of what
    /// any other tile serializes to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<serde_json::Value>,
    /// Where it is stored and as what; `None` for one that was not read from
    /// the database. Never serialized.
    #[serde(skip)]
    pub placed: Option<Box<Placed>>,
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

impl CreateTile {
    /// The tile this asks for, with its defaults.
    fn into_tile(self) -> Tile {
        let now = chrono::Utc::now().timestamp();
        Tile {
            id: Uuid::now_v7(),
            machine_name: self.machine_name,
            label: self.label,
            region: self.region.unwrap_or_else(|| "sidebar".to_string()),
            tile_type: self.tile_type.unwrap_or_else(|| "custom_html".to_string()),
            config: self.config.unwrap_or_else(|| serde_json::json!({})),
            visibility: self.visibility.unwrap_or_else(|| serde_json::json!({})),
            weight: self.weight.unwrap_or(0),
            status: self.status.unwrap_or(1),
            plugin: self
                .plugin
                .unwrap_or_else(|| crate::plugin::names::CORE.to_string()),
            stage_id: self.stage_id.unwrap_or(LIVE_STAGE_ID),
            created: now,
            changed: now,
            fields: None,
            placed: None,
        }
    }
}

/// A tile and its words in another language, not laid over it yet.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct TranslatedTile {
    #[sqlx(flatten)]
    tile: Tile,
    words: Option<sqlx::types::Json<TileWords>>,
}

/// The words a translation of a tile holds.
#[derive(Debug, Deserialize)]
struct TileWords {
    title: String,
    fields: Option<serde_json::Value>,
}

impl TranslatedTile {
    /// The tile as a page in the language draws it, `definitions` being the
    /// fields of the type named.
    pub(crate) fn into_tile(
        self,
        definitions: impl Fn(&str) -> Vec<trovato_sdk::types::FieldDefinition>,
    ) -> Tile {
        let mut tile = self.tile;
        if let Some(sqlx::types::Json(words)) = self.words {
            translation::overlay_title(&mut tile.label, &words.title);
            if let Some(fields) = &words.fields {
                tile.overlay_words(fields, &definitions);
            }
        }
        tile
    }
}

impl Tile {
    /// Create a new tile: a tile item and the placement that draws it, both
    /// with one id.
    pub async fn create(pool: &PgPool, input: CreateTile) -> Result<Self> {
        Ok(Self::create_within(pool, input, i64::MAX).await??)
    }

    /// [`Self::create`], unless a tile of the request's site already has the
    /// machine name, or the site draws as many tiles as it may
    /// ([`MAX_PER_THEME`]): `None` then, and nothing is stored. Two calls at
    /// once store one tile, and never one too many.
    ///
    /// Takes the lock a theme takes to place its tiles
    /// (`crate::theme::default_tiles::lock_names`).
    pub async fn create_named(pool: &PgPool, input: CreateTile) -> Result<Option<Self>> {
        Ok(Self::create_within(pool, input, MAX_PER_THEME).await?.ok())
    }

    /// Store a new tile where the site has fewer than `most`, or say why not.
    async fn create_within(
        pool: &PgPool,
        input: CreateTile,
        most: i64,
    ) -> Result<std::result::Result<Self, StoreError>> {
        let tenant = crate::tenant_scope::write_tenant();
        let tile = input.into_tile();
        let mut tx = pool.begin().await.context("failed to begin")?;
        crate::theme::default_tiles::lock_names(&mut tx, tenant).await?;
        // Counted under the lock: before it, two at once both find a place.
        if most < i64::MAX && Placement::count_for(&mut tx, "").await? >= most {
            return Ok(Err(StoreError::Refused {
                name: tile.machine_name,
                why: format!("its site has {most} tiles already"),
            }));
        }
        let (row, notes) = TileRow::of(&mut tx, &tile, tenant, None).await?;
        match row.insert(&mut tx).await {
            Ok(()) => {}
            Err(StoreError::Failed(error)) => return Err(error),
            Err(refused) => return Ok(Err(refused)),
        }
        let made = Self::read(&mut *tx, tile.id)
            .await?
            .context("the tile just stored is not there")?;
        tx.commit().await.context("failed to commit the tile")?;
        row.keep_patterns();
        say(&tile, &notes);
        Ok(Ok(made))
    }

    /// Whether a tile of the request's site has this machine name.
    pub async fn name_is_taken(pool: &PgPool, machine_name: &str) -> Result<bool> {
        tile_store::name_is_taken(
            pool,
            crate::tenant_scope::write_tenant(),
            machine_name,
            None,
        )
        .await
    }

    /// How many places the request's site draws tiles in, for every theme.
    pub(crate) async fn count_here(pool: &PgPool) -> Result<i64> {
        let mut conn = pool.acquire().await?;
        Placement::count_for(&mut conn, "").await
    }

    /// Find a tile by ID.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        Self::read(pool, id).await
    }

    async fn read(db: impl sqlx::PgExecutor<'_>, id: Uuid) -> Result<Option<Self>> {
        sqlx::query_as::<_, Tile>(AssertSqlSafe(scoped(tiles_sql!(
            "SELECT *",
            "WHERE id = $1 /*TENANT*/"
        ))))
        .bind(id)
        .fetch_optional(db)
        .await
        .context("failed to fetch tile by id")
    }

    /// Find a tile by machine name.
    pub async fn find_by_machine_name(pool: &PgPool, machine_name: &str) -> Result<Option<Self>> {
        let tile = sqlx::query_as::<_, Tile>(AssertSqlSafe(scoped(tiles_sql!(
            "SELECT *",
            "WHERE machine_name = $1 /*TENANT*/"
        ))))
        .bind(machine_name)
        .fetch_optional(pool)
        .await
        .context("failed to fetch tile by machine_name")?;

        Ok(tile)
    }

    /// List all tiles, ordered by region then weight.
    pub async fn list_all(pool: &PgPool) -> Result<Vec<Self>> {
        let tiles = sqlx::query_as::<_, Tile>(AssertSqlSafe(own_tiles(tiles_sql!(
            "SELECT *",
            "WHERE true /*TENANT*//*SEEDED*/ \
             ORDER BY region ASC, weight ASC, label ASC, id ASC"
        ))))
        .fetch_all(pool)
        .await
        .context("failed to list tiles")?;

        Ok(tiles)
    }

    /// List active tiles for a region and stage, drawn under every theme,
    /// ordered by weight.
    pub async fn list_by_region(pool: &PgPool, region: &str, stage_id: Uuid) -> Result<Vec<Self>> {
        let mut tiles = Self::list_active(pool, stage_id).await?;
        tiles.retain(|tile| tile.region == region);
        Ok(tiles)
    }

    /// List every active tile of a stage drawn under every theme, in one
    /// statement, ordered by weight then label: the page groups them by region
    /// (`TileService::render_regions`).
    pub async fn list_active(pool: &PgPool, stage_id: Uuid) -> Result<Vec<Self>> {
        Self::list_active_under(pool, "", stage_id).await
    }

    /// [`Self::list_active`], with those drawn under `theme` alone.
    pub async fn list_active_under(
        pool: &PgPool,
        theme: &str,
        stage_id: Uuid,
    ) -> Result<Vec<Self>> {
        let tiles = sqlx::query_as::<_, Tile>(AssertSqlSafe(own_tiles(tiles_sql!(
            "SELECT *",
            "WHERE theme IN ('', $1) AND stage_id = $2 AND status = 1 /*TENANT*//*SEEDED*/ \
             ORDER BY weight ASC, label ASC, id ASC"
        ))))
        .bind(theme)
        .bind(stage_id)
        .fetch_all(pool)
        .await
        .context("failed to list active tiles")?;

        Ok(tiles)
    }

    /// [`Self::list_active_under`], each with its published words in
    /// `language` where it has some, in the same one statement and the same
    /// order: that of the tiles' own labels, whatever the page's language.
    pub(crate) async fn list_active_translated(
        pool: &PgPool,
        theme: &str,
        stage_id: Uuid,
        language: &str,
    ) -> Result<Vec<TranslatedTile>> {
        sqlx::query_as::<_, TranslatedTile>(AssertSqlSafe(own_tiles(tiles_sql!(
            "SELECT *, (SELECT jsonb_build_object('title', w.title, 'fields', w.fields) \
             FROM item_translation w \
             WHERE w.item_id = tile.tile_id AND w.language = $3) AS words",
            "WHERE theme IN ('', $1) AND stage_id = $2 AND status = 1 /*TENANT*//*SEEDED*/ \
             ORDER BY weight ASC, label ASC, id ASC"
        ))))
        .bind(theme)
        .bind(stage_id)
        .bind(language)
        .fetch_all(pool)
        .await
        .context("failed to list active tiles with their translations")
    }

    /// Update a tile: what the input names, the rest as it is. Its words, type
    /// and settings change wherever it is placed, the rest here alone.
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
        let mut tx = pool.begin().await.context("failed to begin")?;
        let Some((stored, tenant)) =
            tile_store::lock(&mut tx, id, crate::tenant_scope::tenant()).await?
        else {
            return Ok(None);
        };
        if before.is_some_and(|before| {
            (&before.tile_type, &before.config, &before.visibility)
                != (&stored.tile_type, &stored.config, &stored.visibility)
        }) {
            return Ok(None);
        }
        let mut tile = stored.clone();
        tile.label = input.label.unwrap_or(tile.label);
        tile.region = input.region.unwrap_or(tile.region);
        tile.tile_type = input.tile_type.unwrap_or(tile.tile_type);
        tile.config = input.config.unwrap_or(tile.config);
        tile.visibility = input.visibility.unwrap_or(tile.visibility);
        tile.weight = input.weight.unwrap_or(tile.weight);
        tile.status = input.status.unwrap_or(tile.status);
        tile.stage_id = input.stage_id.unwrap_or(tile.stage_id);
        tile.changed = chrono::Utc::now().timestamp();
        let (row, notes) = TileRow::of(&mut tx, &tile, tenant, Some(&stored)).await?;
        row.store(&mut tx, &stored).await?;
        let updated = Self::read(&mut *tx, id).await?;
        tx.commit().await.context("failed to update tile")?;
        row.keep_patterns();
        tile_store::written(tenant);
        say(&tile, &notes);
        Ok(updated)
    }

    /// Delete a tile from where it is placed, and the tile itself when nothing
    /// else places it.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        let mut tx = pool.begin().await.context("failed to begin")?;
        let gone = tile_store::delete(&mut tx, &[id], crate::tenant_scope::tenant()).await?;
        tx.commit().await.context("failed to delete tile")?;
        gone.iter().copied().for_each(tile_store::written);
        Ok(!gone.is_empty())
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
    ///
    /// What they are stored as is judged ([`super::tile_conditions`]). A
    /// condition on the page's language, which no rule here can give, holds on
    /// no page then: a page is judged by [`Self::is_shown_on`].
    pub fn is_visible(
        &self,
        path: &str,
        user_roles: &[String],
        authenticated: bool,
        item_type: Option<&str>,
    ) -> bool {
        self.is_shown_on(&PageFacts::new(
            path,
            "",
            authenticated,
            user_roles,
            item_type,
        ))
    }

    /// Whether the tile's visibility lets it on `page`.
    pub fn is_shown_on(&self, page: &PageFacts<'_>) -> bool {
        match &self.placed {
            Some(placed) => match &placed.conditions {
                Some(conditions) => conditions.hold(page),
                None => {
                    tracing::warn!(tile = %self.machine_name, "the conditions of a tile cannot be read");
                    false
                }
            },
            None => tile_store::rules_of(&self.visibility, None)
                .is_ok_and(|rules| !rules.hidden && rules.conditions.hold(page)),
        }
    }
}

/// Say in the log what a write of `tile` did not carry over as it stood.
fn say(tile: &Tile, notes: &[String]) {
    for note in notes {
        tracing::warn!(tile = %tile.machine_name, id = %tile.id, "{note}");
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
            placed: None,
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
        let path_matches = |pattern: &str, path: &str| {
            make_tile(serde_json::json!({ "paths": [pattern] })).is_visible(path, &[], false, None)
        };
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
