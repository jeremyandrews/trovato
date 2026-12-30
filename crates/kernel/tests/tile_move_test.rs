// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every tile becomes an item with a placement (BG15 part 15): the
//! `incompatible_tiles_into_items` migrations on a database holding what the
//! release before them wrote.
//!
//! A scratch database is migrated to the version before the move (the migrator
//! cut off there) and given rows of `tile` as that release stored them. The
//! rest of the migrations then run as an upgrade runs them
//! (`db::run_migrations`). What a page showed before is taken from the rows
//! themselves: their settings through the renderers both releases draw with,
//! and their visibility through a copy, kept here, of the function that judged
//! it ([`was_visible`]). What it shows after is what the running release draws.
//!
//! Requires Postgres (a user allowed to create a database) and Redis. Each
//! test's database is its own and is dropped when the test ends.

mod common;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use trovato_kernel::config::Config;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::{
    ConfigOpResult, export_config, import_changed_config, import_config,
};
use trovato_kernel::models::Item;
use trovato_kernel::models::tile::{CreateTile, Tile, UpdateTile};
use trovato_kernel::services::tile::{TileAssets, TileRenderContext};
use trovato_kernel::services::tile_edit::{self, TileFields};
use trovato_kernel::state::AppState;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// What the move's file names hold, after the version.
const MOVE: &str = "incompatible_tiles_into_items";
const NETWORK: Uuid = Uuid::from_u128(0x0193_a5a0_0001_7000_8000_0000_0000_0001);
const LIVE: Uuid = Uuid::from_u128(0x0193_a5a0_0000_7000_8000_0000_0000_0001);

// ---------------------------------------------------------------------------
// The databases
// ---------------------------------------------------------------------------

fn migrations_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations")
}

/// The versions of the move's migration files, in order.
fn move_versions() -> Vec<i64> {
    let mut versions: Vec<i64> = std::fs::read_dir(migrations_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(MOVE))
        .map(|name| name.split('_').next().unwrap().parse().unwrap())
        .collect();
    versions.sort_unstable();
    versions
}

/// The kernel's migrations before `version`, or all of them.
async fn migrations_before(version: Option<i64>) -> Migrator {
    let mut migrator = Migrator::new(migrations_dir().as_path()).await.unwrap();
    if let Some(version) = version {
        migrator.migrations = Cow::Owned(
            migrator
                .migrations
                .iter()
                .filter(|m| m.version < version)
                .cloned()
                .collect(),
        );
    }
    migrator
}

/// A database as the release before the move left it, with no tile.
async fn before_the_move(label: &str) -> ScratchDb {
    trovato_test_utils::env::load_dotenv();
    log();
    let db = ScratchDb::create(label).await;
    migrations_before(move_versions().first().copied())
        .await
        .run(db.pool())
        .await
        .unwrap();
    // The menu tiles the network's site is made with: a test stores its own.
    sqlx::query("DELETE FROM tile")
        .execute(db.pool())
        .await
        .unwrap();
    db
}

/// Upgrade, as `trovato migrate` does.
async fn upgrade(pool: &PgPool) {
    trovato_kernel::db::run_migrations(pool).await.unwrap();
    assert!(!has_table(pool).await, "the tile table is gone");
}

