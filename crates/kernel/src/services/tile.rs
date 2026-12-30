//! Tile rendering service.
//!
//! Loads visible tiles for a given region/stage/path and renders them to HTML.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context as _, Result};
use sqlx::PgPool;

use crate::content::tile_kind::TileRenderer;
use crate::menu::MenuTreeLink;
use crate::middleware::language::NO_LANGUAGE;
use crate::models::tile::{
    CreateTile, TITLE_HEADING_DEFAULT, Tile, UpdateTile, gather_tile_hides_title,
    gather_tile_items, gather_tile_layout, gather_tile_route_args, switcher_languages,
    tile_title_heading,
};
use crate::models::tile_conditions::{Judging, PageFacts};
use crate::models::tile_placement;
use crate::routes::gather::{gather_page_path, query_language};
use crate::routes::helpers::{TranslationLink, html_escape};
use crate::services::audit::AuditTrail;
use crate::state::AppState;
use crate::tap::UserContext;

/// What rendering a tile needs from the request it is rendered for.
///
/// One struct rather than an argument per need, because tiles that show real
/// content need to know who is looking and in what language, and the menus
/// already built for this render.
pub struct TileRenderContext<'a> {
    /// The application, for the theme engine and the services tiles read.
    pub state: &'a AppState,
    /// The request's session, for a tile that renders a form (`user_login`):
    /// the form's CSRF token is issued into it only when such a tile is drawn,
    /// so a page without one starts no session for an anonymous visitor.
    pub session: &'a tower_sessions::Session,
    /// Who is looking.
    pub viewer: &'a UserContext,
    /// The language the page is rendered in.
    pub language: &'a str,
    /// The role names tile visibility rules are matched against.
    pub roles: &'a [String],
    /// Every config menu as a tree for this viewer, by name, as the page
    /// context carries it in `menus_by_name`.
    pub menus_by_name: &'a BTreeMap<String, Vec<MenuTreeLink>>,
    /// Which of the standard menus the page template can draw itself a tile
    /// draws here, with the account menu's entries from elsewhere.
    pub standard_menus: &'a super::standard_menus::Drawn,
    /// The page's root values, as the page context carries them in
    /// `page_root` (see `content::page_builder::page_root_values`): every
    /// tile template receives them, so a tile can follow a page's settings.
    pub page_root: &'a serde_json::Value,
    /// The address this page is read at, as asked for: `requested_path` in
    /// the page context, the language switcher's own address for the active
    /// language.
    pub current_path: &'a str,
    /// Every language this page can be read in and its address there, when
    /// the route knows (an item page does; most others do not). `None` for a
    /// tile to fall back to a language's front page, the same way a crawler
    /// is offered no `hreflang` alternate at all for a page with none.
    pub translations: Option<&'a [TranslationLink]>,
    /// The item this page shows (B186): an item page sets this; every other
    /// route leaves it `None`, since there is no single item in view. Read by
    /// [`Tile::is_visible`]'s `item_types` rule and by a `gather_query` tile's
    /// `CurrentItem`/`CurrentItemField` contextual values, so one tile
    /// placed in a region can filter out, or filter by a field of, the item
    /// it is rendered beside.
    pub current_item: Option<&'a crate::models::Item>,
    /// The `h2` and `h3` of the page's rendered body, for an "On this page"
    /// tile: an item page sets them; `None` elsewhere.
    pub headings: Option<&'a [crate::content::headings::Heading]>,
    /// The body of a page whose headings are read only when a tile asks
    /// (B626): a gather page and a page a plugin draws set it, so a section
    /// menu tile can list their sections; `None` elsewhere. Asking anchors
    /// the body; a page whose tiles never ask keeps it as written.
    pub sections: Option<&'a crate::content::headings::PageSections>,
    /// The arguments of the gather route this page was reached by (B415a):
    /// the route's path segments by name, and the gather arguments they map
    /// to. `None` on a page that is no gather route. A `gather_query` tile
    /// whose config sets `"route_args": true` runs its gather with them.
    pub route_args: Option<&'a HashMap<String, String>>,
    /// Whether the AI switch allows visitor chat (B409b): a `chat` tile is
    /// left off the page while it does not, rather than drawn and refused.
    pub visitor_chat: bool,
    /// The stylesheets and modules the tiles' spreads need, collected while
    /// the regions are drawn and attached to the page once
    /// ([`crate::routes::helpers::merge_page_assets`]).
    pub assets: &'a TileAssets,
}

/// The stylesheets and modules a page's tiles need, each once, and what judging
/// where they show has compiled.
#[derive(Debug, Default)]
pub struct TileAssets {
    inner: parking_lot::Mutex<(Vec<String>, Vec<String>)>,
    judging: std::sync::Arc<Judging>,
}

impl TileAssets {
    /// The path patterns the page's tiles have compiled so far, and the time
    /// that took.
    pub fn judging(&self) -> &std::sync::Arc<Judging> {
        &self.judging
    }

    /// Add a tile's stylesheets and modules.
    pub fn add(&self, stylesheets: &[String], scripts: &[String]) {
        let mut inner = self.inner.lock();
        for s in stylesheets {
            if !inner.0.contains(s) {
                inner.0.push(s.clone());
            }
        }
        for s in scripts {
            if !inner.1.contains(s) {
                inner.1.push(s.clone());
            }
        }
    }

    /// Everything added: `(stylesheets, scripts)`.
    pub fn take(&self) -> (Vec<String>, Vec<String>) {
        std::mem::take(&mut *self.inner.lock())
    }
}

impl TileRenderContext<'_> {
    /// The page at `path` as a tile's conditions judge it, what they compile
    /// counted with the page's.
    fn page_at(&self, path: &str) -> PageFacts<'_> {
        PageFacts::new(
            path,
            self.language,
            self.viewer.authenticated,
            self.roles,
            self.current_item.map(|item| item.item_type.as_str()),
        )
        .counted_in(self.assets.judging())
    }
}

/// The active tiles of one page, as a route that needs to know which of its
/// regions hold one hands them to the page that draws them
/// ([`crate::routes::helpers::inject_site_context_with_sections`]).
#[derive(Debug, Default)]
pub struct PageTiles {
    /// Every active tile ([`TileService::active_under`]).
    pub active: Vec<Tile>,
    /// Those drawn already ([`draw_first`]), by id: their HTML, or `None` for
    /// one with nothing to show this viewer. The page does not draw them
    /// again.
    pub drawn: HashMap<uuid::Uuid, Option<String>>,
    /// What the tiles drawn already need attached to the page.
    pub assets: TileAssets,
}

/// Service for loading and rendering tiles.
pub struct TileService {
    db: PgPool,
    audit: AuditTrail,
}

impl TileService {
    /// Create a new tile service.
    pub fn new(db: PgPool, audit: AuditTrail) -> Self {
        Self { db, audit }
    }

    /// Record one tile write in the audit log.
    async fn audit(&self, action: &str, tile: &Tile) {
        self.audit
            .record(
                action,
                "tile",
                tile.id,
                None,
                serde_json::json!({ "machine_name": tile.machine_name, "region": tile.region }),
            )
            .await;
    }

    /// Create a tile.
    ///
    /// Tile writes go through here rather than the model so that what a tile
    /// write must also do has one place to live. Today there is nothing more:
    /// tiles are read per render, not cached (their compiled path patterns are,
    /// by their own text), and the kernel defines no tile taps.
    pub async fn create(&self, input: CreateTile) -> Result<Tile> {
        let tile = Tile::create(&self.db, input).await?;
        crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
        self.audit("create", &tile).await;
        Ok(tile)
    }

    /// [`Self::create`], unless another tile here has the machine name or the
    /// site has as many as it may: `None` then, and nothing is stored or
    /// recorded.
    pub async fn create_named(&self, input: CreateTile) -> Result<Option<Tile>> {
        let tile = Tile::create_named(&self.db, input).await?;
        if let Some(tile) = &tile {
            crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
            self.audit("create", tile).await;
        }
        Ok(tile)
    }

    /// [`Self::update`] of a tile whose settings are still those of `before`
    /// ([`Tile::update_from`]); `None` when they are not.
    pub async fn update_from(&self, before: &Tile, input: UpdateTile) -> Result<Option<Tile>> {
        let tile = Tile::update_from(&self.db, before, input).await?;
        if let Some(tile) = &tile {
            crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
            self.audit("update", tile).await;
        }
        Ok(tile)
    }