async fn has_table(pool: &PgPool) -> bool {
    sqlx::query_scalar("SELECT to_regclass('public.tile') IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The upgrade's refusal, with everything it says. Nothing has changed then.
async fn refused(pool: &PgPool) -> String {
    let tiles = rows(pool).await;
    let refusal = match trovato_kernel::db::run_migrations(pool).await {
        Ok(()) => panic!("the upgrade went on"),
        Err(e) => format!("{e:#}"),
    };
    assert!(has_table(pool).await);
    assert_eq!(rows(pool).await, tiles, "a refused upgrade changes nothing");
    refusal
}

/// The tiles that UPGRADING.md's queries find before the upgrade, by id.
async fn asked(pool: &PgPool) -> Vec<Uuid> {
    let guide = std::fs::read_to_string(common::project_root().join("UPGRADING.md")).unwrap();
    let entry = guide
        .split("\n## ")
        .find(|entry| entry.starts_with("Tiles are items"))
        .expect("the entry of the move");
    let mut found = BTreeSet::new();
    let queries = entry.split("```sql\n").skip(1);
    for query in queries.map(|rest| rest.split("```").next().unwrap().to_string()) {
        let rows: Vec<(Uuid,)> = sqlx::query_as(sqlx::AssertSqlSafe(query))
            .fetch_all(pool)
            .await
            .unwrap();
        found.extend(rows.into_iter().map(|(id,)| id));
    }
    found.into_iter().collect()
}

/// A hosted site, as its row.
async fn site(pool: &PgPool, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    id
}

/// A row of `tile`, as the release before the move stored it.
#[derive(Clone)]
struct Row {
    id: Uuid,
    tenant: Uuid,
    name: String,
    label: String,
    region: String,
    tile_type: String,
    config: Value,
    visibility: Value,
    weight: i32,
    status: i32,
    stage: Uuid,
    created: i64,
    changed: i64,
}

fn tile(name: &str) -> Row {
    Row {
        id: Uuid::now_v7(),
        tenant: NETWORK,
        name: name.to_string(),
        label: format!("Label of {name}"),
        region: "sidebar".to_string(),
        tile_type: "custom_html".to_string(),
        config: json!({ "body": format!("<p>Text of {name}</p>") }),
        visibility: json!({}),
        weight: 0,
        status: 1,
        stage: LIVE,
        created: 1000,
        changed: 2000,
    }
}

impl Row {
    fn of(self, tile_type: &str, config: Value) -> Self {
        Self {
            tile_type: tile_type.to_string(),
            config,
            ..self
        }
    }

    fn seen(self, visibility: Value) -> Self {
        Self { visibility, ..self }
    }

    async fn store(self, pool: &PgPool) -> Self {
        sqlx::query(
            "INSERT INTO tile (id, machine_name, label, region, tile_type, config, visibility, \
                               weight, status, plugin, stage_id, created, changed, tenant_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'core', $10, $11, $12, $13)",
        )
        .bind(self.id)
        .bind(&self.name)
        .bind(&self.label)
        .bind(&self.region)
        .bind(&self.tile_type)
        .bind(&self.config)
        .bind(&self.visibility)
        .bind(self.weight)
        .bind(self.status)
        .bind(self.stage)
        .bind(self.created)
        .bind(self.changed)
        .bind(self.tenant)
        .execute(pool)
        .await
        .unwrap();
        self
    }

    /// The tile the release before the move read from this row.
    fn as_read(&self) -> Tile {
        serde_json::from_value(json!({
            "id": self.id, "machine_name": self.name, "label": self.label,
            "region": self.region, "tile_type": self.tile_type, "config": self.config,
            "visibility": self.visibility, "weight": self.weight, "status": self.status,
            "plugin": "core", "stage_id": self.stage, "created": self.created,
            "changed": self.changed,
        }))
        .unwrap()
    }
}

/// Every row of `tile`, by id.
async fn rows(pool: &PgPool) -> Vec<Value> {
    sqlx::query_scalar("SELECT to_jsonb(t) FROM tile t ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// What the move made of one tile.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct Moved {
    machine_name: String,
    tile_id: Uuid,
    theme: String,
    region: String,
    weight: i32,
    shown: bool,
    conditions: Value,
    tenant_id: Uuid,
    item_tenant: Uuid,
    item_type: String,
    title: String,
    fields: Value,
    item_status: i16,
    stage_id: Uuid,
    created: i64,
    changed: i64,
    revisions: i64,
}

async fn moved(pool: &PgPool, placement: Uuid) -> Option<Moved> {
    sqlx::query_as(
        "SELECT p.machine_name, p.tile_id, p.theme, p.region, p.weight, p.status = 1 AS shown, \
                p.conditions, p.tenant_id, i.tenant_id AS item_tenant, i.type AS item_type, \
                i.title, i.fields, i.status AS item_status, i.stage_id, i.created, i.changed, \
                (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id) AS revisions \
         FROM tile_placement p JOIN item i ON i.id = p.tile_id AND i.kind = 6 WHERE p.id = $1",
    )
    .bind(placement)
    .fetch_optional(pool)
    .await
    .unwrap()
}

// ---------------------------------------------------------------------------
// What the upgrade says
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything this binary logs at the level the server logs a statement's
/// messages at (`warn`, `sqlx=warn` in its default filter). Installed once,
/// before the first migration.
fn log() -> Arc<Mutex<Vec<u8>>> {
    static LOG: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let writer = Captured(kept.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("the first subscriber");
        kept
    })
    .clone()
}

/// What the upgrade said of the tile `id`, one line each.
fn said_of(id: Uuid) -> Vec<String> {
    let id = id.to_string();
    String::from_utf8_lossy(&log().lock().unwrap())
        .lines()
        .filter(|line| line.contains("the tile ") && line.contains(&id))
        .map(str::to_string)
        .collect()
}

/// The upgrade said of `row`, naming it and `site`, exactly one line for each
/// of `wanted`, holding it.
fn assert_said(row: &Row, site: &str, wanted: &[&str]) {
    let said = said_of(row.id);
    assert_eq!(said.len(), wanted.len(), "{}: {said:#?}", row.name);
    for (line, wanted) in said.iter().zip(wanted) {
        for part in [row.name.as_str(), site, wanted] {
            assert!(line.contains(part), "{}: no {part:?} in {line}", row.name);
        }
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

async fn state_on(db: &ScratchDb, plugins: &tempfile::TempDir) -> AppState {
    trovato_kernel::tls::install_crypto_provider();
    let mut config = Config::from_env().expect("load the config");
    config.database_url = db.url();
    config.plugins_dirs = vec![plugins.path().to_path_buf()];
    config.templates_dirs = vec![common::project_root().join("templates")];
    config.runtime.static_dirs = vec![common::project_root().join("static")];
    Box::pin(AppState::new(&config))
        .await
        .expect("start on the moved database")
}

/// One page as somebody reads it.
struct Page<'a> {
    path: &'a str,
    viewer: &'a UserContext,
    roles: &'a [String],
    item: Option<&'a Item>,
}

/// The regions of `page` holding `tiles`, with what a form gets afresh each
/// time it is drawn blanked.
async fn draw(state: &AppState, tiles: &[Tile], page: &Page<'_>) -> BTreeMap<String, String> {
    let session =
        tower_sessions::Session::new(None, Arc::new(tower_sessions::MemoryStore::default()), None);
    let link = |title: &str, path: &str| trovato_kernel::menu::MenuTreeLink {
        title: title.to_string(),
        path: path.to_string(),
        active: false,
        children: Vec::new(),
    };
    let menus: BTreeMap<String, Vec<trovato_kernel::menu::MenuTreeLink>> = [
        ("main", vec![link("Home", "/"), link("News", "/news")]),
        ("footer", vec![link("About", "/about")]),
        (
            "social",
            vec![link("Mastodon", "https://social.example/@s")],
        ),
        (
            "docs",
            vec![
                link("Start", "/start"),
                link("Guide", "/page"),
                link("Next", "/next"),
            ],
        ),
    ]
    .into_iter()
    .map(|(name, links)| (name.to_string(), links))
    .collect();
    let headings: Vec<trovato_kernel::content::headings::Heading> =
        [(2, "one", "One"), (3, "one-a", "One A"), (2, "two", "Two")]
            .into_iter()
            .map(
                |(level, id, text)| trovato_kernel::content::headings::Heading {
                    level,
                    id: id.to_string(),
                    text: text.to_string(),
                    given: false,
                },
            )
            .collect();
    let page_root = json!({});
    let standard = Default::default();
    let assets = TileAssets::default();
    let route_args = HashMap::from([("q".to_string(), "Elsewhere".to_string())]);
    let render = TileRenderContext {
        state,
        session: &session,
        viewer: page.viewer,
        language: "en",
        roles: page.roles,
        menus_by_name: &menus,
        standard_menus: &standard,
        page_root: &page_root,
        current_path: page.path,
        translations: None,
        current_item: page.item,
        headings: Some(&headings),
        sections: None,
        route_args: Some(&route_args),
        visitor_chat: true,
        assets: &assets,
    };
    let regions = trovato_kernel::theme::regions::standard();
    let drawn = Box::pin(state.tiles().render_regions(
        &regions,
        tiles,
        &HashMap::new(),
        page.path,
        &render,
    ))
    .await;
    let fresh = regex::Regex::new(r#"name="(_token|_form_build_id)" value="[^"]*""#).unwrap();
    drawn
        .into_iter()
        .map(|(region, html)| {
            let html = fresh.replace_all(&html, r#"name="$1" value="""#);
            (region, html.into_owned())
        })
        .collect()
}

/// The final `*` alone was a wildcard, and every other character itself.
fn path_matched(pattern: &str, path: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => path.starts_with(prefix),
        None => path == pattern,
    }
}

/// `Tile::is_visible` as the release before the move had it, to the letter:
/// what the moved tile is compared with.
fn was_visible(
    visibility: &Value,
    path: &str,
    user_roles: &[String],
    authenticated: bool,
    item_type: Option<&str>,
) -> bool {
    if let Some(audience) = visibility.get("audience").and_then(|v| v.as_str()) {
        match audience {
            "anonymous" if authenticated => return false,
            "authenticated" if !authenticated => return false,
            _ => {}
        }
    }
    if let Some(roles) = visibility.get("roles").and_then(|v| v.as_array()) {
        let role_match = roles.iter().any(|r| {
            let required = r.as_str().unwrap_or("");
            user_roles.iter().any(|ur| ur == required)
        });
        if !role_match {
            return false;
        }
    }
    if let Some(item_types) = visibility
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
    if let Some(paths) = visibility.get("paths").and_then(|v| v.as_array()) {
        return paths
            .iter()
            .any(|p| path_matched(p.as_str().unwrap_or(""), path));
    }
    if let Some(paths) = visibility.get("paths_exclude").and_then(|v| v.as_array()) {
        return !paths
            .iter()
            .any(|p| path_matched(p.as_str().unwrap_or(""), path));
    }
    true
}

/// An item of `item_type` as a page shows it: not stored.
fn shown_item(item_type: &str) -> Item {
    serde_json::from_value(json!({
        "id": Uuid::now_v7(), "current_revision_id": null, "type": item_type, "title": "Shown",
        "author_id": Uuid::nil(), "status": 1, "created": 1, "changed": 1, "promote": 0,
        "sticky": 0, "fields": {}, "stage_id": LIVE, "language": "en",
        "item_group_id": Uuid::now_v7(), "retention_days": null, "comment_mode": null, "kind": 0,
    }))
    .expect("an item")
}

fn names(of: &[&str]) -> Vec<String> {
    of.iter().map(|n| (*n).to_string()).collect()
}

// ---------------------------------------------------------------------------
// What a tile draws
// ---------------------------------------------------------------------------

/// Every tile type with every setting it has, by name.
fn settings() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "html_full",
            "custom_html",
            json!({ "body": "<p>Hello <em>tiles</em></p><script>x</script>", "format": "full_html" }),
        ),
        (
            "html_plain",
            "custom_html",
            json!({ "body": "Plain *words*\n and  spaces ", "format": "plain_text", "title_heading": "h3" }),
        ),
        (
            "html_none",
            "custom_html",
            json!({ "body": "<p>Default format</p>", "title_heading": "none" }),
        ),
        (
            "html_blank",
            "custom_html",
            json!({ "body": "", "format": "filtered_html", "title_heading": "h4" }),
        ),
        ("html_empty", "custom_html", json!({})),
        (
            "html_h2",
            "custom_html",
            json!({ "body": "<p>Two</p>", "title_heading": "h2" }),
        ),
        ("menu_main", "menu", json!({})),
        (
            "menu_footer",
            "menu",
            json!({ "menu_name": "footer", "title_heading": "h3" }),
        ),
        (
            "menu_blank",
            "menu",
            json!({ "menu_name": "footer", "display": "" }),
        ),
        (
            "menu_social",
            "menu",
            json!({ "menu_name": "social", "display": "social_nav" }),
        ),
        (
            "menu_tree",
            "menu",
            json!({ "menu_name": "docs", "display": "docs_tree" }),
        ),
        (
            "menu_pager",
            "menu",
            json!({ "menu_name": "docs", "display": "docs_pager" }),
        ),
        (
            "menu_contents",
            "menu",
            json!({ "menu_name": "docs", "display": "page_contents" }),
        ),
        (
            "gather_few",
            "gather_query",
            json!({ "query_id": "bg15p_pages", "items": 1, "title_heading": "h4" }),
        ),
        (
            "gather_full",
            "gather_query",
            json!({
                "query_id": "bg15p_pages", "items": 50, "route_args": true, "hide_title_when_empty": true,
                "offset": 0, "spread": { "name": "list", "settings": {} }, "row": { "lens": "teaser" },
            }),
        ),
        (
            "gather_skip",
            "gather_query",
            json!({ "query_id": "bg15p_pages", "offset": 9, "hide_title_when_empty": true }),
        ),
        (
            "gather_off",
            "gather_query",
            json!({ "query_id": "bg15p_pages", "route_args": false, "hide_title_when_empty": false }),
        ),
        (
            "gather_gone",
            "gather_query",
            json!({ "query_id": "no_such_gather" }),
        ),
        ("switch_all", "language_switcher", json!({})),
        (
            "switch_none",
            "language_switcher",
            json!({ "languages": [] }),
        ),
        (
            "switch_two",
            "language_switcher",
            json!({ "languages": ["en", "it"], "title_heading": "h3" }),
        ),
        ("login", "user_login", json!({ "title_heading": "h3" })),
        (
            "search",
            "search_form",
            json!({ "label": " Find it ", "placeholder": "Words here" }),
        ),
        (
            "search_blank",
            "search_form",
            json!({ "label": "", "placeholder": "" }),
        ),
        (
            "sections",
            "section_menu",
            json!({ "max_level": 3, "min_sections": 2 }),
        ),
        ("sections_few", "section_menu", json!({ "min_sections": 4 })),
        ("chat", "chat", json!({})),
    ]
}

/// Tiles of all eight types with every setting draw the same bytes after the
/// move as before it, for a visitor and for somebody signed in, and their
/// settings read the same.
#[tokio::test(flavor = "multi_thread")]
async fn every_tile_draws_the_same_after_the_move() {
    let db = before_the_move("bg15p_draw").await;
    let pool = db.pool();
    sqlx::query(
        "INSERT INTO language (id, label, weight, is_default, direction) \
         VALUES ('it', 'Italiano', 1, FALSE, 'ltr') ON CONFLICT DO NOTHING",
    )
    .execute(pool)
    .await
    .unwrap();
    for n in 1..=3 {
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                               tenant_id, item_group_id) \
             VALUES ($1, 'page', $2, $3, 1, $4, $4, '{}', $5, $1)",
        )
        .bind(Uuid::now_v7())
        .bind(format!("Listed {n}"))
        .bind(Uuid::nil())
        .bind(n)
        .bind(NETWORK)
        .execute(pool)
        .await
        .unwrap();
    }
    let mut stored = Vec::new();
    for (name, tile_type, config) in settings() {
        stored.push(tile(name).of(tile_type, config).store(pool).await);
    }

    upgrade(pool).await;

    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(json!({
        "query_id": "bg15p_pages", "label": "Pages",
        "definition": {
            "base_table": "item", "item_type": "page",
            "filters": [],
            "sorts": [{ "field": "title", "direction": "asc", "nulls": null }],
            "stage_aware": true,
        },
        "display": { "format": "table", "items_per_page": 20, "canonical_url": "/bg15p-pages" },
        "plugin": "core",
    }))
    .unwrap();
    state.gather().register_query(query).await.unwrap();

    let active = state.tiles().active().await.unwrap();
    let visitor = UserContext::anonymous();
    let member = UserContext::authenticated(Uuid::now_v7(), vec!["access content".into()]);
    let mut drew: BTreeSet<&str> = BTreeSet::new();
    for row in &stored {
        let after = active
            .iter()
            .find(|t| t.id == row.id)
            .unwrap_or_else(|| panic!("{} is not active", row.name));
        assert_eq!(
            (
                &after.tile_type,
                &after.config,
                &after.label,
                &after.visibility
            ),
            (&row.tile_type, &row.config, &row.label, &row.visibility),
            "{} reads the same",
            row.name
        );
        assert_eq!(said_of(row.id), Vec::<String>::new());
        for viewer in [&visitor, &member] {
            let roles = trovato_kernel::services::tile::viewer_roles(viewer);
            let page = Page {
                path: "/page",
                viewer,
                roles: &roles,
                item: None,
            };
            let was = draw(&state, &[row.as_read()], &page).await;
            let is = draw(&state, std::slice::from_ref(after), &page).await;
            assert_eq!(is, was, "{} signed in {}", row.name, viewer.authenticated);
            if !was.is_empty() {
                drew.insert(row.name.as_str());
            }
        }
    }
    let silent: Vec<&str> = settings()
        .iter()
        .map(|(name, ..)| *name)
        .filter(|name| !drew.contains(name))
        .collect();
    assert_eq!(
        silent,
        ["gather_gone", "sections_few"],
        "the comparison is of tiles that draw something"
    );

    // Together, in one region, they come in the order they came.
    let mut together: Vec<Tile> = stored.iter().map(Row::as_read).collect();
    together.sort_by(|a, b| (a.weight, &a.label).cmp(&(b.weight, &b.label)));
    let roles = trovato_kernel::services::tile::viewer_roles(&member);
    let page = Page {
        path: "/page",
        viewer: &member,
        roles: &roles,
        item: None,
    };
    assert_eq!(
        draw(&state, &active, &page).await,
        draw(&state, &together, &page).await
    );
}

// ---------------------------------------------------------------------------
// Where a tile shows
// ---------------------------------------------------------------------------

/// Every shape a visibility had, with the pages of [`PATHS`] a visitor saw the
/// tile on where that is worth reading.
fn rules() -> Vec<(&'static str, Value, Option<&'static [&'static str]>)> {
    vec![
        ("always", json!({}), Some(&PATHS)),
        (
            "prefix",
            json!({ "paths": ["/dashboard*"] }),
            Some(&["/dashboard", "/dashboard/a/b", "/dashboards"]),
        ),
        (
            "under",
            json!({ "paths": ["/dashboard/*"] }),
            Some(&["/dashboard/a/b"]),
        ),
        ("everything", json!({ "paths": ["*"] }), Some(&PATHS)),
        ("case", json!({ "paths": ["/News"] }), Some(&["/News"])),
        (
            "class",
            json!({ "paths": ["/page[1]"] }),
            Some(&["/page[1]"]),
        ),
        ("middle", json!({ "paths": ["/a*b"] }), Some(&["/a*b"])),
        (
            "middle_and_end",
            json!({ "paths": ["/a*b*"] }),
            Some(&["/a*b", "/a*b/c"]),
        ),
        (
            "two_stars",
            json!({ "paths": ["/a**"] }),
            Some(&["/a*b", "/a*b/c"]),
        ),
        (
            "syntax",
            json!({ "paths": ["/x{1,2}", "/x\\y", "/x!z"] }),
            Some(&["/x{1,2}", "/x\\y"]),
        ),
        (
            "encoded",
            json!({ "paths": ["/caf%C3%A9", "/a%20b*"] }),
            Some(&["/caf%C3%A9", "/a%20b"]),
        ),
        (
            "percent",
            json!({ "paths": ["/100%", "/50%25"] }),
            Some(&["/100%", "/50%25"]),
        ),
        (
            "several",
            json!({ "paths": ["/news", "/", "/news"] }),
            Some(&["/", "/news"]),
        ),
        (
            "but",
            json!({ "paths_exclude": ["/dashboard*", "/News"] }),
            None,
        ),
        ("but_all", json!({ "paths_exclude": ["*"] }), Some(&[])),
        (
            "both",
            json!({ "paths": ["/news", "/dashboard*"], "paths_exclude": ["/news"] }),
            Some(&["/dashboard", "/dashboard/a/b", "/dashboards", "/news"]),
        ),
        ("no_paths", json!({ "paths": [] }), Some(&[])),
        (
            "no_paths_but",
            json!({ "paths": [], "paths_exclude": ["/news"] }),
            Some(&[]),
        ),
        ("blank_path", json!({ "paths": [""] }), Some(&[])),
        ("nothing_but", json!({ "paths_exclude": [] }), Some(&PATHS)),
        (
            "unmet",
            json!({ "paths": ["/café", "/news"] }),
            Some(&["/news"]),
        ),
        ("unmet_only", json!({ "paths": ["/a b*"] }), Some(&[])),
        (
            "unmet_but",
            json!({ "paths_exclude": ["/café"] }),
            Some(&PATHS),
        ),
        ("visitors", json!({ "audience": "anonymous" }), Some(&PATHS)),
        ("members", json!({ "audience": "authenticated" }), Some(&[])),
        ("anyone", json!({ "audience": "" }), Some(&PATHS)),
        ("whoever", json!({ "audience": "everyone" }), Some(&PATHS)),
        ("role", json!({ "roles": ["editor"] }), Some(&[])),
        (
            "role_of_everybody",
            json!({ "roles": ["editor", "anonymous"] }),
            Some(&PATHS),
        ),
        ("role_gone", json!({ "roles": ["no_such_role"] }), Some(&[])),
        ("no_roles", json!({ "roles": [] }), Some(&[])),
        ("types", json!({ "item_types": ["page"] }), Some(&[])),
        (
            "types_gone",
            json!({ "item_types": ["no_such_type", "page"] }),
            Some(&[]),
        ),
        ("no_types", json!({ "item_types": [] }), Some(&PATHS)),
        (
            "all_of_it",
            json!({
                "audience": "authenticated", "roles": ["editor"], "item_types": ["page"],
                "paths": ["/news*"],
            }),
            Some(&[]),
        ),
        (
            "members_but",
            json!({ "audience": "authenticated", "paths_exclude": ["/news"] }),
            Some(&[]),
        ),
        (
            "unknown",
            json!({ "paths": ["/news"], "countries": ["it"] }),
            Some(&["/news"]),
        ),
    ]
}

/// The pages the rules are judged on, as their addresses have them.
const PATHS: [&str; 24] = [
    "/",
    "/News",
    "/news",
    "/news/today",
    "/dashboard",
    "/dashboard/a/b",
    "/dashboards",
    "/page1",
    "/page[1]",
    "/a*b",
    "/a*b/c",
    "/aXb",
    "/a/b",
    "/x{1,2}",
    "/x1",
    "/x\\y",
    "/xy",
    "/caf%C3%A9",
    "/a%20b",
    "/a%2Fb/c",
    "/100%",
    "/50%25",
    "/about",
    "/admin/people",
];

/// Each visibility shows its tile on exactly the pages, and to exactly the
/// people, it did before the move, drawn before the content or with the page.
#[tokio::test(flavor = "multi_thread")]
async fn every_rule_shows_its_tile_where_it_did() {
    let db = before_the_move("bg15p_rules").await;
    let pool = db.pool();
    let mut stored = Vec::new();
    for (name, visibility, _) in rules() {
        stored.push(tile(name).seen(visibility).store(pool).await);
    }

    upgrade(pool).await;

    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    let active = state.tiles().active().await.unwrap();
    let visitor = UserContext::anonymous();
    let member = UserContext::authenticated(Uuid::now_v7(), Vec::new());
    let page_item = shown_item("page");
    let other_item = shown_item("article");
    let mut seen_by_visitor: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (viewer, roles) in [
        (&visitor, names(&["anonymous"])),
        (&member, names(&["anonymous", "authenticated"])),
        (&member, names(&["anonymous", "authenticated", "editor"])),
    ] {
        for item in [None, Some(&page_item), Some(&other_item)] {
            for path in PATHS {
                let page = Page {
                    path,
                    viewer,
                    roles: &roles,
                    item,
                };
                let html = draw(&state, &active, &page)
                    .await
                    .remove("sidebar")
                    .unwrap_or_default();
                for row in &stored {
                    let shows = html.contains(&format!("id=\"tile-{}\"", row.name));
                    let showed = was_visible(
                        &row.visibility,
                        path,
                        &roles,
                        viewer.authenticated,
                        item.map(|i| i.item_type.as_str()),
                    );
                    assert_eq!(
                        shows,
                        showed,
                        "{} {} on {path} for {roles:?} beside {:?}",
                        row.name,
                        row.visibility,
                        item.map(|i| &i.item_type)
                    );
                    if shows && item.is_none() && !viewer.authenticated {
                        seen_by_visitor.entry(&row.name).or_default().push(path);
                    }
                }
            }
        }
    }
    for (name, _, wanted) in rules() {
        if let Some(wanted) = wanted {
            let seen: BTreeSet<&str> = seen_by_visitor
                .remove(name)
                .unwrap_or_default()
                .into_iter()
                .collect();
            assert_eq!(seen, wanted.iter().copied().collect(), "{name}");
        }
    }

    // The rules are stored as a placement writes them.
    for (name, conditions) in [
        ("prefix", json!({ "paths": ["/dashboard**"] })),
        ("class", json!({ "paths": ["/page\\[1\\]"] })),
        ("middle_and_end", json!({ "paths": ["/a\\*b**"] })),
        (
            "syntax",
            json!({ "paths": ["/x\\{1,2\\}", "/x\\\\y", "/x!z"] }),
        ),
        ("encoded", json!({ "paths": ["/café", "/a b**"] })),
        ("both", json!({ "paths": ["/news", "/dashboard**"] })),
        ("role_gone", json!({ "roles": ["no_such_role"] })),
        (
            "types_gone",
            json!({ "item_types": ["no_such_type", "page"] }),
        ),
        ("no_types", json!({})),
        ("whoever", json!({})),
    ] {
        let row = stored.iter().find(|r| r.name == name).unwrap();
        assert_eq!(
            moved(pool, row.id).await.unwrap().conditions,
            conditions,
            "{name}"
        );
    }

    // What was not carried over as it stood is said, and what hid a tile
    // everywhere hides it still, kept.
    let of = |name: &str| stored.iter().find(|r| r.name == name).unwrap();
    for (name, wanted) in [
        ("both", &["paths_exclude"][..]),
        ("no_paths", &["list of paths"]),
        ("no_paths_but", &["list of paths", "paths_exclude"]),
        ("blank_path", &["list of paths"]),
        ("unmet", &["/café"]),
        ("unmet_only", &["/a b*", "list of paths"]),
        ("unmet_but", &["/café"]),
        ("no_roles", &["list of roles"]),
        ("whoever", &["everyone"]),
        ("unknown", &["countries"]),
    ] {
        assert_said(of(name), "default", wanted);
    }
    for name in [
        "no_paths",
        "no_paths_but",
        "blank_path",
        "unmet_only",
        "no_roles",
    ] {
        assert!(!moved(pool, of(name).id).await.unwrap().shown, "{name}");
    }
    for row in &stored {
        let hidden = !moved(pool, row.id).await.unwrap().shown;
        assert_eq!(
            hidden,
            !active.iter().any(|t| t.id == row.id),
            "{}",
            row.name
        );
    }
    for name in [
        "prefix",
        "role_gone",
        "types_gone",
        "no_types",
        "anyone",
        "nothing_but",
    ] {
        assert_eq!(said_of(of(name).id), Vec::<String>::new(), "{name}");
    }
}

// ---------------------------------------------------------------------------
// What stops the upgrade, and what it says
// ---------------------------------------------------------------------------

/// A rule that cannot be read as one, or is longer than a placement holds, and
/// an item that has a tile's id, each stop the upgrade naming the tile; with
/// all of them mended it goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_tile_that_cannot_move_stops_the_upgrade_by_name() {
    let db = before_the_move("bg15p_stops").await;
    let pool = db.pool();
    let elsewhere = site(pool, "elsewhere").await;
    let many: Vec<String> = (0..101).map(|n| format!("/p{n}")).collect();
    let long = format!("/{}", "x".repeat(255));
    for (name, visibility, why) in [
        ("list", json!(["/news"]), "visibility is not an object"),
        ("words", json!("anonymous"), "visibility is not an object"),
        (
            "one_path",
            json!({ "paths": "/news" }),
            "paths are not a list",
        ),
        (
            "null_path",
            json!({ "paths": null }),
            "paths are not a list",
        ),
        ("numbers", json!({ "roles": [1] }), "roles are not a list"),
        (
            "a_type",
            json!({ "item_types": { "page": true } }),
            "item_types are not a list",
        ),
        (
            "but",
            json!({ "paths_exclude": [["/a"]] }),
            "paths_exclude are not a list",
        ),
        (
            "crowd",
            json!({ "audience": ["anonymous"] }),
            "audience is not a text",
        ),
        ("many", json!({ "paths": many }), "101"),
        (
            "long",
            json!({ "paths_exclude": [long] }),
            "longer than 255 bytes",
        ),
        // Each of these takes two bytes in a pattern.
        (
            "escaped",
            json!({ "paths": [format!("/{}", "[".repeat(128))] }),
            "longer than 255 bytes",
        ),
    ] {
        let row = Row {
            tenant: elsewhere,
            ..tile(name).seen(visibility)
        }
        .store(pool)
        .await;
        assert_eq!(asked(pool).await, [row.id], "{name}");
        let refusal = refused(pool).await;
        for part in [name, row.id.to_string().as_str(), "elsewhere", why] {
            assert!(refusal.contains(part), "{name}: no {part:?} in {refusal}");
        }
        sqlx::query("UPDATE tile SET visibility = '{}' WHERE id = $1")
            .bind(row.id)
            .execute(pool)
            .await
            .unwrap();
    }

    let taken = tile("taken").store(pool).await;
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                           tenant_id, item_group_id) \
         VALUES ($1, 'page', 'A page', $2, 1, 1, 1, '{}', $3, $1)",
    )
    .bind(taken.id)
    .bind(Uuid::nil())
    .bind(NETWORK)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(asked(pool).await, [taken.id]);
    let refusal = refused(pool).await;
    for part in [
        "taken",
        taken.id.to_string().as_str(),
        "default",
        "an item has the id",
    ] {
        assert!(refusal.contains(part), "no {part:?} in {refusal}");
    }
    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(taken.id)
        .execute(pool)
        .await
        .unwrap();

    // A placement that was there before has the id of one tile and the name of
    // another.
    let (id, name) = (
        tile("its_id").store(pool).await,
        tile("its_name").store(pool).await,
    );
    let other = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                           tenant_id, item_group_id) \
         VALUES ($1, 'basic', 'A tile', $2, 1, 1, 1, '{}', $3, $1)",
    )
    .bind(other)
    .bind(Uuid::nil())
    .bind(NETWORK)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tile_placement (id, tenant_id, machine_name, tile_id, region) \
         VALUES ($1, $2, 'its_name', $3, 'sidebar')",
    )
    .bind(id.id)
    .bind(NETWORK)
    .bind(other)
    .execute(pool)
    .await
    .unwrap();
    let mut both = [id.id, name.id];
    both.sort_unstable();
    assert_eq!(asked(pool).await, both);
    let refusal = refused(pool).await;
    for part in [
        "a placement has the id of the tile",
        "a placement of its site has its name",
    ] {
        assert!(refusal.contains(part), "no {part:?} in {refusal}");
    }
    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(other)
        .execute(pool)
        .await
        .unwrap();

    // Exactly the most a placement holds is no reason to stop.
    let most = tile("most")
        .seen(
            json!({ "paths": (0..100).map(|n| format!("/p{n}")).collect::<Vec<_>>(),
                      "roles": ["x"] }),
        )
        .store(pool)
        .await;
    assert_eq!(asked(pool).await, Vec::<Uuid>::new());
    upgrade(pool).await;
    assert_eq!(
        moved(pool, most.id).await.unwrap().conditions["paths"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    assert!(moved(pool, taken.id).await.is_some());
}

/// Every value a renderer refuses becomes what the page drew for it, a type
/// nothing draws and a tile on another stage are kept and not shown, and each
/// is said.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_not_carried_over_is_said_and_draws_as_it_did() {
    let db = before_the_move("bg15p_said").await;
    let pool = db.pool();
    let elsewhere = site(pool, "elsewhere").await;
    let gather = |more: Value| {
        let mut config = json!({ "query_id": "bg15p_pages" });
        for (key, value) in more.as_object().unwrap() {
            config[key] = value.clone();
        }
        config
    };
    // Name, type, settings, what the item keeps of them, whether it shows,
    // what is said.
    type Case = (
        &'static str,
        &'static str,
        Value,
        Value,
        bool,
        &'static [&'static str],
    );
    let cases: Vec<Case> = vec![
        (
            "heading",
            "custom_html",
            json!({ "body": "<p>x</p>", "title_heading": "h1" }),
            json!({ "body": { "value": "<p>x</p>" } }),
            true,
            &["title_heading"],
        ),
        (
            "words",
            "custom_html",
            json!({ "body": 5, "format": "full_html" }),
            json!({ "body": { "value": "", "format": "full_html" } }),
            true,
            &["body"],
        ),
        (
            "unknown_key",
            "custom_html",
            json!({ "body": "x", "colour": "red" }),
            json!({ "body": { "value": "x" } }),
            true,
            &["colour"],
        ),
        (
            "list_config",
            "custom_html",
            json!(["x"]),
            json!({}),
            true,
            &["settings"],
        ),
        (
            "menu_number",
            "menu",
            json!({ "menu_name": 7 }),
            json!({}),
            true,
            &["menu_name"],
        ),
        (
            "menu_display",
            "menu",
            json!({ "menu_name": "footer", "display": "wheel" }),
            json!({ "menu": "footer" }),
            true,
            &["display"],
        ),
        (
            "codes",
            "language_switcher",
            json!({ "languages": ["English"] }),
            json!({}),
            true,
            &["languages"],
        ),
        (
            "label_number",
            "search_form",
            json!({ "label": 1, "placeholder": "Here" }),
            json!({ "search_placeholder": "Here" }),
            true,
            &["label"],
        ),
        (
            "route_text",
            "gather_query",
            gather(json!({ "route_args": "true" })),
            json!({ "gather": "bg15p_pages" }),
            true,
            &["route_args"],
        ),
        (
            "too_many",
            "gather_query",
            gather(json!({ "items": 51 })),
            json!({ "gather": "bg15p_pages" }),
            false,
            &["items"],
        ),
        (
            "half",
            "gather_query",
            gather(json!({ "items": 2.5 })),
            json!({ "gather": "bg15p_pages" }),
            false,
            &["items"],
        ),
        (
            "before_first",
            "gather_query",
            gather(json!({ "offset": -1 })),
            json!({ "gather": "bg15p_pages" }),
            false,
            &["offset"],
        ),
        (
            "spread_text",
            "gather_query",
            gather(json!({ "spread": "list" })),
            json!({ "gather": "bg15p_pages" }),
            false,
            &["spread"],
        ),
        (
            "row_list",
            "gather_query",
            gather(json!({ "row": { "fields": "title" } })),
            json!({ "gather": "bg15p_pages" }),
            false,
            &["row"],
        ),
        (
            "deep",
            "section_menu",
            json!({ "max_level": 5 }),
            json!({}),
            false,
            &["max_level"],
        ),
        (
            "fewest",
            "section_menu",
            json!({ "min_sections": 0, "max_level": 3 }),
            json!({ "max_level": 3 }),
            false,
            &["min_sections"],
        ),
    ];
    let mut stored = Vec::new();
    for (name, tile_type, config, ..) in &cases {
        stored.push(tile(name).of(tile_type, config.clone()).store(pool).await);
    }

    // A type nothing draws: its text, where it had one, is kept.
    let slideshow = Row {
        tenant: elsewhere,
        ..tile("slideshow")
    }
    .of("slideshow", json!({ "body": "<p>Kept</p>", "speed": 3 }))
    .store(pool)
    .await;

    // Tiles on another stage, one of them with a live tile's name, two with
    // each other's, one of a name whose next is taken.
    let draft: Uuid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
         VALUES ($1, 'stages', 'Draft', 0, 1, 1)",
    )
    .bind(draft)
    .execute(pool)
    .await
    .unwrap();
    let on_draft = |name: &str| Row {
        stage: draft,
        ..tile(name)
    };
    tile("promo").store(pool).await;
    tile("promo_2").store(pool).await;
    // Two live tiles of one name, which nothing refused: the one shown keeps it.
    let hidden_twin = Row {
        status: 0,
        ..tile("twin")
    }
    .store(pool)
    .await;
    let twin = tile("twin").store(pool).await;
    // `/a%2Fb` was one address, and decoded it is `/a/b` too.
    let slash = tile("slash")
        .seen(json!({ "paths": ["/a%2Fb"] }))
        .store(pool)
        .await;
    let staged = on_draft("promo").store(pool).await;
    let alone = on_draft("alone").store(pool).await;
    let of_site = Row {
        tenant: elsewhere,
        ..on_draft("promo")
    }
    .store(pool)
    .await;

    upgrade(pool).await;

    for ((name, _, _, fields, shown, said), row) in cases.iter().zip(&stored) {
        let after = moved(pool, row.id).await.unwrap();
        assert_eq!((&after.fields, after.shown), (fields, *shown), "{name}");
        assert_said(row, "default", said);
    }
    let after = moved(pool, slideshow.id).await.unwrap();
    assert_eq!(after.item_type, "basic");
    assert_eq!(after.fields, json!({ "body": { "value": "<p>Kept</p>" } }));
    assert!(!after.shown);
    assert_said(&slideshow, "elsewhere", &["type slideshow", "speed"]);
    for (row, name, of) in [
        (&staged, "promo_3", "default"),
        (&alone, "alone", "default"),
        (&of_site, "promo", "elsewhere"),
    ] {
        let after = moved(pool, row.id).await.unwrap();
        assert_eq!((after.machine_name.as_str(), after.shown), (name, false));
        assert_eq!(after.stage_id, LIVE);
        assert_said(row, of, &["Draft"]);
    }
    assert!(said_of(staged.id)[0].contains("promo_3"));
    let after = moved(pool, twin.id).await.unwrap();
    assert_eq!((after.machine_name.as_str(), after.shown), ("twin", true));
    assert_eq!(said_of(twin.id), Vec::<String>::new());
    let after = moved(pool, hidden_twin.id).await.unwrap();
    assert_eq!(
        (after.machine_name.as_str(), after.shown),
        ("twin_2", false)
    );
    assert_said(&hidden_twin, "default", &["twin_2"]);
    assert!(moved(pool, slash.id).await.unwrap().shown);
    assert_said(
        &slash,
        "default",
        &["/a%2Fb has a character encoded that an address may hold as it is, and now matches both"],
    );

    // The page draws for each what it drew.
    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(json!({
        "query_id": "bg15p_pages", "label": "Pages",
        "definition": { "base_table": "item", "item_type": "page", "stage_aware": true },
        "display": { "format": "table", "items_per_page": 20 },
        "plugin": "core",
    }))
    .unwrap();
    state.gather().register_query(query).await.unwrap();
    let active = state.tiles().active().await.unwrap();
    let member = UserContext::authenticated(Uuid::now_v7(), vec!["access content".into()]);
    let roles = names(&["authenticated"]);
    let page = Page {
        path: "/page",
        viewer: &member,
        roles: &roles,
        item: None,
    };
    for row in &stored {
        let after: Vec<Tile> = active.iter().filter(|t| t.id == row.id).cloned().collect();
        assert_eq!(
            draw(&state, &after, &page).await,
            draw(&state, &[row.as_read()], &page).await,
            "{} {}",
            row.name,
            row.config
        );
    }
}