    /// Update a tile. `None` when there is no such tile.
    pub async fn update(&self, id: uuid::Uuid, input: UpdateTile) -> Result<Option<Tile>> {
        let tile = Tile::update(&self.db, id, input).await?;
        if let Some(tile) = &tile {
            crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
            self.audit("update", tile).await;
        }
        Ok(tile)
    }

    /// Delete a tile. `false` when there is no such tile.
    pub async fn delete(&self, id: uuid::Uuid) -> Result<bool> {
        let deleted = Tile::delete(&self.db, id).await?;
        if deleted {
            crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
            self.audit
                .record("delete", "tile", id, None, serde_json::json!({}))
                .await;
        }
        Ok(deleted)
    }

    /// Every active tile of the live site drawn under every theme, in the order
    /// a region draws them.
    pub async fn active(&self) -> Result<Vec<Tile>> {
        self.active_under("").await
    }

    /// [`Self::active`], with those drawn under `theme` alone, in their own
    /// words.
    pub async fn active_under(&self, theme: &str) -> Result<Vec<Tile>> {
        Tile::list_active_under(&self.db, theme, crate::models::stage::LIVE_STAGE_ID).await
    }

    /// The tiles of a page of `state`'s site under `theme`, in `language`:
    /// [`Self::active_under`], with the published words of each in a language
    /// that shows translations ([`crate::routes::gather::query_language`]). One
    /// statement in either case.
    pub async fn of_page(
        &self,
        state: &AppState,
        theme: &str,
        language: &str,
    ) -> Result<Vec<Tile>> {
        let Some(language) = crate::routes::gather::query_language(state, language) else {
            return self.active_under(theme).await;
        };
        let live = crate::models::stage::LIVE_STAGE_ID;
        let tiles = Tile::list_active_translated(&self.db, theme, live, &language).await?;
        let types = state.content_types();
        let fields = |name: &str| types.get(name).map(|own| own.fields).unwrap_or_default();
        Ok(tiles.into_iter().map(|t| t.into_tile(fields)).collect())
    }

    /// Render the visible ones of `tiles` ([`Self::of_page`]) in every region
    /// of `regions` as HTML, keyed by region machine name; one that `drawn`
    /// holds is taken from there ([`PageTiles`]).
    ///
    /// A region with no visible tile is absent from the map, so a template
    /// emits no markup for it. A tile in a region `regions` does not list is
    /// left alone: it stays stored and shows again under a theme that
    /// declares its region.
    pub async fn render_regions(
        &self,
        regions: &[crate::theme::regions::Region],
        tiles: &[Tile],
        drawn: &HashMap<uuid::Uuid, Option<String>>,
        path: &str,
        render: &TileRenderContext<'_>,
    ) -> std::collections::HashMap<String, String> {
        let page = render.page_at(path);
        let mut by_region: std::collections::HashMap<&str, Vec<&Tile>> =
            std::collections::HashMap::new();
        for tile in tiles {
            by_region
                .entry(tile.region.as_str())
                .or_default()
                .push(tile);
        }
        let mut out = std::collections::HashMap::new();
        for region in regions {
            let Some(in_region) = by_region.get(region.name.as_str()) else {
                continue;
            };
            let mut html = String::new();
            for tile in in_region {
                if !tile.is_shown_on(&page) {
                    continue;
                }
                if let Some(done) = drawn.get(&tile.id) {
                    html.push_str(done.as_deref().unwrap_or_default());
                } else if let Some(tile_html) = render_tile_html(tile, render).await {
                    html.push_str(&tile_html);
                }
            }
            if !html.is_empty() {
                out.insert(region.name.clone(), html);
            }
        }
        out
    }

    /// Render the tile items placed in every region of `regions` under `theme`
    /// as HTML, keyed by region machine name (BG15 part 14): what
    /// [`Self::render_regions`] does, with each tile's words in the page's
    /// language, by weight and then the tile's own title, whatever the page's
    /// language. No page is drawn from here: a page's tiles are read in one
    /// statement ([`Self::of_page`]).
    ///
    /// Two statements whatever the number of placements: the placements of the
    /// regions, then the tiles of those whose conditions hold, each with its
    /// renderer and its words in the page's language; the second only when
    /// there are any. A tile is drawn when it is published on Live; a region
    /// `regions` does not list keeps its placements undrawn.
    ///
    /// # Errors
    ///
    /// When the placements or their tiles cannot be read.
    pub async fn render_placed_regions(
        &self,
        theme: &str,
        regions: &[crate::theme::regions::Region],
        path: &str,
        render: &TileRenderContext<'_>,
    ) -> Result<HashMap<String, String>> {
        let names: Vec<&str> = regions.iter().map(|r| r.name.as_str()).collect();
        let page = render.page_at(path);
        let mut placements = tile_placement::of_page(&self.db, theme, &names).await?;
        placements.retain(|placement| match &placement.conditions {
            Some(conditions) => conditions.hold(&page),
            None => {
                tracing::warn!(placement = %placement.machine_name, "the conditions of a tile placement cannot be read");
                false
            }
        });
        if placements.is_empty() {
            return Ok(HashMap::new());
        }
        let tiles = placed_tiles(&self.db, &placements, render).await?;
        // `tiles` is in title order, so a tile's place in it is its title's.
        let place: HashMap<uuid::Uuid, usize> = tiles
            .iter()
            .enumerate()
            .map(|(n, tile)| (tile.item.id, n))
            .collect();
        placements.sort_by(|a, b| {
            (a.weight, place.get(&a.tile_id), &a.machine_name).cmp(&(
                b.weight,
                place.get(&b.tile_id),
                &b.machine_name,
            ))
        });
        let mut out: HashMap<String, String> = HashMap::new();
        for placement in &placements {
            let Some(tile) = place.get(&placement.tile_id).map(|n| &tiles[*n]) else {
                continue;
            };
            let Some(renderer) = tile.renderer() else {
                tracing::warn!(item_type = %tile.item.item_type, "tile type names no renderer");
                continue;
            };
            let at = TilePlacement {
                id: placement.id,
                machine_name: &placement.machine_name,
                region: &placement.region,
            };
            let row = tile_of_item(&tile.item, renderer, &at);
            if let Some(html) = render_as(&row, Some(renderer), render).await {
                out.entry(placement.region.clone())
                    .or_default()
                    .push_str(&html);
            }
        }
        Ok(out)
    }
}

/// A placed tile item as a page draws it.
#[derive(sqlx::FromRow)]
struct PlacedTile {
    /// The item, its translation into the page's language laid over it.
    #[sqlx(flatten)]
    item: crate::models::Item,
    /// The renderer its type's settings name.
    renderer_name: Option<String>,
    words_title: Option<String>,
    words_fields: Option<serde_json::Value>,
}

impl PlacedTile {
    fn renderer(&self) -> Option<TileRenderer> {
        crate::content::tile_kind::seeded_renderer(&self.item.item_type)
            .or_else(|| TileRenderer::from_name(self.renderer_name.as_deref()?))
    }
}

/// The statement of [`placed_tiles`], with the words of a translation as
/// `$words`, from the table joined as `$join`.
macro_rules! placed_tiles_sql {
    ($words:literal, $join:literal) => {
        concat!(
            "SELECT i.id, i.current_revision_id, i.type, i.title, i.author_id, i.status, \
             i.created, i.changed, i.promote, i.sticky, i.fields, i.stage_id, i.language, \
             i.item_group_id, i.retention_days, i.comment_mode, i.kind, \
             t.settings->'tile'->>'renderer' AS renderer_name, ",
            $words,
            " FROM item i JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE ",
            $join,
            " WHERE i.id = ANY($1) AND i.tenant_id = $2 AND i.kind = $3 AND i.stage_id = $4 \
             AND i.status = 1 ORDER BY i.title, i.id"
        )
    };
}

/// Without the translation plugin, no translation is shown.
const PLACED_TILES: &str =
    placed_tiles_sql!("NULL::text AS words_title, NULL::jsonb AS words_fields", "");

/// With it: the words in the language `$5` beside each tile that has them.
const PLACED_TILES_TRANSLATED: &str = placed_tiles_sql!(
    "w.title AS words_title, w.fields AS words_fields",
    "LEFT JOIN item_translation w ON w.item_id = i.id AND w.language = $5"
);

/// The published Live tile items of the request's site that `placements` name,
/// in the order of their titles, in the page's language: one statement.
async fn placed_tiles(
    db: &PgPool,
    placements: &[tile_placement::Placement],
    render: &TileRenderContext<'_>,
) -> Result<Vec<PlacedTile>> {
    let ids: std::collections::BTreeSet<uuid::Uuid> =
        placements.iter().map(|p| p.tile_id).collect();
    let translated = render
        .state
        .is_plugin_enabled(crate::plugin::names::CONTENT_TRANSLATION);
    let sql = if translated {
        PLACED_TILES_TRANSLATED
    } else {
        PLACED_TILES
    };
    let mut query = sqlx::query_as::<_, PlacedTile>(sql)
        .bind(ids.into_iter().collect::<Vec<_>>())
        .bind(crate::tenant_scope::write_tenant())
        .bind(crate::content::kind::TILE_CODE)
        .bind(crate::models::stage::LIVE_STAGE_ID);
    if translated {
        query = query.bind(render.language);
    }
    let mut tiles = query
        .fetch_all(db)
        .await
        .context("failed to read the placed tiles")?;
    for tile in &mut tiles {
        if let Some(title) = tile.words_title.take() {
            crate::content::translation::overlay_title(&mut tile.item.title, &title);
        }
        if let Some(words) = tile.words_fields.take()
            && let Some(own) = render.state.content_types().get(&tile.item.item_type)
        {
            crate::content::translation::overlay_words(&mut tile.item.fields, &words, &own.fields);
        }
    }
    Ok(tiles)
}

/// The tiles drawn before the page's own content, by id, and the regions known
/// to hold one ([`draw_first`]).
pub type DrawnFirst = (
    HashMap<uuid::Uuid, Option<String>>,
    std::collections::BTreeSet<String>,
);

/// Draw, before the page's own content, the visible ones of `tiles` in
/// `regions` on the page at `path`, which shows no single item: what a
/// theme's sidebars take from the content's width depends on which of them
/// hold a tile, and only drawing one tells whether it has anything to show.
///
/// A menu is left for the page, whose menus `render` need not hold yet; its
/// region is filled all the same. So is a tile that reads the content (a
/// section menu, a docs display) or whether visitor chat is on: a sidebar
/// that holds nothing else is taken for empty, and the content for wider than
/// it is, never for narrower.
pub async fn draw_first(
    tiles: &[Tile],
    regions: &[&str],
    path: &str,
    render: &TileRenderContext<'_>,
) -> DrawnFirst {
    let (mut drawn, mut filled) = DrawnFirst::default();
    let page = render.page_at(path);
    for tile in tiles {
        if !regions.contains(&tile.region.as_str()) || !tile.is_shown_on(&page) {
            continue;
        }
        let shows = if draws_alone(tile) {
            let html = render_tile_html(tile, render).await;
            let shows = html.is_some();
            drawn.insert(tile.id, html);
            shows
        } else {
            // A bar of links and the account links always have something to
            // show; the other standard menus draw nothing when empty.
            tile.tile_type == "menu"
                && matches!(
                    super::standard_menus::display_of(&tile.config),
                    "" | "main_nav" | "account_nav"
                )
        };
        if shows {
            filled.insert(tile.region.clone());
        }
    }
    (drawn, filled)
}

/// Whether `tile` can be drawn before the page's content and menus are known.
fn draws_alone(tile: &Tile) -> bool {
    matches!(
        renderer_of(tile),
        Some(
            TileRenderer::Text
                | TileRenderer::Gather
                | TileRenderer::LanguageSwitcher
                | TileRenderer::UserLogin
                | TileRenderer::SearchForm
        )
    )
}

/// The renderer that draws `tile`: the one its type names, which for a type of
/// the site's own its `tile_type` does not say.
fn renderer_of(tile: &Tile) -> Option<TileRenderer> {
    match &tile.placed {
        Some(placed) => placed.renderer,
        None => TileRenderer::of_tile_type(&tile.tile_type),
    }
}

/// The role names tile visibility rules are matched against for `viewer`:
/// their real role machine names (`administrator` is a role like any other),
/// or the built in ones of a viewer without any.
pub fn viewer_roles(viewer: &UserContext) -> Vec<String> {
    use crate::models::role::well_known;
    let mut roles = viewer.roles().to_vec();
    if roles.is_empty() {
        roles.push(well_known::ANONYMOUS_MACHINE_NAME.to_string());
        if viewer.authenticated {
            roles.push(well_known::AUTHENTICATED_MACHINE_NAME.to_string());
        }
    }
    roles
}

/// Render a single tile to an HTML string: its body by type, in the wrapper.
///
/// `None` when the tile has nothing it may show this viewer, and so is left
/// off the page entirely rather than drawn as an empty box.
///
/// The future [`render_as`] gives, not one of its own around it: a page
/// draws every tile through here, and a layer more would add its frame to
/// every poll of the page.
fn render_tile_html<'a>(
    tile: &'a Tile,
    render: &'a TileRenderContext<'a>,
) -> impl std::future::Future<Output = Option<String>> + 'a {
    render_as(tile, renderer_of(tile), render)
}

/// Where a tile item is drawn (BG15 part 13): what a placement holds. Its
/// machine name and id name the tile's CSS class and element id, and its
/// region the width a gather's spread draws for.
#[derive(Debug, Clone, Copy)]
pub struct TilePlacement<'a> {
    /// The placement's id: the search form's element ids are made from it.
    pub id: uuid::Uuid,
    /// The placement's machine name (`tile--{name}`, `tile-{name}`).
    pub machine_name: &'a str,
    /// The region it is drawn in.
    pub region: &'a str,
}

/// Render a tile item (kind [`crate::content::kind::TILE_CODE`]) placed at
/// `placement`: exactly what a [`Tile`] with the same settings renders
/// ([`crate::content::tile_kind::config_of`]), through the same renderers,
/// old CSS classes and template names included (a `basic` tile is drawn as
/// `custom_html`). A site's own fields reach the type's template
/// (`elements/tile--{type}.html`) as `tile.fields`.
///
/// `None`, and so no tile, for an item that is not a published tile item, a
/// type that names no renderer the kernel has, or a tile with nothing to show
/// this viewer. Whether the placement's conditions hold is the caller's to
/// judge, before this. One statement for a type the kernel did not seed, to
/// read its renderer; none for the seeded ones.
pub async fn render_tile_item_html(
    item: &crate::models::Item,
    placement: &TilePlacement<'_>,
    render: &TileRenderContext<'_>,
) -> Option<String> {
    if item.kind != crate::content::kind::TILE_CODE || item.status != 1 {
        return None;
    }
    let renderer = match crate::content::tile_kind::seeded_renderer(&item.item_type) {
        Some(renderer) => renderer,
        None => {
            let settings: Option<serde_json::Value> = sqlx::query_scalar(
                "SELECT settings FROM item_type_of($1, $2) WHERE kind = $3",
            )
            .bind(crate::tenant_scope::write_tenant())
            .bind(&item.item_type)
            .bind(crate::content::kind::TILE_KIND)
            .fetch_optional(render.state.db())
            .await
            .map_err(|e| tracing::warn!(error = %e, item_type = %item.item_type, "failed to read a tile type"))
            .ok()
            .flatten();
            let Some(renderer) = settings.as_ref().and_then(TileRenderer::of_settings) else {
                tracing::warn!(item_type = %item.item_type, "tile type names no renderer");
                return None;
            };
            renderer
        }
    };
    let tile = tile_of_item(item, renderer, placement);
    render_as(&tile, Some(renderer), render).await
}

/// The [`Tile`] a tile item placed at `placement` stands for.
fn tile_of_item(
    item: &crate::models::Item,
    renderer: TileRenderer,
    placement: &TilePlacement<'_>,
) -> Tile {
    Tile {
        id: placement.id,
        machine_name: placement.machine_name.to_string(),
        label: item.title.clone(),
        region: placement.region.to_string(),
        tile_type: crate::content::tile_kind::drawn_type(&item.item_type, renderer),
        config: crate::content::tile_kind::config_of(renderer, &item.fields),
        visibility: serde_json::json!({}),
        weight: 0,
        status: i32::from(item.status),
        plugin: "core".to_string(),
        stage_id: item.stage_id,
        created: item.created,
        changed: item.changed,
        fields: Some(item.fields.clone()),
        placed: None,
    }
}