// ---------------------------------------------------------------------------
// Which tile is whose
// ---------------------------------------------------------------------------

/// Two sites with a tile of one name keep one each, and each tile keeps its
/// id, label, region, weight, status, dates and site, with one revision.
#[tokio::test(flavor = "multi_thread")]
async fn every_tile_keeps_its_id_its_site_and_its_dates() {
    let db = before_the_move("bg15p_sites").await;
    let pool = db.pool();
    let sites = [
        NETWORK,
        site(pool, "north").await,
        site(pool, "south").await,
    ];
    let mut stored = Vec::new();
    for (n, tenant) in sites.into_iter().enumerate() {
        let n32 = i32::try_from(n).unwrap();
        for (name, status) in [("welcome", 1), ("notice", 0), ("odd", 2)] {
            stored.push(
                Row {
                    tenant,
                    region: ["sidebar", "footer", "no_such_region"][n].to_string(),
                    weight: 7 - n32,
                    status,
                    created: 100 + i64::from(n32),
                    changed: 900 + i64::from(n32),
                    label: format!("{name} <{n}> à"),
                    ..tile(name)
                }
                .store(pool)
                .await,
            );
        }
    }

    upgrade(pool).await;

    for row in &stored {
        let after = moved(pool, row.id).await.unwrap();
        assert_eq!(
            after,
            Moved {
                machine_name: row.name.clone(),
                tile_id: row.id,
                theme: String::new(),
                region: row.region.clone(),
                weight: row.weight,
                shown: row.status == 1,
                conditions: json!({}),
                tenant_id: row.tenant,
                item_tenant: row.tenant,
                item_type: "basic".to_string(),
                title: row.label.clone(),
                fields: json!({ "body": { "value": format!("<p>Text of {}</p>", row.name) } }),
                item_status: 1,
                stage_id: LIVE,
                created: row.created,
                changed: row.changed,
                revisions: 1,
            }
        );
    }
    let count: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM tile_placement), (SELECT count(*) FROM item WHERE kind = 6)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(count, (9, 9));

    // Each site reads its own.
    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    for tenant in sites {
        let scope = Scope {
            tenant,
            network_host: tenant == NETWORK,
        };
        let mine = tenant_scope::scope(scope, state.tiles().active())
            .await
            .unwrap();
        let wanted: Vec<Uuid> = stored
            .iter()
            .filter(|r| r.tenant == tenant && r.status == 1)
            .map(|r| r.id)
            .collect();
        assert_eq!(mine.iter().map(|t| t.id).collect::<Vec<_>>(), wanted);
    }
}