/// [`render_tile_html`] by `renderer`, `None` for a type no renderer draws.
async fn render_as(
    tile: &Tile,
    renderer: Option<TileRenderer>,
    render: &TileRenderContext<'_>,
) -> Option<String> {
    let mut title = title_level(tile);
    let body = match renderer {
        Some(TileRenderer::Text) => render_custom_html_tile(tile, render)?,
        Some(TileRenderer::Menu) => match tile.config.get("display").and_then(|v| v.as_str()) {
            Some(display) if DOCS_DISPLAYS.contains(&display) => {
                return render_docs_tile(tile, display, render);
            }
            Some(display) if super::standard_menus::is_display(display) => {
                return render_standard_menu(tile, display, render);
            }
            _ => render_menu_tile(tile, render),
        },
        Some(TileRenderer::Gather) => {
            let (body, empty) = render_gather_tile(tile, render, title).await?;
            if empty && gather_tile_hides_title(&tile.config) {
                title = None;
            }
            body
        }
        Some(TileRenderer::LanguageSwitcher) => render_language_switcher_tile(tile, render)?,
        Some(TileRenderer::UserLogin) => render_login_tile(tile, render).await?,
        Some(TileRenderer::SearchForm) => render_search_form_tile(tile, render).await?,
        Some(TileRenderer::SectionMenu) => return render_section_menu_tile(tile, render),
        Some(TileRenderer::Chat) if !render.visitor_chat => return None,
        Some(TileRenderer::Chat) => render_chat_tile(tile, render)?,
        None => "<p>Unknown tile type</p>".to_string(),
    };
    Some(wrap_tile(tile, title, &body))
}

/// The heading level `tile`'s title is drawn at, `None` for a tile that
/// shows none. A stored value that is not one (config import and the tile
/// form both refuse it) is the default, with a warning.
fn title_level(tile: &Tile) -> Option<u8> {
    tile_title_heading(&tile.config).unwrap_or_else(|message| {
        tracing::warn!(tile = %tile.machine_name, "{message}");
        Some(TITLE_HEADING_DEFAULT)
    })
}

/// The markup every tile shares around its body: the tile's own classes and
/// id, and its label as a heading of level `title`, or no heading at all.
fn wrap_tile(tile: &Tile, title: Option<u8>, body: &str) -> String {
    let heading = title.map_or_else(String::new, |level| {
        format!(
            "<h{level} class=\"tile__title\">{label}</h{level}>\n",
            label = html_escape(&tile.label),
        )
    });
    tile_box(
        tile,
        &tile.tile_type,
        &format!("{heading}<div class=\"tile__content\">\n{body}</div>\n"),
    )
}

/// The outer `div` of a tile drawn as `kind` (its type, or a docs display).
fn tile_box(tile: &Tile, kind: &str, inner: &str) -> String {
    format!(
        "<div class=\"tile tile--{kind} tile--{name}\" id=\"tile-{name}\">\n{inner}</div>\n",
        kind = html_escape(kind),
        name = html_escape(&tile.machine_name),
    )
}

/// A `gather_query` tile: the first rows of the gather its config names
/// (`query_id`), as many as its `items` (default 5).
///
/// The gather runs as the viewer, in the page's language, on its first page,
/// through [`crate::routes::gather::run_gather`], the path the gather's own
/// page takes, with the same authorization, stages and item access. One run
/// per tile, fetching only the rows the tile shows.
///
/// The rows are drawn through the gather's spread, or the one the tile's
/// config names (`spread`, `row`, `offset`; [`gather_tile_layout`]), under
/// the tile's title (`title`, its heading level; under the page's `h1` when
/// it shows none), and given to `elements/tile--gather_query.html` as
/// `spread_html` beside the raw `rows` a theme's own tile template reads.
///
/// `render.current_item` goes along (B186): a filter naming
/// `current_item`/`current_item.fields.<name>` resolves against it, so the
/// same tile placed once on every item page can exclude, or filter by a field
/// of, whichever item it is rendered beside. On a page showing no item, such a
/// tile is left off the page (and `GatherService` itself returns no rows
/// rather than an unfiltered list).
///
/// With `"route_args": true` in its config (B415a), the gather runs with the
/// arguments of the gather route page the tile is shown on
/// (`render.route_args`), so a tile on `/trips/{year}/{month}` can list that
/// month. On any other page there are none, and the tile runs as one without
/// the setting. Off by default.
///
/// The tile's body, with whether the gather had no rows. `None`, and so no
/// tile, when the viewer may not run the gather; when the gather does not
/// exist, the config is invalid or the run fails, also with a warning naming
/// the tile.
async fn render_gather_tile(
    tile: &Tile,
    render: &TileRenderContext<'_>,
    title: Option<u8>,
) -> Option<(String, bool)> {
    let state = render.state;
    let query_id = tile
        .config
        .get("query_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let Some(query) = state.gather().get_query(query_id) else {
        tracing::warn!(tile = %tile.machine_name, query_id, "gather tile names no registered gather");
        return None;
    };
    // A gather about the item in view, on a page with none: no tile at all,
    // rather than an empty box (and never an unfiltered list, which
    // `GatherService` refuses on its own as well).
    if render.current_item.is_none() && query.definition.names_current_item() {
        return None;
    }
    let items = match gather_tile_items(&tile.config) {
        Ok(items) => items,
        Err(message) => {
            tracing::warn!(tile = %tile.machine_name, query_id, message, "gather tile config is invalid");
            return None;
        }
    };

    let arguments = if gather_tile_route_args(&tile.config) {
        render.route_args.cloned().unwrap_or_default()
    } else {
        HashMap::new()
    };

    // The tile's own spread, row and offset over the gather's display.
    let layout = match gather_tile_layout(&tile.config) {
        Ok(layout) => layout,
        Err(message) => {
            tracing::warn!(tile = %tile.machine_name, query_id, message, "gather tile config is invalid");
            return None;
        }
    };
    // A tile draws through a spread when its gather stores a spread or a
    // row, is a `grid`, or the tile names a spread or row. A gather that
    // only has a `list` or `table` format keeps the tile's own compact list
    // of linked titles: that format was chosen for its own page, and a
    // `table` of every column is no sidebar.
    let through_spread = query.display.layout.spread.is_some()
        || query.display.layout.row.is_some()
        || query.display.format == crate::gather::types::DisplayFormat::Grid
        || layout.spread.is_some()
        || layout.row.is_some();
    let mut query = query;
    if let Some(spread) = layout.spread {
        query.display.layout.spread = Some(spread);
        // A tile's spread chooses its rows afresh unless it names them.
        query.display.layout.row = None;
    }
    if let Some(row) = layout.row {
        query.display.layout.row = Some(row);
    }
    if let Some(offset) = layout.offset {
        query.display.layout.offset = offset;
    }
    // A tile shows its gather's first rows; the "More" link leads to the rest.
    query.display.layout.wrapper.pager = Some(crate::gather::PagerKind::None);

    let viewer = render.viewer.clone();
    let user_id = viewer.authenticated.then_some(viewer.id);
    let language = query_language(state, render.language);
    let context = crate::gather::QueryContext {
        current_user_id: user_id,
        url_args: arguments.clone(),
        language: language.clone(),
        current_item_id: render.current_item.map(|item| item.id),
        current_item_fields: render.current_item.map(|item| item.fields.clone()),
        viewer: Some(viewer),
        page_at: None,
        page_size_cap: None,
    };
    if let Err(denied) = crate::gather::authorize_gather(render.viewer, &query) {
        tracing::debug!(tile = %tile.machine_name, query_id, error = %denied, "gather tile not shown to this viewer");
        return None;
    }
    let stage_ids = crate::routes::helpers::read_stages(state, render.viewer, None).await;
    let exposed = crate::routes::gather::exposed_filter_values(&arguments);
    let effective = crate::display::spread::effective(&query);
    let fetched = if through_spread {
        crate::display::spread::fetched(&query, &effective.row)
    } else {
        std::borrow::Cow::Borrowed(&query)
    };
    let result = match crate::routes::gather::run_gather(
        state,
        &fetched,
        1,
        exposed,
        &stage_ids,
        &context,
        None,
        Some(items),
    )
    .await
    {
        Ok(result) => result,
        Err(e) => {
            tracing::warn!(tile = %tile.machine_name, query_id, error = %e, "gather tile query failed");
            return None;
        }
    };

    // The gather's own page shows no item, so for a gather about the item in
    // view it would list nothing: no "More" link to it.
    let more_url = if query.definition.names_current_item() {
        String::new()
    } else {
        gather_page_path(&query)
    };

    // The rows drawn through the tile's spread: the gather's display unless
    // the tile overrides it, under the tile's title.
    let empty = result.items.is_empty();
    let empty_html = crate::display::spread_render::empty_html(
        &query,
        false,
        language.as_deref().unwrap_or(render.language),
    );
    let mut context = tera::Context::new();
    // No rows and no empty text of its own: the tile draws nothing under its
    // title, as before spreads, rather than the wrapper's generic text.
    let nothing_to_say = empty && empty_html.is_none();
    if through_spread && nothing_to_say && query.display.layout.wrapper.hide_empty {
        return None;
    }
    if through_spread && !nothing_to_say {
        let page_language = language.unwrap_or_else(|| state.default_language());
        let drawn = crate::display::spread_render::render(
            state,
            crate::display::spread_render::Page {
                query: &query,
                result: &result,
                viewer: render.viewer,
                language: &page_language,
                stage_ids: &stage_ids,
                heading_level: title.unwrap_or(1),
                region: state
                    .theme()
                    .current_page_layout()
                    .tile_region(state.theme().current_settings().sidebar, &tile.region),
                // A sortable heading leads to the gather's own page, sorted.
                links: crate::display::spread_render::Links {
                    more_url: (!more_url.is_empty()).then(|| more_url.clone()),
                    sort_prefix: if more_url.is_empty() {
                        String::new()
                    } else {
                        format!("{more_url}?")
                    },
                    ..Default::default()
                },
                term: None,
                argument: None,
                exposed_form: String::new(),
                filtered: false,
                page_sizes: false,
                default_title: false,
                instance: Some(format!("tile-{}", tile.machine_name)),
                eager_first_image: false,
            },
            &effective,
        )
        .await;
        if drawn.hidden {
            return None;
        }
        render.assets.add(&drawn.stylesheets, &drawn.scripts);
        context.insert("spread_html", &drawn.html);
    }
    context.insert("tile", tile);
    context.insert("rows", &result.items);
    context.insert("empty_text", &query.display.empty_text);
    context.insert("empty_html", &empty_html);
    context.insert("more_url", &more_url);
    Some((render_tile_template(tile, render, &context), empty))
}

/// A `custom_html` tile (the text renderer): its body, through the text format
/// it names, or, when a template `elements/tile--{type}--{machine_name}` or
/// `elements/tile--{type}` is on the search path (`custom_html` for a
/// `basic` tile item, a site's own type's name for its items), that template's
/// rendering of it, with `tile`, `body` (the filtered HTML) and `page_root`.
///
/// A template is how a sitewide tile follows a page's settings: a footer
/// call to action that a page's root field hides or replaces. `None`, and so
/// no tile at all, when the template renders nothing but whitespace.
fn render_custom_html_tile(tile: &Tile, render: &TileRenderContext<'_>) -> Option<String> {
    render_body_template(tile, render, custom_html_body(tile))
}

/// `body` through the first of `elements/tile--{type}--{machine_name}` and
/// `elements/tile--{type}` on the search path, with `tile`, `body` and
/// `page_root`; `body` itself when neither is there. `None` when the template
/// renders nothing but whitespace; a template that fails is logged and draws
/// an empty body.
fn render_body_template(
    tile: &Tile,
    render: &TileRenderContext<'_>,
    body: String,
) -> Option<String> {
    let suggestions = [
        format!("elements/tile--{}--{}", tile.tile_type, tile.machine_name),
        format!("elements/tile--{}", tile.tile_type),
    ];
    let refs: Vec<&str> = suggestions.iter().map(String::as_str).collect();
    let Some(template) = render.state.theme().resolve_template(&refs) else {
        return Some(body);
    };
    let mut context = tera::Context::new();
    context.insert("tile", tile);
    context.insert("body", &body);
    context.insert("page_root", render.page_root);
    match render.state.theme().tera().render(&template, &context) {
        Ok(html) if html.trim().is_empty() => None,
        Ok(html) => Some(html),
        Err(e) => {
            tracing::warn!(tile = %tile.machine_name, error = %e, "failed to render tile");
            Some(String::new())
        }
    }
}

/// A `chat` tile: the chat widget, or, when a template
/// `elements/tile--{type}--{machine_name}` or `elements/tile--{type}` is on the
/// search path, that template's rendering of it, with `tile` (a tile item's own
/// fields as `tile.fields`), `body` (the widget) and `page_root`. No theme the
/// kernel ships has one, so a chat tile draws the widget as it always has.
/// `None`, and so no tile, when the template renders nothing but whitespace.
fn render_chat_tile(tile: &Tile, render: &TileRenderContext<'_>) -> Option<String> {
    let body = chat_widget(&tile.machine_name, render.state.theme());
    render_body_template(tile, render, body)
}

/// A `custom_html` tile's body, through the text format it names.
fn custom_html_body(tile: &Tile) -> String {
    let body = tile
        .config
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let format = tile
        .config
        .get("format")
        .and_then(|v| v.as_str())
        .unwrap_or("filtered_html");

    // The same view path every other body goes through: full_html is cleaned
    // by TrustedHtmlFilter, so a tile body is sanitized regardless of who
    // wrote it. An unknown format string falls through to plain_text (safe).
    crate::content::FilterPipeline::for_format(format).process(body)
}

/// Render a tile's body through the first template its suggestions resolve to:
/// `elements/tile--{type}--{machine_name}`, then `elements/tile--{type}`, with
/// the page's root values added as `page_root`.
///
/// A template that fails to render is logged and leaves the body empty rather
/// than failing the page around it.
fn render_tile_template(
    tile: &Tile,
    render: &TileRenderContext<'_>,
    context: &tera::Context,
) -> String {
    render_template_for(tile, &tile.tile_type, render, context)
}

/// [`render_tile_template`] for a tile drawn as `kind`: its own type, or a
/// docs display.
fn render_template_for(
    tile: &Tile,
    kind: &str,
    render: &TileRenderContext<'_>,
    context: &tera::Context,
) -> String {
    let theme = render.state.theme();
    let suggestions = [
        format!("elements/tile--{kind}--{}", tile.machine_name),
        format!("elements/tile--{kind}"),
    ];
    let refs: Vec<&str> = suggestions.iter().map(String::as_str).collect();
    let Some(template) = theme.resolve_template(&refs) else {
        tracing::warn!(tile = %tile.machine_name, "no template for tile");
        return String::new();
    };
    let mut context = context.clone();
    context.insert("page_root", render.page_root);
    // As the page and item templates have it, for a theme that prints words
    // of its own.
    context.insert("active_language", render.language);
    match theme.tera().render(&template, &context) {
        Ok(html) => html,
        Err(e) => {
            tracing::warn!(tile = %tile.machine_name, error = %e, "failed to render tile");
            String::new()
        }
    }
}

/// A `language_switcher` tile: one link per language the site has enabled, to
/// this same page in that language when the route knows where that is (an
/// item page does, through `translations`), else to that language's front
/// page — the fallback Drupal's own switcher uses for a page with no
/// translation. Its config's `languages` narrows the list to the ones a site
/// chooses, languages being the whole network's ([`switcher_shows`]); one
/// that cannot be read (config import and the tile form both refuse it) counts
/// as no choice, with a warning.
///
/// `None`, and so no tile at all, when that leaves one language: there is
/// nothing to switch to.
fn render_language_switcher_tile(tile: &Tile, render: &TileRenderContext<'_>) -> Option<String> {
    let languages = render.state.languages();
    let chosen = switcher_languages(&tile.config).unwrap_or_else(|message| {
        tracing::warn!(tile = %tile.machine_name, "{message}");
        Vec::new()
    });
    let shown: Vec<String> = languages
        .known()
        .iter()
        .filter(|language| switcher_shows(language, &chosen, render.language))
        .cloned()
        .collect();
    let links = language_switcher_links(
        &shown,
        languages.default_language(),
        languages.prefix_default(),
        render.language,
        render.current_path,
        render.translations,
    );
    if links.is_empty() {
        return None;
    }
    let mut context = tera::Context::new();
    context.insert("tile", tile);
    context.insert("links", &links);
    Some(render_tile_template(tile, render, &context))
}