/// More tiles than one batch holds, stopped in the second batch and run again:
/// what was moved is not moved twice, and every tile arrives.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_move_goes_on_where_it_stopped() {
    const TILES: i64 = 10_050;
    let db = before_the_move("bg15p_batches").await;
    let pool = db.pool();
    sqlx::query(
        "INSERT INTO tile (id, machine_name, label, region, tile_type, config, visibility, \
                           weight, status, plugin, stage_id, created, changed, tenant_id) \
         SELECT ('00000000-0000-7000-8000-' || lpad(to_hex(n), 12, '0'))::uuid, 'many_' || n, \
                'Many ' || n, 'sidebar', 'custom_html', jsonb_build_object('body', n::text), '{}', \
                0, 1, 'core', $2, n, n, $3 \
         FROM generate_series(1, $1) n",
    )
    .bind(TILES)
    .bind(LIVE)
    .bind(NETWORK)
    .execute(pool)
    .await
    .unwrap();
    // Something stops the second batch: the last tile's item cannot be stored.
    sqlx::raw_sql(
        "CREATE FUNCTION bg15p_stop() RETURNS TRIGGER LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'stopped here'; END $$; \
         CREATE TRIGGER bg15p_stop BEFORE INSERT ON item \
             FOR EACH ROW WHEN (NEW.title = 'Many 10050') EXECUTE FUNCTION bg15p_stop();",
    )
    .execute(pool)
    .await
    .unwrap();

    let stopped = trovato_kernel::db::run_migrations(pool).await;
    let stopped = format!("{:#}", stopped.expect_err("the upgrade went on"));
    assert!(stopped.contains("stopped here"), "{stopped}");
    let placed = "SELECT count(*) FROM tile_placement";
    let first: i64 = sqlx::query_scalar(placed).fetch_one(pool).await.unwrap();
    assert_eq!(first, 10_000, "the first batch is kept");
    // The rows are still there, and nobody writes behind the move.
    assert_eq!(rows(pool).await.len(), usize::try_from(TILES).unwrap());
    let refused = sqlx::query("UPDATE tile SET weight = 1 WHERE machine_name = 'many_10050'")
        .execute(pool)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("tiles are items"), "{refused}");

    sqlx::raw_sql("DROP TRIGGER bg15p_stop ON item; DROP FUNCTION bg15p_stop()")
        .execute(pool)
        .await
        .unwrap();
    upgrade(pool).await;
    let wrong: Vec<String> = sqlx::query_scalar(
        "SELECT n::text FROM generate_series(1, $1) n \
         LEFT JOIN tile_placement p ON p.machine_name = 'many_' || n AND p.tile_id = p.id \
         LEFT JOIN item i ON i.id = p.id AND i.title = 'Many ' || n AND i.created = n \
              AND i.fields = jsonb_build_object('body', jsonb_build_object('value', n::text)) \
         WHERE i.id IS NULL OR (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id) <> 1",
    )
    .bind(TILES)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(wrong, Vec::<String>::new());
    let all: i64 = sqlx::query_scalar(placed).fetch_one(pool).await.unwrap();
    assert_eq!(all, TILES);
}