/// Whether a language switcher tile that chose `chosen` shows `language` to a
/// reader of `active`: always the language being read, so the page is marked;
/// else a chosen one, or any when none was chosen. Never [`NO_LANGUAGE`],
/// which is nothing to switch to.
fn switcher_shows(language: &str, chosen: &[String], active: &str) -> bool {
    language == active
        || (language != NO_LANGUAGE
            && (chosen.is_empty() || chosen.iter().any(|code| code == language)))
}

/// The links a language switcher tile shows: one per language in
/// `known_languages`, each `{ language, path, current }`. Empty when there is
/// one language or fewer — nothing to switch to.
///
/// The active language links to `current_path`, whatever page that is. Every
/// other language links to its address from `translations` when the route
/// supplied one for it, else to that language's front page: the fallback
/// Drupal's own switcher block uses for a page with no translation.
fn language_switcher_links(
    known_languages: &[String],
    default_language: &str,
    prefix_default: bool,
    active_language: &str,
    current_path: &str,
    translations: Option<&[TranslationLink]>,
) -> Vec<serde_json::Value> {
    if known_languages.len() <= 1 {
        return Vec::new();
    }
    known_languages
        .iter()
        .map(|language| {
            let current = language == active_language;
            let path = if current {
                current_path.to_string()
            } else {
                translations
                    .and_then(|list| list.iter().find(|t| &t.language == language))
                    .map(|t| t.path.clone())
                    .unwrap_or_else(|| {
                        language_front_page(language, default_language, prefix_default)
                    })
            };
            serde_json::json!({
                "language": language,
                "path": path,
                "current": current,
            })
        })
        .collect()
}

/// Where a language's front page is: `/` for the site's default language
/// (`/{language}` when the site prefixes it), `/{language}` for any other — the
/// same address the front page route reads a language prefix back from.
fn language_front_page(language: &str, default_language: &str, prefix_default: bool) -> String {
    if language == default_language && !prefix_default {
        "/".to_string()
    } else {
        format!("/{language}")
    }
}

/// A `user_login` tile: the login form itself, for a visitor who is not
/// signed in. The form is the login page's own (`auth::build_login_form`,
/// form id `user_login`), built through the forms pipeline so it carries a
/// `_token` issued into this visitor's session, and it posts to `/user/login`,
/// whose one handler checks it and shows the login page with its error when a
/// sign in fails. A successful sign in returns to the page the tile was on.
///
/// `None`, and so no tile, for a signed-in viewer, and on the login page
/// itself, which already shows the same form.
async fn render_login_tile(tile: &Tile, render: &TileRenderContext<'_>) -> Option<String> {
    if render.viewer.authenticated || render.current_path.starts_with("/user/login") {
        return None;
    }
    let mut form = crate::routes::auth::build_login_form(Some(render.current_path));
    form = form.attribute("class", "login-form login-form--tile");
    let html = crate::routes::admin_form::render_as(
        render.state,
        render.session,
        render.viewer,
        form,
        &[],
    )
    .await
    .ok()?;
    let mut context = tera::Context::new();
    context.insert("tile", tile);
    context.insert("login_form", &html);
    Some(render_tile_template(tile, render, &context))
}

/// A `search_form` tile (B343): a site search box without writing any HTML,
/// built through the same forms pipeline the search page's own box is
/// (`routes::search::search_form`, posted through `admin_form::render_as`),
/// a GET form that needs no `_token` and saves nothing, so it can be dropped
/// anywhere a page is rendered. `label` and `placeholder` in its config
/// become the field's title (its visible `<label>`) and placeholder text,
/// "Search" and "Search…" when either is blank or only spaces.
/// `search_form` itself gives the action the viewer's language prefix, so a
/// page read at `/it/...` posts to `/it/search`, not `/search`.
///
/// The form, its field and its button take their ids from the tile's id
/// (`search-form-{id}`, `search-form-{id}-q` and `search-form-{id}-op`), not
/// the search page's own `search_form`, `q` and `op`, so two of these tiles
/// on one page, or one on the page-not-found page beside that page's own
/// search form, never share an id, and each label focuses its own box. The
/// field's name stays `q`.
///
/// `None` on the search page itself (`render_login_tile`'s rule for
/// `/user/login`, here for `/search`): that page already shows the same form,
/// and a second copy of it would help nobody. An exact match, not a prefix:
/// the search route takes no path segments of its own, so an ordinary page
/// whose address merely starts with "search" (an alias such as
/// `/search-engine-optimization-tips`) is not mistaken for it.
async fn render_search_form_tile(tile: &Tile, render: &TileRenderContext<'_>) -> Option<String> {
    if render.current_path == "/search" {
        return None;
    }
    let label = tile
        .config
        .get("label")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Search");
    let placeholder = tile
        .config
        .get("placeholder")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Search…");
    let html_id = format!("search-form-{}", tile.id.simple());
    let mut form = crate::routes::search::search_form(
        crate::form::FormElement::input("search")
            .title(label)
            .placeholder(placeholder)
            .attribute("id", format!("{html_id}-q")),
    )
    .attribute("id", html_id.clone());
    if let Some(button) = form.elements.remove("op") {
        form.elements.insert(
            "op".to_string(),
            button.attribute("id", format!("{html_id}-op")),
        );
    }
    let html = crate::routes::admin_form::render_as(
        render.state,
        render.session,
        render.viewer,
        form,
        &[],
    )
    .await
    .ok()?;
    let mut context = tera::Context::new();
    context.insert("tile", tile);
    context.insert("search_form", &html);
    Some(render_tile_template(tile, render, &context))
}

/// A `menu` tile: the links of the config menu it names (`menu_name`, default
/// `main`), filtered for the viewer, from the menus already built for this
/// render.
fn render_menu_tile(tile: &Tile, render: &TileRenderContext<'_>) -> String {
    let menu_name = menu_name(tile);
    let mut context = tera::Context::new();
    context.insert("tile", tile);
    context.insert("menu_name", menu_name);
    context.insert(
        "links",
        render
            .menus_by_name
            .get(menu_name)
            .map(Vec::as_slice)
            .unwrap_or_default(),
    );
    render_tile_template(tile, render, &context)
}

/// A `menu` tile that shows its menu as one of the standard ones
/// ([`super::standard_menus`]), through `elements/tile--<display>.html` and
/// with the menus' stylesheet: a plain wrapper rather than a tile's card, and
/// no title but the one a screen reader has.
///
/// `None` for a menu with no link this viewer may follow, but for the account
/// menu, which always has the kernel's own, and for a menu this page's
/// template draws itself.
fn render_standard_menu(
    tile: &Tile,
    display: &str,
    render: &TileRenderContext<'_>,
) -> Option<String> {
    let menu = super::standard_menus::menu_of(&tile.config);
    if !render.standard_menus.allows(menu, display) {
        return None;
    }
    let mut links = render.menus_by_name.get(menu).cloned().unwrap_or_default();
    let mut context = tera::Context::new();
    if display == "account_nav" {
        if menu == "account" {
            let mut all = render.standard_menus.old_account.clone();
            all.append(&mut links);
            links = all;
        }
        context.insert("account_entries", &render.standard_menus.account_entries);
        context.insert("user_authenticated", &render.viewer.authenticated);
        context.insert("user_name", &render.viewer.name());
        context.insert(
            "user_can_access_admin",
            &render.viewer.can("access administration pages"),
        );
        context.insert(
            "language_prefix",
            &render.state.languages().prefix(render.language),
        );
    } else if links.is_empty() {
        return None;
    }
    context.insert("tile", tile);
    context.insert("menu_name", menu);
    if display == "social_nav" {
        context.insert("links", &super::social_icons::with_icons(&links));
    } else {
        context.insert("links", &links);
    }
    let body = render_template_for(tile, display, render, &context);
    if body.trim().is_empty() {
        return None;
    }
    render.assets.add(
        &[render
            .state
            .theme()
            .asset_address(super::standard_menus::STYLESHEET)],
        &[],
    );
    Some(format!(
        "<div class=\"menu-tile menu-tile--{display} tile--{name}\" id=\"tile-{name}\">\n{body}</div>\n",
        display = html_escape(display),
        name = html_escape(&tile.machine_name),
    ))
}

/// The displays a `menu` tile can have beside the menu itself: the docs
/// tree, the previous and next links, and the "On this page" list. Each is
/// drawn only on a page its menu links to, through `elements/tile--<display>.html`.
pub const DOCS_DISPLAYS: &[&str] = &["docs_tree", "docs_pager", "page_contents"];

/// A `menu` tile with one of [`DOCS_DISPLAYS`]: `None` on a page its menu
/// does not link to, and for a pager with no neighbour or contents with
/// fewer than three headings.
///
/// Drawn without the tile's own title: each is a `nav` labelled from the
/// locale strings, so the label follows the page's language.
fn render_docs_tile(tile: &Tile, display: &str, render: &TileRenderContext<'_>) -> Option<String> {
    let headings = match (display, render.headings) {
        ("page_contents", Some(headings)) if headings.len() >= 3 => Some(headings),
        ("page_contents", _) => return None,
        _ => None,
    };
    let menu = render.menus_by_name.get(menu_name(tile))?;
    let known = render.state.known_languages();
    let page = |path: &str| {
        crate::middleware::path_alias::strip_language_prefix(
            path.split(['?', '#']).next().unwrap_or(path),
            &known,
        )
    };
    let this_page: Vec<String> = std::iter::once(render.current_path.to_string())
        .chain(render.current_item.map(|item| format!("/item/{}", item.id)))
        .chain(
            render
                .translations
                .into_iter()
                .flatten()
                .map(|t| t.path.clone()),
        )
        .map(|path| page(&path).0)
        .collect();
    // A link written with a language prefix is that language's page only,
    // as the menu's own active marking reads it (`menu::navigation`).
    let docs = crate::menu::docs::docs_page(menu, |path| {
        let (path, language) = page(path);
        language.is_none_or(|l| l == render.language) && this_page.contains(&path)
    })?;
    let mut context = tera::Context::new();
    context.insert("tile", tile);
    match display {
        "docs_tree" => context.insert("tree", &docs.tree),
        "docs_pager" if docs.prev.is_some() || docs.next.is_some() => {
            context.insert("prev", &docs.prev);
            context.insert("next", &docs.next);
        }
        "page_contents" => context.insert("headings", &headings),
        _ => return None,
    }
    let body = render_template_for(tile, display, render, &context);
    (!body.is_empty()).then(|| tile_box(tile, display, &body))
}

/// The page's headings, for a tile that lists them: the ones the item route
/// gave, else the body's, anchored now ([`TileRenderContext::sections`]).
/// `None` on a page whose route gives neither.
fn page_headings<'a>(
    render: &TileRenderContext<'a>,
) -> Option<&'a [crate::content::headings::Heading]> {
    render.headings.or_else(|| {
        render
            .sections
            .map(crate::content::headings::PageSections::headings)
    })
}

/// The address of the module that marks the section being read.
pub const SECTION_MENU_MODULE: &str = "/static/js/section-menu.js";

/// The address of the section menu's stylesheet, linked, like its module,
/// only on a page that draws the tile.
pub const SECTION_MENU_STYLESHEET: &str = "/static/css/section-menu.css";

/// The headings of `headings` a section menu set to `settings` lists: the
/// second level ones, and the third level ones when it is set to two levels.
/// Empty when that leaves fewer than its minimum, and no menu is drawn.
fn section_menu_headings(
    headings: &[crate::content::headings::Heading],
    settings: crate::models::tile::SectionMenuSettings,
) -> Vec<&crate::content::headings::Heading> {
    let listed: Vec<_> = headings
        .iter()
        .filter(|h| h.level <= settings.max_level)
        .collect();
    let enough = usize::try_from(settings.min_sections).unwrap_or(usize::MAX);
    if listed.len() < enough {
        return Vec::new();
    }
    listed
}

/// A `section_menu` tile (B626): a menu of the sections of the page it is
/// drawn on, through `elements/tile--section_menu.html`, with the module
/// that marks the section being read. It needs no menu: it lists the page's
/// own headings, wherever its visibility shows it.
///
/// `None`, and so no tile and no module, on a page with fewer sections than
/// its minimum, on a page whose route gives no headings, and for a config
/// it cannot read (with a warning). Like the docs displays it has no `h3`
/// title of its own: it is a `nav` labelled with the tile's label.
fn render_section_menu_tile(tile: &Tile, render: &TileRenderContext<'_>) -> Option<String> {
    let settings = match crate::models::tile::section_menu_settings(&tile.config) {
        Ok(settings) => settings,
        Err(message) => {
            tracing::warn!(tile = %tile.machine_name, message, "section menu tile config is invalid");
            return None;
        }
    };
    let headings = section_menu_headings(page_headings(render)?, settings);
    if headings.is_empty() {
        return None;
    }
    let mut context = tera::Context::new();
    context.insert("tile", tile);
    context.insert("headings", &headings);
    let body = render_tile_template(tile, render, &context);
    if body.trim().is_empty() {
        return None;
    }
    render.assets.add(
        &[SECTION_MENU_STYLESHEET.to_string()],
        &[SECTION_MENU_MODULE.to_string()],
    );
    Some(tile_box(tile, &tile.tile_type, &body))
}

/// The menu a `menu` tile names, `main` when it names none.
fn menu_name(tile: &Tile) -> &str {
    tile.config
        .get("menu_name")
        .and_then(|v| v.as_str())
        .unwrap_or("main")
}