// ---------------------------------------------------------------------------
// After the move
// ---------------------------------------------------------------------------

async fn find(state: &AppState, id: Uuid) -> Option<Tile> {
    Tile::find_by_id(state.db(), id).await.unwrap()
}

/// Tiles are added, changed, moved, hidden and deleted as they were, through
/// what the screens and the tools both call and through the service; a tile
/// placed twice shows a change in both places, and stays in the other when it
/// is deleted from one.
#[tokio::test(flavor = "multi_thread")]
async fn after_the_move_tiles_are_managed_as_before() {
    let db = before_the_move("bg15p_manage").await;
    let pool = db.pool();
    let row = Row {
        weight: 3,
        ..tile("greeting").seen(json!({ "paths": ["/news*"], "roles": ["anonymous"] }))
    }
    .store(pool)
    .await;
    upgrade(pool).await;
    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);

    // Moved, hidden and reworded: what is not named stays.
    let fields = |given: Value| serde_json::from_value::<TileFields>(given).unwrap();
    let change = fields(json!({
        "label": "Hello", "region": "footer", "weight": -2, "active": false,
        "body": "<p>New</p>", "title_heading": "h3",
    }));
    let after = Box::pin(tile_edit::update(&state, &admin, row.id, &change))
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        json!([
            after.id,
            after.machine_name,
            after.label,
            after.region,
            after.weight,
            after.status,
            after.tile_type,
            after.config,
            after.visibility,
            after.created,
        ]),
        json!([
            row.id, "greeting", "Hello", "footer", -2, 0, "custom_html",
            { "body": "<p>New</p>", "title_heading": "h3" },
            { "paths": ["/news*"], "roles": ["anonymous"] }, 1000,
        ])
    );
    assert!(after.changed > row.changed, "a change is dated");
    let read = find(&state, row.id).await.unwrap();
    assert_eq!(
        serde_json::to_value(&read).unwrap(),
        serde_json::to_value(&after).unwrap()
    );
    assert!(state.tiles().active().await.unwrap().is_empty());
    assert_eq!(moved(pool, row.id).await.unwrap().revisions, 2);
    // A change of place alone is no revision of the tile.
    let back = UpdateTile {
        status: Some(1),
        ..serde_json::from_value(json!({})).unwrap()
    };
    state.tiles().update(row.id, back).await.unwrap().unwrap();
    assert_eq!(moved(pool, row.id).await.unwrap().revisions, 2);
    assert_eq!(state.tiles().active().await.unwrap().len(), 1);

    // Added, and refused a second time.
    let added = fields(json!({
        "label": "Found", "region": "sidebar", "tile_type": "search_form", "search_label": "Find",
        "audience": "anonymous", "item_types": ["page"],
    }));
    let found = Box::pin(tile_edit::create(&state, &admin, "finder", &added))
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        found.visibility,
        json!({ "audience": "anonymous", "item_types": ["page"] })
    );
    assert_eq!(found.config["label"], "Find");
    let after = moved(pool, found.id).await.unwrap();
    assert_eq!(
        (after.tile_id, after.item_type.as_str()),
        (found.id, "search_form")
    );
    let again = Box::pin(tile_edit::create(&state, &admin, "finder", &added)).await;
    assert!(
        matches!(again, Err(tile_edit::SaveError::Invalid(_))),
        "{again:?}"
    );

    // Another type, whose settings start afresh.
    let retyped = Box::pin(tile_edit::update(
        &state,
        &admin,
        found.id,
        &fields(json!({ "tile_type": "menu", "menu_name": "footer" })),
    ))
    .await
    .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(retyped.tile_type, "menu");
    assert_eq!(moved(pool, found.id).await.unwrap().item_type, "menu");

    // Placed a second time: one tile, two places.
    let second = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tile_placement (id, tenant_id, machine_name, tile_id, region, weight) \
         VALUES ($1, $2, 'greeting_again', $3, 'sidebar', 9)",
    )
    .bind(second)
    .bind(NETWORK)
    .bind(row.id)
    .execute(pool)
    .await
    .unwrap();
    let there = find(&state, second).await.unwrap();
    assert_eq!(
        (there.label.as_str(), there.region.as_str()),
        ("Hello", "sidebar")
    );
    let words = fields(json!({ "body": "<p>Both</p>" }));
    Box::pin(tile_edit::update(&state, &admin, second, &words))
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        find(&state, row.id).await.unwrap().config["body"],
        "<p>Both</p>"
    );
    assert!(tile_edit::delete(&state, &admin, row.id).await.unwrap());
    assert!(!tile_edit::delete(&state, &admin, row.id).await.unwrap());
    assert!(find(&state, row.id).await.is_none());
    assert_eq!(
        find(&state, second).await.unwrap().config["body"],
        "<p>Both</p>"
    );
    let items = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item WHERE id = $1")
            .bind(row.id)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    assert_eq!(items().await, 1, "the other place has it");
    assert!(state.tiles().delete(second).await.unwrap());
    assert_eq!(items().await, 0, "nothing places it any more");

    // The service alone, as the theme and the importers call it.
    let made = state
        .tiles()
        .create(CreateTile {
            machine_name: "plain".into(),
            label: "Plain".into(),
            region: None,
            tile_type: None,
            config: Some(json!({ "body": "x", "format": "plain_text" })),
            visibility: Some(json!({ "paths_exclude": ["/a*"] })),
            weight: None,
            status: None,
            plugin: None,
            stage_id: None,
        })
        .await
        .unwrap();
    assert_eq!(
        (
            made.region.as_str(),
            made.tile_type.as_str(),
            made.weight,
            made.status
        ),
        ("sidebar", "custom_html", 0, 1)
    );
    assert_eq!(made.config, json!({ "body": "x", "format": "plain_text" }));
    assert_eq!(made.visibility, json!({ "paths_exclude": ["/a*"] }));
}