/// Render the chat widget HTML.
///
/// Emits a `<div>` with data attributes and a `<script src>` for the
/// external chat-widget.js file. No inline JS — compatible with strict
/// Content-Security-Policy.
fn chat_widget(machine_name: &str, theme: &crate::theme::ThemeEngine) -> String {
    if !crate::routes::helpers::is_valid_machine_name(machine_name) {
        return "<p>Invalid chat widget configuration</p>".to_string();
    }
    let escaped = html_escape(machine_name);
    format!(
        r#"<div class="chat-widget" id="chat-widget-{escaped}" data-machine-name="{escaped}">
  <div class="chat-messages" id="chat-messages-{escaped}"></div>
  <form class="chat-input" id="chat-form-{escaped}">
    <input type="text" id="chat-input-{escaped}" placeholder="Ask a question..." autocomplete="off" maxlength="4096">
    <button type="submit">Send</button>
  </form>
</div>
<link rel="stylesheet" href="{stylesheet}">
<script src="{script}"></script>"#,
        stylesheet = theme.asset_address("/static/css/chat-widget.css"),
        script = theme.asset_address("/static/js/chat-widget.js"),
    )
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::gather::GatherQuery;

    fn make_tile(tile_type: &str, config: serde_json::Value) -> Tile {
        Tile {
            id: uuid::Uuid::nil(),
            machine_name: "test_tile".into(),
            label: "Test Tile".into(),
            region: "sidebar".into(),
            tile_type: tile_type.into(),
            config,
            visibility: serde_json::json!({}),
            weight: 0,
            status: 1,
            plugin: "core".into(),
            stage_id: crate::models::stage::LIVE_STAGE_ID,
            created: 0,
            changed: 0,
            fields: None,
            placed: None,
        }
    }

    fn tile_item(item_type: &str, fields: serde_json::Value) -> crate::models::Item {
        crate::models::Item {
            id: uuid::Uuid::nil(),
            current_revision_id: None,
            item_type: item_type.to_string(),
            title: "Promo".to_string(),
            author_id: uuid::Uuid::nil(),
            status: 1,
            created: 0,
            changed: 0,
            promote: 0,
            sticky: 0,
            fields,
            stage_id: crate::models::stage::LIVE_STAGE_ID,
            language: "en".to_string(),
            item_group_id: uuid::Uuid::nil(),
            retention_days: None,
            comment_mode: None,
            kind: crate::content::kind::TILE_CODE,
        }
    }

    #[test]
    fn a_tile_items_own_fields_reach_its_template_and_a_rows_do_not_exist() {
        let placement = TilePlacement {
            id: uuid::Uuid::from_u128(4),
            machine_name: "promo_one",
            region: "footer",
        };
        let item = tile_item(
            "promo",
            serde_json::json!({ "body": "<p>Hi</p>", "tagline": "Big news" }),
        );
        let tile = tile_of_item(&item, TileRenderer::Text, &placement);
        assert_eq!(tile.tile_type, "promo");
        assert_eq!(tile.machine_name, "promo_one");
        assert_eq!(tile.region, "footer");
        assert_eq!(tile.config, serde_json::json!({ "body": "<p>Hi</p>" }));
        let mut tera = tera::Tera::default();
        tera.add_raw_template("t", "{{ tile.fields.tagline }}|{{ tile.label }}")
            .unwrap();
        let mut context = tera::Context::new();
        context.insert("tile", &tile);
        assert_eq!(tera.render("t", &context).unwrap(), "Big news|Promo");
        // A tile with no fields of its own serializes as it always has: no `fields` key.
        let row = make_tile("custom_html", serde_json::json!({}));
        assert!(serde_json::to_value(&row).unwrap().get("fields").is_none());
        // A seeded type keeps today's drawn type.
        let basic = tile_of_item(
            &tile_item("basic", serde_json::json!({})),
            TileRenderer::Text,
            &placement,
        );
        assert_eq!(basic.tile_type, "custom_html");
    }
    #[test]
    fn render_custom_html_tile() {
        let tile = make_tile(
            "custom_html",
            serde_json::json!({
                "body": "<p>Hello <strong>World</strong></p>",
                "format": "filtered_html"
            }),
        );
        let html = wrap_tile(&tile, title_level(&tile), &custom_html_body(&tile));
        assert!(html.contains("tile--custom_html"));
        assert!(html.contains("Test Tile"));
        assert!(html.contains("<p>Hello <strong>World</strong></p>"));
    }

    // SECURITY REGRESSION TEST — B151: a custom_html tile in full_html is
    // sanitized like any other render path, regardless of who wrote it.
    #[test]
    fn render_custom_html_tile_in_full_html_strips_script() {
        let tile = make_tile(
            "custom_html",
            serde_json::json!({
                "body": r#"<p class="lead">Hi</p><script>alert(1)</script><img src=x onerror="alert(1)">"#,
                "format": "full_html"
            }),
        );
        let html = wrap_tile(&tile, title_level(&tile), &custom_html_body(&tile));
        assert!(html.contains(r#"<p class="lead">Hi</p>"#), "{html}");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("onerror"), "{html}");
    }

    #[test]
    fn render_chat_tile() {
        let tile = make_tile("chat", serde_json::json!({}));
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let theme = crate::theme::ThemeEngine::new(&[templates], None, Default::default()).unwrap();
        let html = wrap_tile(
            &tile,
            title_level(&tile),
            &chat_widget(&tile.machine_name, &theme),
        );
        assert!(html.contains("tile--chat"));
        assert!(html.contains("chat-widget"));
        assert!(html.contains("chat-messages"));
        // JS is now in static/js/chat-widget.js, loaded via script src
        assert!(html.contains("/static/js/chat-widget.js?v="));
        assert!(html.contains("/static/css/chat-widget.css?v="));
    }

    #[test]
    fn a_gather_page_is_its_canonical_url_then_a_plain_route_then_its_id() {
        let mut query: GatherQuery = serde_json::from_value(serde_json::json!({
            "query_id": "upcoming",
            "label": "Upcoming",
            "description": null,
            "definition": { "base_table": "item" },
            "display": {
                "format": "list",
                "items_per_page": 10,
                "routes": [
                    { "path": "/topics/{slug}", "params": [{ "segment": "slug", "param": "tag" }] },
                    { "path": "/upcoming" }
                ]
            },
            "plugin": "core"
        }))
        .unwrap();
        assert_eq!(gather_page_path(&query), "/upcoming");
        query.display.canonical_url = Some("/events".into());
        assert_eq!(gather_page_path(&query), "/events");
        query.display.canonical_url = None;
        query.display.routes.clear();
        assert_eq!(gather_page_path(&query), "/gather/upcoming");
    }

    fn lang(code: &str) -> String {
        code.to_string()
    }

    #[test]
    fn a_single_language_site_has_nothing_to_switch_to() {
        let links = language_switcher_links(&[lang("en")], "en", false, "en", "/about", None);
        assert!(links.is_empty());
    }

    #[test]
    fn one_link_per_enabled_language_the_current_one_marked() {
        let known = vec![lang("en"), lang("it"), lang("he")];
        let links = language_switcher_links(&known, "en", false, "it", "/it/why", None);
        assert_eq!(links.len(), 3);

        let en = links.iter().find(|l| l["language"] == "en").unwrap();
        assert_eq!(en["path"], "/");
        assert_eq!(en["current"], false);

        let it = links.iter().find(|l| l["language"] == "it").unwrap();
        assert_eq!(it["path"], "/it/why");
        assert_eq!(it["current"], true);

        let he = links.iter().find(|l| l["language"] == "he").unwrap();
        assert_eq!(he["path"], "/he");
        assert_eq!(he["current"], false);
    }

    #[test]
    fn a_translated_page_links_to_its_own_alias_in_each_language() {
        let known = vec![lang("en"), lang("it")];
        let translations = vec![
            TranslationLink {
                language: "en".to_string(),
                path: "/test-article".to_string(),
            },
            TranslationLink {
                language: "it".to_string(),
                path: "/it/articolo-di-prova".to_string(),
            },
        ];
        let links = language_switcher_links(
            &known,
            "en",
            false,
            "en",
            "/test-article",
            Some(&translations),
        );

        let it = links.iter().find(|l| l["language"] == "it").unwrap();
        assert_eq!(it["path"], "/it/articolo-di-prova");
        assert_eq!(it["current"], false);
    }

    #[test]
    fn a_language_with_no_translation_falls_back_to_its_front_page() {
        let known = vec![lang("en"), lang("it"), lang("he")];
        let translations = vec![TranslationLink {
            language: "en".to_string(),
            path: "/test-article".to_string(),
        }];
        let links = language_switcher_links(
            &known,
            "en",
            false,
            "en",
            "/test-article",
            Some(&translations),
        );

        let he = links.iter().find(|l| l["language"] == "he").unwrap();
        assert_eq!(he["path"], "/he");
    }

    #[test]
    fn a_switcher_shows_the_chosen_languages_and_the_one_being_read() {
        let network = ["en", "es", "it", "de", "fr", "zh", "und"];
        let shown = |chosen: &[&str], active: &str| -> Vec<&str> {
            let chosen: Vec<String> = chosen.iter().map(|c| lang(c)).collect();
            network
                .into_iter()
                .filter(|language| switcher_shows(language, &chosen, active))
                .collect()
        };
        assert_eq!(shown(&["it", "en"], "en"), ["en", "it"]);
        assert_eq!(shown(&["en", "it"], "de"), ["en", "it", "de"]);
        assert_eq!(shown(&["en", "pt-br", "und"], "en"), ["en"]);
        assert_eq!(shown(&[], "en"), ["en", "es", "it", "de", "fr", "zh"]);
        assert_eq!(shown(&["en"], "und"), ["en", "und"], "being read");
    }

    /// On a site that prefixes its default language, the switcher sends a
    /// reader of another language to `/en`, not `/` (B161).
    #[test]
    fn the_default_language_front_page_carries_its_prefix_when_the_site_says_so() {
        let known = vec![lang("en"), lang("es")];
        let links = language_switcher_links(&known, "en", true, "es", "/es/recetas", None);
        let en = links.iter().find(|l| l["language"] == "en").unwrap();
        assert_eq!(en["path"], "/en");
        let links = language_switcher_links(&known, "en", false, "es", "/es/recetas", None);
        let en = links.iter().find(|l| l["language"] == "en").unwrap();
        assert_eq!(en["path"], "/");
    }

    fn heading(level: u8, id: &str) -> crate::content::headings::Heading {
        crate::content::headings::Heading {
            level,
            id: id.to_string(),
            text: id.to_string(),
            given: true,
        }
    }

    /// A section menu lists the second level headings, the third level ones
    /// too when set to, and nothing when fewer than its minimum are left.
    #[test]
    fn a_section_menu_lists_its_levels_and_only_from_its_minimum() {
        use crate::models::tile::SectionMenuSettings;
        let headings = [
            heading(2, "a"),
            heading(3, "a1"),
            heading(2, "b"),
            heading(3, "b1"),
        ];
        let ids = |settings| -> Vec<String> {
            section_menu_headings(&headings, settings)
                .into_iter()
                .map(|h| h.id.clone())
                .collect()
        };
        assert_eq!(ids(SectionMenuSettings::default()), ["a", "b"]);
        let deep = SectionMenuSettings {
            max_level: 3,
            min_sections: 2,
        };
        assert_eq!(ids(deep), ["a", "a1", "b", "b1"]);
        let three = SectionMenuSettings {
            max_level: 2,
            min_sections: 3,
        };
        assert!(ids(three).is_empty());
        let four = SectionMenuSettings {
            max_level: 3,
            min_sections: 4,
        };
        assert_eq!(ids(four).len(), 4);
    }
}