/// A tile item nobody published is published when one of its places is turned
/// on, and that is a version of it.
#[tokio::test(flavor = "multi_thread")]
async fn turning_a_place_on_publishes_its_tile_as_a_version() {
    let db = before_the_move("bg15p_publish").await;
    let pool = db.pool();
    let row = tile("draft").store(pool).await;
    upgrade(pool).await;
    // A version that is not published.
    sqlx::query(
        "WITH draft AS (INSERT INTO item_revision \
             (id, item_id, author_id, title, status, fields, created, tenant_id) \
             SELECT gen_random_uuid(), id, author_id, title, 0, fields, changed, tenant_id \
             FROM item WHERE id = $1 RETURNING id) \
         UPDATE item SET status = 0, current_revision_id = draft.id FROM draft WHERE item.id = $1",
    )
    .bind(row.id)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        Tile::find_by_id(pool, row.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        0
    );
    let on = || UpdateTile {
        status: Some(1),
        ..serde_json::from_value(json!({})).unwrap()
    };
    for _ in 0..2 {
        let shown = Tile::update(pool, row.id, on()).await.unwrap().unwrap();
        assert_eq!(shown.status, 1);
        let current: (i16, i16, i64) = sqlx::query_as(
            "SELECT i.status, r.status, \
                    (SELECT count(*) FROM item_revision v WHERE v.item_id = i.id) \
             FROM item i JOIN item_revision r ON r.id = i.current_revision_id WHERE i.id = $1",
        )
        .bind(row.id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(current, (1, 1, 3), "published once, in one version");
    }
}

/// Of two tiles added at once to a site with one place left, one is refused.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_place_of_a_site_is_given_once() {
    let db = before_the_move("bg15p_last").await;
    let pool = db.pool();
    let row = tile("first").store(pool).await;
    upgrade(pool).await;
    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    let place = "INSERT INTO tile_placement (id, tenant_id, machine_name, tile_id, region) \
                 SELECT gen_random_uuid(), $1, 'fill_' || n, $2, 'sidebar' \
                 FROM generate_series($3::int, $4::int) n";
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tile_placement WHERE tenant_id = $1")
            .bind(NETWORK)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let filled = i32::try_from(count().await).unwrap();
    sqlx::query(place)
        .bind(NETWORK)
        .bind(row.id)
        .bind(filled)
        .bind(498)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(count().await, 499);

    // Somebody else holds the site's names and takes the last place.
    let mut other = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('theme_tiles_placed:' || $1::text))")
        .bind(NETWORK)
        .execute(&mut *other)
        .await
        .unwrap();
    sqlx::query(place)
        .bind(NETWORK)
        .bind(row.id)
        .bind(499)
        .bind(499)
        .execute(&mut *other)
        .await
        .unwrap();
    let fields: TileFields = serde_json::from_value(json!({
        "label": "Late", "region": "sidebar", "tile_type": "custom_html", "body": "x",
    }))
    .unwrap();
    let late = Box::pin(tile_edit::create(&state, &admin, "late", &fields));
    let taken = async {
        // Once the other has found a place free, and waits for the names.
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_locks l JOIN pg_database d ON d.oid = l.database \
             WHERE d.datname = current_database() AND l.locktype = 'advisory' AND NOT l.granted)",
        )
        .fetch_one(pool)
        .await
        .unwrap()
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        other.commit().await.unwrap();
    };
    let (late, ()) = tokio::join!(late, taken);
    match late {
        Err(tile_edit::SaveError::Invalid(problems)) => {
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(format!("{problems:?}").contains("at most"), "{problems:?}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(count().await, 500);
}

/// An import whose own menu tile cannot be stored changes nothing: the site
/// keeps the one it was made with.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_that_cannot_store_its_menu_tile_takes_none_away() {
    let db = before_the_move("bg15p_menu_kept").await;
    let pool = db.pool();
    upgrade(pool).await;
    let seeded: Uuid = sqlx::query_scalar(
        "INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'kept', 'kept') \
         RETURNING md5(id::text || ':main_menu')::uuid",
    )
    .bind(Uuid::now_v7())
    .fetch_one(pool)
    .await
    .unwrap();
    let site: Uuid = sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = 'kept'")
        .fetch_one(pool)
        .await
        .unwrap();
    sqlx::query("SELECT seed_site_main_menu($1)")
        .bind(site)
        .execute(pool)
        .await
        .unwrap();
    let before = moved(pool, seeded).await.expect("the seeded menu tile");
    let page = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                           tenant_id, item_group_id) \
         VALUES ($1, 'page', 'A page', $2, 1, 1, 1, '{}', $3, $1)",
    )
    .bind(page)
    .bind(Uuid::nil())
    .bind(site)
    .execute(pool)
    .await
    .unwrap();

    let scope = Scope {
        tenant: site,
        network_host: false,
    };
    for (id, visibility, why) in [
        (page, json!({}), "already an item"),
        (
            Uuid::now_v7(),
            json!({ "paths": "/news" }),
            "paths are not a list",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            &format!("tile.{id}.yml"),
            &json!({
                "id": id, "machine_name": "own_nav", "label": "Ours", "region": "header",
                "tile_type": "menu", "config": { "menu_name": "main" }, "visibility": visibility,
                "weight": 0, "status": 1, "plugin": "core", "stage_id": LIVE, "created": 0,
                "changed": 0,
            }),
        );
        let storage = DirectConfigStorage::new(pool.clone());
        let refusal = tenant_scope::scope(
            scope,
            Box::pin(import_config(&storage, pool, dir.path(), false)),
        )
        .await
        .expect_err("a tile that cannot be stored");
        let refusal = format!("{refusal:#}");
        assert!(refusal.contains(why), "{refusal}");
        assert_eq!(moved(pool, seeded).await.as_ref(), Some(&before), "{why}");
    }
}

/// A new site gets its main menu's tile, its theme's tiles once, and an
/// imported main menu of its own in the place of the seeded one.
#[tokio::test(flavor = "multi_thread")]
async fn after_the_move_a_new_site_gets_its_tiles() {
    let db = before_the_move("bg15p_new_site").await;
    let pool = db.pool();
    upgrade(pool).await;
    let owner = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
         VALUES ($1, 'owner', '', 'owner@example.com', 1, $2)",
    )
    .bind(owner)
    .bind(NETWORK)
    .execute(pool)
    .await
    .unwrap();
    let mut made = Vec::new();
    for name in ["first", "second"] {
        let site = trovato_kernel::services::tenant_service::create_site(
            pool, name, name, owner, None, None, None,
        )
        .await
        .unwrap();
        made.push(site.tenant.id);
    }
    let [first, second] = made[..] else {
        unreachable!("two sites")
    };
    let menu_id = |tenant: Uuid| async move {
        sqlx::query_scalar::<_, Uuid>("SELECT md5($1::text || ':main_menu')::uuid")
            .bind(tenant)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    for tenant in [first, second] {
        let id = menu_id(tenant).await;
        let tile = moved(pool, id).await.expect("the seeded menu tile");
        assert_eq!(
            (
                tile.machine_name.as_str(),
                tile.tile_id,
                tile.region.as_str(),
                tile.tenant_id
            ),
            ("main_menu", id, "navigation", tenant)
        );
        assert_eq!(
            tile.fields,
            json!({ "menu": "main", "display": "main_nav" })
        );
        assert_eq!((tile.item_type.as_str(), tile.revisions), ("menu", 1));
    }

    // A theme gives its tiles once: one the site removed stays removed.
    let default: trovato_kernel::theme::default_tiles::DefaultTile =
        serde_json::from_value(json!({
            "machine_name": "strapline", "label": "Strapline", "region": "header",
            "tile_type": "custom_html", "config": { "body": "<p>Hi</p>" }, "weight": 4,
        }))
        .unwrap();
    let place =
        || trovato_kernel::theme::default_tiles::place(pool, first, std::slice::from_ref(&default));
    let named = "SELECT id FROM tile_placement WHERE machine_name = 'strapline'";
    place().await.unwrap();
    let given: Vec<Uuid> = sqlx::query_scalar(named).fetch_all(pool).await.unwrap();
    assert_eq!(given.len(), 1);
    let tile = moved(pool, given[0]).await.unwrap();
    assert_eq!(
        (tile.tenant_id, tile.item_tenant, tile.weight),
        (first, first, 4)
    );
    assert_eq!(tile.fields, json!({ "body": { "value": "<p>Hi</p>" } }));
    place().await.unwrap();
    let again: Vec<Uuid> = sqlx::query_scalar(named).fetch_all(pool).await.unwrap();
    assert_eq!(again, given);
    let scope = Scope {
        tenant: first,
        network_host: false,
    };
    assert!(
        tenant_scope::scope(scope, Tile::delete(pool, given[0]))
            .await
            .unwrap()
    );
    place().await.unwrap();
    let after: Vec<Uuid> = sqlx::query_scalar(named).fetch_all(pool).await.unwrap();
    assert_eq!(after, Vec::<Uuid>::new());

    // The first site brings a main menu and a tile for it.
    let dir = tempfile::tempdir().unwrap();
    let (link, own) = (Uuid::now_v7(), Uuid::now_v7());
    write(
        dir.path(),
        &format!("menu_link.{link}.yml"),
        &json!({
            "id": link, "menu_name": "main", "path": "/writing", "title": "Writing", "parent_id": null,
            "weight": 1, "hidden": false, "plugin": "core", "stage_id": LIVE, "created": 0, "changed": 0,
        }),
    );
    write(
        dir.path(),
        &format!("tile.{own}.yml"),
        &json!({
            "id": own, "machine_name": "own_nav", "label": "Ours", "region": "header",
            "tile_type": "menu", "config": { "menu_name": "main" }, "visibility": {}, "weight": 0,
            "status": 1, "plugin": "core", "stage_id": LIVE, "created": 0, "changed": 0,
        }),
    );
    let storage = DirectConfigStorage::new(pool.clone());
    tenant_scope::scope(
        scope,
        Box::pin(import_config(&storage, pool, dir.path(), false)),
    )
    .await
    .unwrap();
    assert_eq!(
        moved(pool, menu_id(first).await).await,
        None,
        "the seeded tile"
    );
    let nav: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT p.tenant_id, p.machine_name::text FROM tile_placement p \
         JOIN item i ON i.id = p.tile_id WHERE i.type = 'menu' AND p.tenant_id = ANY($1) \
         AND COALESCE(i.fields->>'menu', 'main') = 'main' \
         ORDER BY 2",
    )
    .bind(&made)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        nav,
        [
            (second, "main_menu".to_string()),
            (first, "own_nav".to_string())
        ]
    );
    let orphans: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM item i WHERE i.kind = 6 \
         AND NOT EXISTS (SELECT 1 FROM tile_placement p WHERE p.tile_id = i.id)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(orphans, 0, "a tile that is gone leaves no item");

    // A site's tiles go with it, and no other site's.
    sqlx::query("DELETE FROM tenant WHERE id = $1")
        .bind(first)
        .execute(pool)
        .await
        .unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT tenant_id FROM item WHERE kind = 6 AND tenant_id = ANY($1)",
    )
    .bind(&made)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(left, [second]);
}

// ---------------------------------------------------------------------------
// Config files
// ---------------------------------------------------------------------------

fn write(dir: &Path, name: &str, content: &Value) {
    std::fs::write(
        dir.join(name),
        serde_json::to_string_pretty(content).unwrap(),
    )
    .unwrap();
}

/// Every `tile.*.yml` of `dir`, read.
fn tile_files(dir: &Path) -> BTreeMap<String, Value> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_name().to_string_lossy().starts_with("tile."))
        .map(|e| {
            let text = std::fs::read_to_string(e.path()).unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                serde_yml::from_str(&text).unwrap(),
            )
        })
        .collect()
}

async fn import(pool: &PgPool, dir: &Path) -> ConfigOpResult {
    let storage = DirectConfigStorage::new(pool.clone());
    Box::pin(import_changed_config(&storage, pool, dir, false))
        .await
        .unwrap_or_else(|e| panic!("{e:#}"))
}

/// The placements and items `ids` name.
async fn made(pool: &PgPool, ids: &[Uuid]) -> Vec<Moved> {
    let mut all = Vec::new();
    for id in ids {
        let one = moved(pool, *id).await;
        all.push(one.unwrap_or_else(|| panic!("no tile {id}")));
    }
    all
}

/// `one` with the choices its fields hold as texts of JSON read: which spaces
/// such a text has says nothing.
fn read(mut one: Moved) -> Moved {
    for name in ["spread", "row"] {
        if let Some(choice) = one.fields.get_mut(name) {
            *choice = serde_json::from_str(choice.as_str().unwrap()).unwrap();
        }
    }
    one
}

/// A `tile.*.yml` exported before the move imports after it, into what the move
/// itself made of the same tile; an export after the move writes the file the
/// release before it wrote; an export imported again changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_tile_file_from_before_the_move_imports_after_it() {
    let db = before_the_move("bg15p_files").await;
    let pool = db.pool();
    let mut stored = Vec::new();
    for (name, tile_type, config) in settings() {
        stored.push(tile(name).of(tile_type, config).store(pool).await);
    }
    for (name, visibility, _) in rules() {
        stored.push(
            tile(&format!("rule_{name}"))
                .seen(visibility)
                .store(pool)
                .await,
        );
    }
    stored.push(
        tile("slideshow")
            .of("slideshow", json!({ "body": "x", "speed": 3 }))
            .store(pool)
            .await,
    );
    // The name of a tile type now, and of nothing a page drew then.
    stored.push(
        tile("basic")
            .of("basic", json!({ "body": "x" }))
            .store(pool)
            .await,
    );
    let ids: Vec<Uuid> = stored.iter().map(|r| r.id).collect();
    // The file the release before the move wrote is the tile, serialized.
    let old = tempfile::tempdir().unwrap();
    for row in &stored {
        let file = serde_json::to_value(row.as_read()).unwrap();
        write(old.path(), &format!("tile.{}.yml", row.id), &file);
    }

    upgrade(pool).await;
    let by_the_move = made(pool, &ids).await;

    // Into an install with none of them.
    let other = common::migrated_db::migrated_scratch_db("bg15p_files_in").await;
    let first = import(other.pool(), old.path()).await;
    assert_eq!(first.counts.get("tile"), Some(&stored.len()), "{first:?}");
    let by_the_import = made(other.pool(), &ids).await;
    for (import, moved) in by_the_import.into_iter().zip(&by_the_move) {
        assert_eq!(read(import), read(moved.clone()));
    }
    // What the upgrade says of a tile, an import says of its file.
    for row in &stored {
        let named = first
            .warnings
            .iter()
            .filter(|w| {
                w.contains(&format!("tile {} ", row.name)) || w.contains(&row.id.to_string())
            })
            .count();
        assert_eq!(
            named > 0,
            !said_of(row.id).is_empty(),
            "{}: {:#?}",
            row.name,
            first.warnings
        );
    }
    let again = import(other.pool(), old.path()).await;
    assert_eq!(
        (again.total(), again.unchanged),
        (0, stored.len()),
        "{again:?}"
    );

    // What the move left exports as the file it was, for every tile the move
    // carried over as it stood.
    let out = tempfile::tempdir().unwrap();
    let storage = DirectConfigStorage::new(pool.clone());
    export_config(&storage, pool, out.path(), false)
        .await
        .unwrap();
    let written = tile_files(out.path());
    assert_eq!(written.len(), stored.len());
    for row in &stored {
        let file = format!("tile.{}.yml", row.id);
        if said_of(row.id).is_empty()
            && ![
                "rule_several",
                "rule_anyone",
                "rule_no_types",
                "rule_nothing_but",
                "rule_percent",
            ]
            .contains(&row.name.as_str())
        {
            assert_eq!(
                written[&file],
                serde_json::to_value(row.as_read()).unwrap(),
                "{}",
                row.name
            );
        }
        // A tile is written as a tile and not once more as an item.
        assert!(!out.path().join(format!("item.{}.yml", row.id)).exists());
    }

    // And in again: nothing changes.
    let before = made(pool, &ids).await;
    let back = import(pool, out.path()).await;
    assert_eq!(back.counts.get("tile"), None, "{back:?}");
    assert_eq!(back.warnings, Vec::<String>::new());
    assert_eq!(made(pool, &ids).await, before);
    let everywhere = import_config(&storage, pool, out.path(), false)
        .await
        .unwrap();
    assert_eq!(everywhere.counts.get("tile"), Some(&stored.len()));
    assert_eq!(made(pool, &ids).await, before);
}
