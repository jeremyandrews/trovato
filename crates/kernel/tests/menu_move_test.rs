// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every menu link becomes an item (BG15 part 20): the
//! `incompatible_menu_links_into_items` migrations on a database holding what
//! the release before them wrote.
//!
//! A scratch database is migrated to the version before the move (the migrator
//! cut off there) and given rows of `menu_link` as that release stored them. The
//! rest of the migrations then run as an upgrade runs them
//! (`db::run_migrations`). What a page drew before is taken from the rows
//! themselves through a copy, kept here, of the rules that drew them ([`before`]).
//! What it draws after is what the running release draws.
//!
//! Requires Postgres (a user allowed to create a database) and Redis. Each
//! test's database is its own and is dropped when the test ends.

mod common;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use tokio::sync::OnceCell;
use trovato_kernel::config::Config;
use trovato_kernel::config_storage::yaml::{ConfigOpResult, export_config, import_config};
use trovato_kernel::config_storage::{ConfigStorage, DirectConfigStorage};
use trovato_kernel::menu::navigation::{clear_local_config_menus, site_menus};
use trovato_kernel::models::{Item, MenuLink, UpdateMenuLink};
use trovato_kernel::stage::review::resolution_from;
use trovato_kernel::state::AppState;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_test_utils::{ScratchDb, ScratchRun};
use uuid::Uuid;

/// What the move's file names hold, after the version.
const MOVE: &str = "incompatible_menu_links_into_items";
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

/// This process's run and its database from before the move, which each test copies:
/// the migrations up to there take most of a test's time.
static BEFORE: OnceCell<(ScratchRun, String)> = OnceCell::const_new();

/// A database as the release before the move left it, with no link, and with
/// Italian beside English.
async fn before_the_move(label: &str) -> ScratchDb {
    trovato_test_utils::env::load_dotenv();
    log();
    let (run, template) = BEFORE
        .get_or_init(|| async {
            let run = ScratchRun::begin_scratch_run().await;
            let db = make_before_the_move(&run.scratch_label("before")).await;
            (run, db.keep_until_exit().await)
        })
        .await;
    ScratchDb::create_from_template(&run.scratch_label(label), template).await
}

/// The database [`before_the_move`] copies.
async fn make_before_the_move(label: &str) -> ScratchDb {
    let db = ScratchDb::create(label).await;
    migrations_before(move_versions().first().copied())
        .await
        .run(db.pool())
        .await
        .unwrap();
    sqlx::raw_sql(
        "DELETE FROM menu_link; \
         INSERT INTO language (id, label, weight, is_default, direction) \
         VALUES ('it', 'Italiano', 1, FALSE, 'ltr') ON CONFLICT DO NOTHING;",
    )
    .execute(db.pool())
    .await
    .unwrap();
    db
}

/// Upgrade, as `trovato migrate` does.
async fn upgrade(pool: &PgPool) {
    trovato_kernel::db::run_migrations(pool).await.unwrap();
    assert!(!has_table(pool).await, "the menu_link table is gone");
}

async fn has_table(pool: &PgPool) -> bool {
    sqlx::query_scalar("SELECT to_regclass('public.menu_link') IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Every row of `menu_link`, by id.
async fn rows(pool: &PgPool) -> Vec<Value> {
    sqlx::query_scalar("SELECT to_jsonb(t) FROM menu_link t ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// The upgrade's refusal, with everything it says. Nothing has changed then.
async fn refused(pool: &PgPool) -> String {
    let links = rows(pool).await;
    let menus = "SELECT to_jsonb(m) FROM menu m ORDER BY tenant_id, name";
    let menus_before: Vec<Value> = sqlx::query_scalar(menus).fetch_all(pool).await.unwrap();
    let refusal = match trovato_kernel::db::run_migrations(pool).await {
        Ok(()) => panic!("the upgrade went on"),
        Err(e) => format!("{e:#}"),
    };
    assert_eq!(rows(pool).await, links, "a refused upgrade changes nothing");
    let menus_after: Vec<Value> = sqlx::query_scalar(menus).fetch_all(pool).await.unwrap();
    assert_eq!(menus_after, menus_before);
    refusal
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

/// A stage beside Live, as its rows.
async fn stage(pool: &PgPool, label: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO category_tag (id, category_id, label, created, changed) \
         VALUES ($1, 'stages', $2, 1, 1)",
    )
    .bind(id)
    .bind(label)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
         VALUES ($1, $2, 'internal', FALSE)",
    )
    .bind(id)
    .bind(label.to_lowercase())
    .execute(pool)
    .await
    .unwrap();
    id
}

/// A published page of `site` on `stage`, with an Italian translation when
/// `italian` names its title.
async fn page(pool: &PgPool, site: Uuid, on: Uuid, title: &str, italian: Option<&str>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                           tenant_id, item_group_id, stage_id) \
         VALUES ($1, 'page', $2, $3, 1, 5, 5, '{}', $4, $1, $5)",
    )
    .bind(id)
    .bind(title)
    .bind(Uuid::nil())
    .bind(site)
    .bind(on)
    .execute(pool)
    .await
    .unwrap();
    let revision = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                    tenant_id) \
         SELECT $1, id, author_id, title, status, fields, created, tenant_id FROM item \
         WHERE id = $2",
    )
    .bind(revision)
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2")
        .bind(revision)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    if let Some(italian) = italian {
        sqlx::query("SELECT translation_into_item($1, 'it', $2, '{}', 5, 5, false, 5)")
            .bind(id)
            .bind(italian)
            .execute(pool)
            .await
            .unwrap();
    }
    id
}

/// An address of the page `item`.
async fn address(pool: &PgPool, site: Uuid, item: Uuid, alias: &str, language: &str, made: i64) {
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed, \
                                tenant_id) \
         VALUES ($1, '/item/' || $2::text, $3, $4, $5, $6, $6, $7)",
    )
    .bind(Uuid::now_v7())
    .bind(item)
    .bind(alias)
    .bind(language)
    .bind(LIVE)
    .bind(made)
    .bind(site)
    .execute(pool)
    .await
    .unwrap();
}

/// A row of `menu_link`, as the release before the move stored it.
#[derive(Clone)]
struct Row {
    tenant: Uuid,
    link: MenuLink,
}

fn link(menu: &str, path: &str, title: &str) -> Row {
    Row {
        tenant: NETWORK,
        link: MenuLink {
            id: Uuid::now_v7(),
            menu_name: menu.to_string(),
            path: path.to_string(),
            title: title.to_string(),
            parent_id: None,
            weight: 0,
            hidden: false,
            plugin: "core".to_string(),
            stage_id: LIVE,
            follows_page: false,
            created: 1000,
            changed: 2000,
        },
    }
}

impl Row {
    fn of(self, tenant: Uuid) -> Self {
        Self { tenant, ..self }
    }

    fn with(mut self, change: impl FnOnce(&mut MenuLink)) -> Self {
        change(&mut self.link);
        self
    }

    fn under(self, parent: &Self) -> Self {
        let parent = parent.link.id;
        self.with(|link| link.parent_id = Some(parent))
    }

    fn weighing(self, weight: i32) -> Self {
        self.with(|link| link.weight = weight)
    }

    fn hidden(self) -> Self {
        self.with(|link| link.hidden = true)
    }

    async fn store(self, pool: &PgPool) -> Self {
        let l = &self.link;
        sqlx::query(
            "INSERT INTO menu_link (id, menu_name, path, title, parent_id, weight, hidden, \
                                    plugin, stage_id, created, changed, tenant_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(l.id)
        .bind(&l.menu_name)
        .bind(&l.path)
        .bind(&l.title)
        .bind(l.parent_id)
        .bind(l.weight)
        .bind(l.hidden)
        .bind(&l.plugin)
        .bind(l.stage_id)
        .bind(l.created)
        .bind(l.changed)
        .bind(self.tenant)
        .execute(pool)
        .await
        .unwrap();
        self
    }
}

/// Hang links past the rule that a write of one kept, as rows from before it
/// may be: `(link, parent)`.
async fn hang(pool: &PgPool, pairs: &[(&Row, &Row)]) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE menu_link DISABLE TRIGGER USER")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (one, parent) in pairs {
        sqlx::query("UPDATE menu_link SET parent_id = $2 WHERE id = $1")
            .bind(one.link.id)
            .bind(parent.link.id)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query("ALTER TABLE menu_link ENABLE TRIGGER USER")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// The item a link became.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct Moved {
    item_type: String,
    tenant_id: Uuid,
    menu_name: Option<String>,
    title: String,
    status: i16,
    stage_id: Uuid,
    created: i64,
    changed: i64,
    author_id: Uuid,
    language: String,
    fields: Value,
    revisions: i64,
}

async fn moved(pool: &PgPool, id: Uuid) -> Moved {
    sqlx::query_as(
        "SELECT i.type AS item_type, i.tenant_id, i.menu_name, i.title, i.status, i.stage_id, \
                i.created, i.changed, i.author_id, i.language, i.fields, \
                (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id \
                 AND r.id = i.current_revision_id AND r.fields = i.fields AND r.title = i.title \
                 AND r.status = i.status AND r.created = i.changed) AS revisions \
         FROM item i WHERE i.id = $1 AND i.kind = 7",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .unwrap()
    .unwrap_or_else(|| panic!("no link {id}"))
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
/// messages at. Installed once, before the first migration.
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

/// The lines the upgrade logged that hold `words`.
fn said(words: &str) -> Vec<String> {
    String::from_utf8_lossy(&log().lock().unwrap())
        .lines()
        .filter(|line| line.contains(words))
        .map(str::to_string)
        .collect()
}

/// The upgrade said one line of `row`, naming it and holding `wanted`.
fn assert_said(row: &Row, wanted: &str) {
    let said = said(&row.link.id.to_string());
    assert_eq!(said.len(), 1, "{}: {said:#?}", row.link.title);
    for part in [row.link.title.as_str(), wanted] {
        assert!(said[0].contains(part), "no {part:?} in {}", said[0]);
    }
}

// ---------------------------------------------------------------------------
// What a menu drew before the move
// ---------------------------------------------------------------------------

/// The rules that drew a menu in the release before the move, copied from its
/// `menu::navigation`, over the rows of the `menu_link` table.
mod before {
    use std::collections::{BTreeMap, HashMap, HashSet};

    use trovato_kernel::menu::MenuTreeLink;
    use trovato_kernel::menu::navigation::{is_active, viewer_may_follow};
    use trovato_kernel::models::{MenuLink, UrlAlias};
    use trovato_kernel::state::AppState;
    use trovato_kernel::tap::UserContext;
    use uuid::Uuid;

    fn strip_query(path: &str) -> &str {
        path.split(['?', '#']).next().unwrap_or(path)
    }

    fn item_of(path: &str) -> Option<Uuid> {
        path.strip_prefix("/item/")
            .and_then(|id| Uuid::parse_str(id).ok())
    }

    fn strip_language<'a>(path: &'a str, known: &[String]) -> (&'a str, Option<&'a str>) {
        if let Some(trimmed) = path.strip_prefix('/') {
            let (candidate, rest) = match trimmed.find('/') {
                Some(at) => (&trimmed[..at], &trimmed[at..]),
                None => (trimmed, "/"),
            };
            if known.iter().any(|l| l == candidate) {
                return (rest, Some(candidate));
            }
        }
        (path, None)
    }

    fn path_in(path: &str, language: &str, known: &[String]) -> Option<String> {
        if !path.starts_with('/') || path.starts_with("//") {
            return None;
        }
        let bare = strip_query(path);
        if !trovato_kernel::middleware::language::is_served_per_language(bare)
            || strip_language(bare, known).0 != bare
        {
            return None;
        }
        let rest = if bare == "/" { &path[1..] } else { path };
        Some(format!("/{language}{rest}"))
    }

    fn without_descendants_of(links: Vec<MenuLink>, mut dropped: HashSet<Uuid>) -> Vec<MenuLink> {
        loop {
            let before = dropped.len();
            for link in &links {
                if link.parent_id.is_some_and(|p| dropped.contains(&p)) {
                    dropped.insert(link.id);
                }
            }
            if dropped.len() == before {
                break;
            }
        }
        links
            .into_iter()
            .filter(|link| !dropped.contains(&link.id))
            .collect()
    }

    /// What `viewer` followed of `rows`, in the order they were read in, and the
    /// trees made of it, on the page at `requested` in `language`.
    pub async fn drawn(
        state: &AppState,
        rows: &[MenuLink],
        viewer: &UserContext,
        language: &str,
        requested: &str,
    ) -> (Vec<MenuLink>, BTreeMap<String, Vec<MenuTreeLink>>) {
        let paths: Vec<String> = rows
            .iter()
            .flat_map(|l| [strip_query(&l.path).to_string(), l.path.clone()])
            .collect();
        let sources = UrlAlias::sources_for_aliases(
            state.db(),
            &paths,
            &[super::LIVE],
            &state.default_language(),
        )
        .await
        .unwrap();
        let known = state.known_languages();

        // In the page's language.
        let mut links = rows.to_vec();
        if language != state.default_language() {
            let target = |path: &str| {
                let page = strip_query(path);
                item_of(page).or_else(|| {
                    sources
                        .get(path)
                        .or_else(|| sources.get(page))
                        .and_then(|source| item_of(source))
                })
            };
            let ids: Vec<Uuid> = links.iter().filter_map(|l| target(&l.path)).collect();
            let titles = state
                .items()
                .translated_titles_for(&ids, language)
                .await
                .unwrap();
            for link in &mut links {
                match target(&link.path) {
                    None => {
                        if let Some(path) = path_in(&link.path, language, &known) {
                            link.path = path;
                        }
                    }
                    Some(id) => {
                        if let Some((translated, original)) = titles.get(&id) {
                            link.path = format!("/{language}{}", link.path);
                            if link.title == *original && !translated.is_empty() {
                                link.title.clone_from(translated);
                            }
                        }
                    }
                }
            }
        }

        // What the viewer may follow, by the paths as stored.
        let refused: HashSet<Uuid> = if viewer.is_network_admin() {
            HashSet::new()
        } else {
            rows.iter()
                .filter(|l| {
                    let path = strip_query(&l.path);
                    let target = sources.get(path).map_or(path, String::as_str);
                    !viewer_may_follow(state, viewer, path)
                        || !viewer_may_follow(state, viewer, target)
                })
                .map(|l| l.id)
                .collect()
        };
        let followed = without_descendants_of(links, refused);

        // The trees.
        let hidden = followed.iter().filter(|l| l.hidden).map(|l| l.id).collect();
        let shown = without_descendants_of(followed.clone(), hidden);
        let mut trees: BTreeMap<String, Vec<MenuTreeLink>> = BTreeMap::new();
        for menu in followed.iter().map(|l| &l.menu_name) {
            if trees.contains_key(menu) {
                continue;
            }
            let of_menu: Vec<&MenuLink> = shown.iter().filter(|l| l.menu_name == *menu).collect();
            let ids: HashSet<Uuid> = of_menu.iter().map(|l| l.id).collect();
            let mut under: HashMap<Option<Uuid>, Vec<&MenuLink>> = HashMap::new();
            for link in of_menu {
                let parent = link.parent_id.filter(|p| ids.contains(p));
                under.entry(parent).or_default().push(link);
            }
            let page = strip_language(requested, &known).0;
            let active = |path: &str| {
                let (path, own) = strip_language(strip_query(path), &known);
                own.is_none_or(|l| l == language) && is_active(path, page)
            };
            trees.insert(menu.clone(), level(&under, None, &active, 0));
        }
        (followed, trees)
    }

    fn level(
        under: &HashMap<Option<Uuid>, Vec<&MenuLink>>,
        parent: Option<Uuid>,
        active: &dyn Fn(&str) -> bool,
        depth: usize,
    ) -> Vec<MenuTreeLink> {
        if depth > 16 {
            return Vec::new();
        }
        under
            .get(&parent)
            .into_iter()
            .flatten()
            .map(|link| MenuTreeLink {
                title: link.title.clone(),
                path: link.path.clone(),
                active: active(&link.path),
                children: level(under, Some(link.id), active, depth + 1),
            })
            .collect()
    }
}

/// The Live links of `tenant` in the order the release before the move read
/// them in, links of one weight and title by their id.
async fn read_before(pool: &PgPool, tenant: Uuid) -> Vec<MenuLink> {
    sqlx::query_as(
        "SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, \
                created, changed FROM menu_link WHERE stage_id = $1 AND tenant_id = $2 \
         ORDER BY menu_name, weight, title, id",
    )
    .bind(LIVE)
    .bind(tenant)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn state_on(db: &ScratchDb, plugins: &tempfile::TempDir) -> AppState {
    trovato_kernel::tls::install_crypto_provider();
    let mut config = Config::from_env().expect("load the config");
    config.database_url = db.url();
    config.plugins_dirs = vec![plugins.path().to_path_buf()];
    config.templates_dirs = vec![common::project_root().join("templates")];
    config.runtime.static_dirs = vec![common::project_root().join("static")];
    let state = Box::pin(AppState::new(&config))
        .await
        .expect("start on the moved database");
    state.set_plugin_enabled("trovato_content_translation", true);
    // A page that only somebody signed in opens.
    let closed: trovato_kernel::gather::GatherQuery = serde_json::from_value(json!({
        "query_id": "bg15u_members", "label": "Members",
        "definition": {
            "base_table": "item", "item_type": "page", "filters": [], "sorts": [],
            "stage_aware": true,
            "access": { "permission": "see the members" },
        },
        "display": {
            "format": "table", "items_per_page": 20, "canonical_url": "/members",
        },
        "plugin": "core",
    }))
    .unwrap();
    state.gather().register_query(closed).await.unwrap();
    state
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == NETWORK,
    }
}

fn visitor() -> UserContext {
    let mut user = UserContext::anonymous();
    user.permissions.push("access content".to_string());
    user
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// The kinds of people the menus are drawn for.
fn viewers() -> [(&'static str, UserContext); 3] {
    let member = UserContext::authenticated(
        Uuid::now_v7(),
        vec!["access content".into(), "see the members".into()],
    );
    [
        ("a visitor", visitor()),
        ("a member", member),
        ("an administrator", admin()),
    ]
}

/// The menus of `tenant` drawn from `rows` as the release before the move drew
/// them are the ones this release draws, for everybody and in both languages.
async fn assert_draws_the_same(state: &AppState, tenant: Uuid, rows: &[MenuLink]) {
    for language in ["en", "it"] {
        for (who, viewer) in viewers() {
            for requested in ["/about", "/members"] {
                let context = format!("{who}, {language}, {requested}");
                let requested = if language == "it" {
                    format!("/it{requested}")
                } else {
                    requested.to_string()
                };
                let (was, is) = tenant_scope::scope(scope_of(tenant), async {
                    clear_local_config_menus();
                    let was = before::drawn(state, rows, &viewer, language, &requested).await;
                    let is = site_menus(state, &viewer, language, &requested).await;
                    (was, is)
                })
                .await;
                let (followed, trees) = was;
                assert_eq!(is.menus_by_name, trees, "{context}");
                for (name, flat) in [("main", &is.main_menu), ("footer", &is.footer_menu)] {
                    let was: Vec<&MenuLink> =
                        followed.iter().filter(|l| l.menu_name == name).collect();
                    assert_eq!(json!(flat), json!(was), "{context}: {name}");
                }
                assert_eq!(
                    is.main_menu_owned,
                    rows.iter().any(|l| l.menu_name == "main"),
                    "{context}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// A site's links
// ---------------------------------------------------------------------------

/// A site with every kind of link the release before the move could store.
struct Links {
    tenant: Uuid,
    about: Uuid,
    plain: Uuid,
    shared: Uuid,
    rows: Vec<Row>,
}

impl Links {
    fn titled(&self, title: &str) -> &Row {
        let found = self.rows.iter().find(|row| row.link.title == title);
        found.unwrap_or_else(|| panic!("no link {title}"))
    }
}

/// Store the pages and the links of `tenant`, `elsewhere` being another site.
async fn links_of(pool: &PgPool, tenant: Uuid, elsewhere: Uuid) -> Links {
    let about = page(pool, tenant, LIVE, "About us", Some("Chi siamo")).await;
    let plain = page(pool, tenant, LIVE, "Plain", None).await;
    let moved = page(pool, tenant, LIVE, "Moved", Some("Spostato")).await;
    let english = page(pool, tenant, LIVE, "Shared", None).await;
    let italian = page(pool, tenant, LIVE, "Condiviso", Some("Condivisa")).await;
    let foreign = page(pool, elsewhere, LIVE, "Foreign", None).await;
    address(pool, tenant, about, "/about", "en", 10).await;
    address(pool, tenant, about, "/about", "it", 10).await;
    // Two addresses: the newer is the page's own.
    address(pool, tenant, moved, "/old", "en", 10).await;
    address(pool, tenant, moved, "/new", "en", 20).await;
    // One address of two pages: the default language's wins, though older.
    address(pool, tenant, italian, "/shared", "it", 30).await;
    address(pool, tenant, english, "/shared", "en", 10).await;
    address(
        pool,
        elsewhere,
        foreign,
        &format!("/foreign-{tenant}"),
        "en",
        10,
    )
    .await;

    let mut rows = Vec::new();
    macro_rules! store {
        ($row:expr) => {{
            let row: Row = $row.of(tenant).store(pool).await;
            rows.push(row.clone());
            row
        }};
    }
    let top = store!(link("main", "/about", "About us").weighing(5));
    let second = store!(link("main", &format!("/item/{plain}"), "Second").under(&top));
    store!(link("main", "https://example.org/x?a=1#b", "Third").under(&second));
    store!(link("main", &format!("/item/{about}"), "About by id").weighing(5));
    store!(link("main", "/about?from=menu", "With a query").weighing(6));
    store!(link("main", "/about#team", "With a fragment").weighing(6));
    store!(link("main", "/old", "Moved").weighing(7));
    store!(link("main", "/new", "New address").weighing(7));
    store!(link("main", "/shared", "Shared").weighing(8));
    store!(link("main", "#top", "Fragment alone").weighing(9));
    store!(link("main", "mailto:a@example.org", "Mail").weighing(9));
    store!(link("main", "/with a space", "Spaced").weighing(9));
    store!(link("main", "", "Empty").weighing(9));
    store!(link("main", "/", "Home").weighing(-10));
    store!(link("main", &format!("/item/{}", Uuid::now_v7()), "No such page").weighing(10));
    store!(link("main", &format!("/item/{foreign}"), "Another site's page").weighing(10));
    store!(
        link(
            "main",
            &format!("/foreign-{tenant}"),
            "Another site's address"
        )
        .weighing(10)
    );
    store!(
        link(
            "main",
            &format!("/item/{}", about.to_string().to_uppercase()),
            "Written in capitals"
        )
        .weighing(10)
    );
    let hidden = store!(link("main", "/hidden", "Hidden").hidden().weighing(11));
    store!(link("main", "/about/team", "Under the hidden one").under(&hidden));
    let closed = store!(link("main", "/members", "Members").weighing(12));
    store!(link("main", "/members/new", "Under the members").under(&closed));
    store!(
        link("main", "/plugin", "A plugin's")
            .with(|l| l.plugin = "trovato_blog".into())
            .weighing(13)
    );
    // Under links of another menu, which hide what is under them all the same.
    store!(link("footer", "/about", "Under main").under(&top));
    store!(link("footer", "/imprint", "Under main's hidden").under(&hidden));
    let far = store!(link("footer", "/far", "Under main's members").under(&closed));
    store!(link("footer", "/further", "Further down").under(&far));
    store!(link("side_menu", "/side", "Aside"));
    Links {
        tenant,
        about,
        plain,
        shared: english,
        rows,
    }
}

/// What `row` is to be stored as: its `link` value and the path kept beside it.
fn leads_to(links: &Links, row: &Row) -> (Value, Option<String>) {
    let path = &row.link.path;
    let target = match row.link.title.as_str() {
        "About us" | "About by id" | "Under main" => Some(links.about),
        "Second" => Some(links.plain),
        "Shared" => Some(links.shared),
        _ => None,
    };
    match target {
        Some(id) => (json!({ "target_item": id }), Some(path.clone())),
        None => (json!({ "uri": path }), None),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Every link of every site is an item under its own id, on its stage, with
/// everything it had, one version, and the references of its two fields.
#[tokio::test(flavor = "multi_thread")]
async fn every_link_keeps_all_it_had() {
    let db = before_the_move("bg15u_keep").await;
    let pool = db.pool();
    let hosted = site(pool, "hosted").await;
    let mut sites = vec![
        links_of(pool, NETWORK, hosted).await,
        links_of(pool, hosted, NETWORK).await,
    ];
    let open = stage(pool, "Draft").await;
    let staged_page = page(pool, NETWORK, open, "Coming", None).await;
    let on_live = sites[0].titled("Second").clone();
    for row in [
        link("main", "/about", "Staged"),
        link("main", &format!("/item/{staged_page}"), "Staged page").under(&on_live),
    ] {
        let row = row.with(|l| l.stage_id = open).store(pool).await;
        sites[0].rows.push(row);
    }

    upgrade(pool).await;

    for links in &sites {
        for row in &links.rows {
            let item = moved(pool, row.link.id).await;
            let (mut leads, mut written) = leads_to(links, row);
            match row.link.title.as_str() {
                "Staged" => {
                    leads = json!({ "target_item": links.about });
                    written = Some("/about".into());
                }
                "Staged page" => {
                    leads = json!({ "target_item": staged_page });
                    written = Some(row.link.path.clone());
                }
                "Moved" | "New address" => {
                    // Both addresses of one page.
                    leads = json!({ "target_item": item.fields["link"]["target_item"] });
                    written = Some(row.link.path.clone());
                }
                _ => {}
            }
            let mut fields = json!({ "link": leads, "weight": row.link.weight });
            if let Some(written) = written {
                fields["_path"] = json!(written);
            }
            if row.link.plugin != "core" {
                fields["_plugin"] = json!(row.link.plugin);
            }
            if let Some(parent) = row.link.parent_id {
                let same = links
                    .rows
                    .iter()
                    .any(|p| p.link.id == parent && p.link.menu_name == row.link.menu_name);
                fields[if same { "parent" } else { "_under" }] = json!(parent);
            }
            assert_eq!(
                item,
                Moved {
                    item_type: "menu_link".into(),
                    tenant_id: links.tenant,
                    menu_name: Some(row.link.menu_name.clone()),
                    title: row.link.title.clone(),
                    status: i16::from(!row.link.hidden),
                    stage_id: row.link.stage_id,
                    created: row.link.created,
                    changed: row.link.changed,
                    author_id: Uuid::nil(),
                    language: "en".into(),
                    fields,
                    revisions: 1,
                },
                "{}",
                row.link.title
            );
        }
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 7")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(
        count,
        i64::try_from(sites[0].rows.len() + sites[1].rows.len()).unwrap()
    );

    // The references are what the kernel itself would write.
    let read = "SELECT r.source_id, r.field, r.target_id, r.stage_id, r.source_live_published, \
                       r.tenant_id, r.public_use \
                FROM item_reference r JOIN item i ON i.id = r.source_id AND i.kind = 7 \
                ORDER BY 1, 2, 3";
    type Reference = (Uuid, String, Uuid, Uuid, bool, Uuid, bool);
    let by_the_move: Vec<Reference> = sqlx::query_as(read).fetch_all(pool).await.unwrap();
    assert!(by_the_move.len() > 20, "{by_the_move:?}");
    for links in &sites {
        trovato_kernel::content::references::rebuild(pool, links.tenant)
            .await
            .unwrap();
    }
    let rebuilt: Vec<Reference> = sqlx::query_as(read).fetch_all(pool).await.unwrap();
    assert_eq!(by_the_move, rebuilt);
}

/// Every menu draws what it drew: its links in their order, their texts, their
/// addresses and which are open, for a visitor, a member and an administrator,
/// on two sites and in two languages.
#[tokio::test(flavor = "multi_thread")]
async fn every_menu_draws_the_same_after_the_move() {
    let db = before_the_move("bg15u_draw").await;
    let pool = db.pool();
    let hosted = site(pool, "hosted").await;
    let sites = [
        links_of(pool, NETWORK, hosted).await,
        links_of(pool, hosted, NETWORK).await,
    ];
    // Under a link of another site, which was not among those read.
    link("side_menu", "/lost", "Under another site's")
        .under(sites[0].titled("Hidden"))
        .of(hosted)
        .store(pool)
        .await;
    // A loop drew none of its links, nor what is under it.
    let (a, b, c) = (
        link("loop", "/a", "A").store(pool).await,
        link("loop", "/b", "B").store(pool).await,
        link("loop", "/c", "C").store(pool).await,
    );
    let below = link("loop", "/below", "Below").under(&b).store(pool).await;
    link("side_menu", "/beside", "Beside")
        .under(&below)
        .store(pool)
        .await;
    hang(pool, &[(&a, &b), (&b, &c), (&c, &a)]).await;
    // Seventeen levels of eighteen were drawn.
    let mut above: Option<Row> = None;
    for level in 1..=18 {
        let mut row = link(
            "abyss",
            &format!("/level/{level}"),
            &format!("Level {level}"),
        );
        if let Some(above) = &above {
            row = row.under(above);
        }
        above = Some(row.store(pool).await);
    }
    let mut rows = Vec::new();
    for links in &sites {
        rows.push((links.tenant, read_before(pool, links.tenant).await));
    }

    upgrade(pool).await;

    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    for (tenant, rows) in &rows {
        assert_draws_the_same(&state, *tenant, rows).await;
    }
    // The comparison is of menus that draw something else to each of them.
    let titles = |viewer: UserContext| {
        let state = &state;
        async move {
            tenant_scope::scope(scope_of(NETWORK), async {
                site_menus(state, &viewer, "en", "/").await.main_menu.len()
            })
            .await
        }
    };
    assert!(titles(visitor()).await < titles(admin()).await);
}

/// What is not carried over as it stood is said, naming the link: a parent in
/// another menu or on another site, a loop, and a menu that is too deep.
#[tokio::test(flavor = "multi_thread")]
async fn odd_rows_are_kept_and_said() {
    let db = before_the_move("bg15u_odd").await;
    let pool = db.pool();
    let hosted = site(pool, "hosted").await;
    let top = link("main", "/top", "Top").store(pool).await;
    let other_menu = link("footer", "/f", "In the footer")
        .under(&top)
        .store(pool)
        .await;
    let other_site = link("main", "/s", "On a site")
        .of(hosted)
        .under(&top)
        .store(pool)
        .await;
    let mut ring = Vec::new();
    for n in 0..3 {
        ring.push(
            link("loop", &format!("/{n}"), &format!("Ring {n}"))
                .store(pool)
                .await,
        );
    }
    hang(
        pool,
        &[
            (&ring[0], &ring[1]),
            (&ring[1], &ring[2]),
            (&ring[2], &ring[0]),
        ],
    )
    .await;
    for (menu, levels) in [("deep", 12), ("chasm", 18), ("shallow", 3)] {
        let mut above: Option<Row> = None;
        for level in 1..=levels {
            let mut row = link(
                menu,
                &format!("/{menu}/{level}"),
                &format!("{menu} {level}"),
            );
            if let Some(above) = &above {
                row = row.under(above);
            }
            above = Some(row.store(pool).await);
        }
    }
    // Made by `trovato generate`: on no page before, and on none after.
    let unseen = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                           tenant_id, item_group_id, menu_name) \
         VALUES ($1, 'menu_link', 'Never drawn', $2, 1, 7, 7, '{\"link\": {\"uri\": \"/x\"}}', \
                 $3, $1, 'main')",
    )
    .bind(unseen)
    .bind(Uuid::nil())
    .bind(NETWORK)
    .execute(pool)
    .await
    .unwrap();

    upgrade(pool).await;

    assert_said(&other_menu, "main");
    let kept = moved(pool, other_menu.link.id).await.fields;
    assert_eq!(kept["_under"], json!(top.link.id));
    assert_eq!(kept.get("parent"), None);
    assert_said(&other_site, "another site");
    let kept = moved(pool, other_site.link.id).await.fields;
    assert_eq!((kept.get("_under"), kept.get("parent")), (None, None));

    // Cut at the greatest id, which is kept and not shown.
    assert_said(&ring[2], "loop");
    for (n, parent) in [(0, Some(1)), (1, Some(2)), (2, None)] {
        let item = moved(pool, ring[n].link.id).await;
        let wanted = parent.map(|p: usize| json!(ring[p].link.id));
        assert_eq!(item.fields.get("parent").cloned(), wanted, "{n}");
        assert_eq!(item.status, i16::from(n != 2), "{n}");
    }

    for (menu, depth) in [("deep", 12), ("chasm", 16), ("shallow", 9), ("main", 9)] {
        let kept: i32 =
            sqlx::query_scalar("SELECT max_depth FROM menu WHERE tenant_id = $1 AND name = $2")
                .bind(NETWORK)
                .bind(menu)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(kept, depth, "{menu}");
    }
    assert_eq!(said("menu chasm").len(), 1);
    assert_eq!(said("menu shallow").len(), 0);

    assert_eq!(moved(pool, unseen).await.status, 0);
    assert_eq!(said(&unseen.to_string()).len(), 1);
}

/// An item that has a link's id already stops the upgrade before it changes
/// anything, naming the link.
#[tokio::test(flavor = "multi_thread")]
async fn an_id_that_is_taken_stops_the_upgrade() {
    let db = before_the_move("bg15u_taken").await;
    let pool = db.pool();
    let taken = link("main", "/taken", "Taken").store(pool).await;
    let fine = link("main", "/fine", "Fine").store(pool).await;
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                           tenant_id, item_group_id) \
         VALUES ($1, 'page', 'A page', $2, 1, 5, 5, '{}', $3, $1)",
    )
    .bind(taken.link.id)
    .bind(Uuid::nil())
    .bind(NETWORK)
    .execute(pool)
    .await
    .unwrap();

    let refusal = refused(pool).await;
    assert!(refusal.contains(&taken.link.id.to_string()), "{refusal}");
    assert!(!refusal.contains(&fine.link.id.to_string()), "{refusal}");

    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(taken.link.id)
        .execute(pool)
        .await
        .unwrap();
    upgrade(pool).await;
    assert_eq!(moved(pool, taken.link.id).await.title, "Taken");
}

/// An upgrade that stops half way goes on where it stopped: what was moved is
/// not moved twice, and every link arrives.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_move_goes_on_where_it_stopped() {
    const LINKS: i64 = 10_050;
    let db = before_the_move("bg15u_batches").await;
    let pool = db.pool();
    sqlx::query(
        "INSERT INTO menu_link (id, menu_name, path, title, parent_id, weight, stage_id, \
                                created, changed, tenant_id) \
         SELECT ('00000000-0000-7000-8000-' || lpad(to_hex(n), 12, '0'))::uuid, 'many', \
                '/many/' || n, 'Many ' || n, \
                CASE WHEN n % 100 <> 0 THEN ('00000000-0000-7000-8000-' || \
                     lpad(to_hex(n - n % 100), 12, '0'))::uuid END, n, $2, n, n, $3 \
         FROM generate_series(100, $1) n ORDER BY n % 100 <> 0",
    )
    .bind(LINKS + 99)
    .bind(LIVE)
    .bind(NETWORK)
    .execute(pool)
    .await
    .unwrap();
    let all = rows(pool).await;
    // Something stops the second batch: its last link's item cannot be stored.
    let last = all.last().unwrap()["title"].as_str().unwrap().to_string();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION bg15u_stop() RETURNS TRIGGER LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'stopped here'; END $$; \
         CREATE TRIGGER bg15u_stop BEFORE INSERT ON item \
             FOR EACH ROW WHEN (NEW.title = '{last}') EXECUTE FUNCTION bg15u_stop();"
    )))
    .execute(pool)
    .await
    .unwrap();

    let stopped = trovato_kernel::db::run_migrations(pool).await;
    let stopped = format!("{:#}", stopped.expect_err("the upgrade went on"));
    assert!(stopped.contains("stopped here"), "{stopped}");
    let moved_links = "SELECT count(*) FROM item WHERE kind = 7";
    let first: i64 = sqlx::query_scalar(moved_links)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(first, 10_000, "the first batch is kept");
    // The rows are still there, and nobody writes behind the move.
    assert_eq!(rows(pool).await, all);
    let refused = sqlx::query("UPDATE menu_link SET weight = 1 WHERE path = '/many/200'")
        .execute(pool)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("menu links are items"), "{refused}");

    sqlx::raw_sql("DROP TRIGGER bg15u_stop ON item; DROP FUNCTION bg15u_stop()")
        .execute(pool)
        .await
        .unwrap();
    upgrade(pool).await;
    let arrived: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT i.id, (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id) FROM item i \
         WHERE i.kind = 7 ORDER BY i.id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let wanted: Vec<(Uuid, i64)> = all
        .iter()
        .map(|row| (row["id"].as_str().unwrap().parse().unwrap(), 1))
        .collect();
    assert_eq!(arrived, wanted);
}

/// An upgrade that ends in the move's last file, as when its server is stopped, needs
/// nobody's help: the next start does that file again.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_ends_in_the_last_file_is_done_again_by_the_next() {
    let db = before_the_move("bg15u_last_file").await;
    let pool = db.pool();
    link("main", "/here", "Here").store(pool).await;
    let last = move_versions().last().copied();
    migrations_before(last).await.run(pool).await.unwrap();

    // Somebody writes an item, which the file waits for.
    let mut writer = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    sqlx::query("UPDATE item SET changed = changed")
        .execute(&mut *writer)
        .await
        .unwrap();
    let upgrading = pool.clone();
    let start = tokio::spawn(async move { trovato_kernel::db::run_migrations(&upgrading).await });
    // As the login itself: the tables' owner, which it acts as, may end nothing.
    let mut login = pool.acquire().await.unwrap().detach();
    sqlx::query("SET ROLE NONE")
        .execute(&mut login)
        .await
        .unwrap();
    let ended = async {
        loop {
            let ended: Option<bool> = sqlx::query_scalar(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                 WHERE backend_type = 'client backend' AND $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
            )
            .bind(pid)
            .fetch_optional(&mut login)
            .await
            .unwrap();
            if ended == Some(true) {
                break;
            }
            assert!(!start.is_finished(), "the last file waited for nobody");
            tokio::task::yield_now().await;
        }
    };
    ended.await;
    let stopped = start.await.expect("the start ends");
    assert!(stopped.is_err(), "the start was stopped");
    writer.rollback().await.unwrap();

    upgrade(pool).await;
    let invalid: Vec<String> =
        sqlx::query_scalar("SELECT indexrelid::regclass::text FROM pg_index WHERE NOT indisvalid")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(invalid, Vec::<String>::new());
}

/// The last file drops the table only when every link of every site has
/// arrived as it was, and names the site and a link when one has not.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_did_not_arrive_keeps_the_table() {
    let db = before_the_move("bg15u_check").await;
    let pool = db.pool();
    let hosted = site(pool, "hosted").await;
    link("main", "/here", "Here").store(pool).await;
    let lost = link("main", "/there", "There").of(hosted).store(pool).await;
    let versions = move_versions();
    migrations_before(versions.last().copied())
        .await
        .run(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE item SET title = 'Not as it was' WHERE id = $1")
        .bind(lost.link.id)
        .execute(pool)
        .await
        .unwrap();
    let refusal = trovato_kernel::db::run_migrations(pool).await;
    let refusal = format!("{:#}", refusal.expect_err("the upgrade went on"));
    for part in ["hosted", &lost.link.id.to_string()] {
        assert!(refusal.contains(part), "no {part} in {refusal}");
    }
    assert!(has_table(pool).await);

    sqlx::query("UPDATE item SET title = 'There' WHERE id = $1")
        .bind(lost.link.id)
        .execute(pool)
        .await
        .unwrap();
    upgrade(pool).await;
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

fn write(dir: &Path, name: &str, content: &Value) {
    std::fs::write(
        dir.join(name),
        serde_json::to_string_pretty(content).unwrap(),
    )
    .unwrap();
}

/// Every `menu_link.*.yml` of `dir`, read.
fn link_files(dir: &Path) -> BTreeMap<String, Value> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_name().to_string_lossy().starts_with("menu_link."))
        .map(|e| {
            let text = std::fs::read_to_string(e.path()).unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                serde_yml::from_str(&text).unwrap(),
            )
        })
        .collect()
}

/// The files the release before the move wrote of `rows`: the links, each as
/// its row read, and the menus as they were.
async fn old_files(pool: &PgPool, rows: &[Row]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for row in rows {
        write(
            dir.path(),
            &format!("menu_link.{}.yml", row.link.id),
            &json!(row.link),
        );
    }
    let menus: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('name', name, 'label', label, 'description', description, \
                'max_depth', max_depth) FROM menu WHERE tenant_id = $1",
    )
    .bind(NETWORK)
    .fetch_all(pool)
    .await
    .unwrap();
    for menu in menus {
        let name = menu["name"].as_str().unwrap().to_string();
        write(dir.path(), &format!("menu.{name}.yml"), &menu);
    }
    dir
}

async fn import(pool: &PgPool, dir: &Path) -> ConfigOpResult {
    let storage = DirectConfigStorage::new(pool.clone());
    Box::pin(import_config(&storage, pool, dir, false))
        .await
        .unwrap_or_else(|e| panic!("{e:#}"))
}

/// The fields, menu and status of the links `rows` name.
async fn made(pool: &PgPool, rows: &[Row]) -> Vec<Moved> {
    let mut all = Vec::new();
    for row in rows {
        all.push(moved(pool, row.link.id).await);
    }
    all
}

/// A set exported before the move imports after it into what the move itself
/// made of the same links, and says of a link what the move said; an export
/// after the move writes the files the release before it wrote.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_set_imports_into_what_the_move_made() {
    let db = before_the_move("bg15u_files").await;
    let pool = db.pool();
    let hosted = site(pool, "hosted").await;
    let mut links = links_of(pool, NETWORK, hosted).await;
    let mut above: Option<Row> = None;
    for level in 1..=12 {
        let mut row = link("deep", &format!("/deep/{level}"), &format!("Deep {level}"));
        if let Some(above) = &above {
            row = row.under(above);
        }
        let row = row.store(pool).await;
        above = Some(row.clone());
        links.rows.push(row);
    }
    let every = old_files(pool, &links.rows).await;
    // An import never took an address its rule refuses, in a set of the release
    // before the move either: those links are not in it.
    links
        .rows
        .retain(|row| trovato_kernel::menu::link_path::validate(&row.link.path).is_ok());
    let old = old_files(pool, &links.rows).await;
    let pages: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(i) - 'current_revision_id' FROM item i WHERE i.kind = 0",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let addresses: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(a) FROM url_alias a")
        .fetch_all(pool)
        .await
        .unwrap();

    upgrade(pool).await;
    let by_the_move = made(pool, &links.rows).await;

    // Into its own site: every link stays as the move made it, and the menu
    // keeps the levels its links need.
    let depth = "SELECT max_depth FROM menu WHERE tenant_id = $1 AND name = 'deep'";
    let own = import(pool, old.path()).await;
    let same = |moved: Vec<Moved>| -> Vec<Moved> {
        // How often a link was saved is no part of it.
        moved
            .into_iter()
            .map(|m| Moved { revisions: 0, ..m })
            .collect()
    };
    assert_eq!(
        same(made(pool, &links.rows).await),
        same(by_the_move.clone())
    );
    let kept: i32 = sqlx::query_scalar(depth)
        .bind(NETWORK)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(kept, 12);
    assert!(own.warnings.iter().any(|w| w.contains("deep")), "{own:?}");

    // Into a site with the same pages and none of the links.
    let other = common::migrated_db::migrated_scratch_db("bg15u_files_in").await;
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'hosted', 'hosted')")
        .bind(hosted)
        .execute(other.pool())
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO language (id, label, weight, is_default, direction) \
         VALUES ('it', 'Italiano', 1, FALSE, 'ltr') ON CONFLICT DO NOTHING",
    )
    .execute(other.pool())
    .await
    .unwrap();
    for (sql, all) in [
        (
            "INSERT INTO item SELECT r.* FROM jsonb_array_elements($1) one, \
             jsonb_populate_record(NULL::item, one) r",
            pages,
        ),
        (
            "INSERT INTO url_alias SELECT r.* FROM jsonb_array_elements($1) one, \
             jsonb_populate_record(NULL::url_alias, one) r ON CONFLICT DO NOTHING",
            addresses,
        ),
    ] {
        sqlx::query(sql)
            .bind(Value::Array(all))
            .execute(other.pool())
            .await
            .unwrap();
    }
    let first = import(other.pool(), old.path()).await;
    assert_eq!(
        first.counts.get("menu_link"),
        Some(&links.rows.len()),
        "{first:?}"
    );
    assert_eq!(made(other.pool(), &links.rows).await, by_the_move);
    let kept: i32 = sqlx::query_scalar(depth)
        .bind(NETWORK)
        .fetch_one(other.pool())
        .await
        .unwrap();
    assert_eq!(kept, 12);
    for row in &links.rows {
        let id = row.link.id.to_string();
        assert_eq!(
            first.warnings.iter().any(|w| w.contains(&id)),
            !said(&id).is_empty(),
            "{}: {:#?}",
            row.link.title,
            first.warnings
        );
    }

    // The files are the ones there were.
    let out = tempfile::tempdir().unwrap();
    let storage = DirectConfigStorage::new(pool.clone());
    export_config(&storage, pool, out.path(), false)
        .await
        .unwrap();
    assert_eq!(link_files(out.path()), link_files(every.path()));
    for row in &links.rows {
        // Written as a link and not once more as an item.
        assert!(
            !out.path()
                .join(format!("item.{}.yml", row.link.id))
                .exists()
        );
    }
}

/// An import takes a menu past the number of links a screen would stop at, with a
/// warning, and one of them can be changed afterwards. All but the last few are
/// there already: storing ten thousand from files says no more and takes minutes.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_takes_a_menu_of_more_links_than_a_screen_does() {
    const LINKS: usize = 10_003;
    const STORED: usize = 9_999;
    let db = common::migrated_db::migrated_scratch_db("bg15u_many").await;
    let pool = db.pool();
    let rows: Vec<Row> = (0..LINKS)
        .map(|n| link("many", &format!("/many/{n}"), &format!("Many {n}")))
        .collect();
    let stored: Vec<_> = rows[..STORED]
        .iter()
        .map(|row| common::menu_links::Link {
            id: row.link.id,
            ..common::menu_links::Link::new(row.tenant, "many", &row.link.path, &row.link.title)
        })
        .collect();
    common::menu_links::put(pool, &stored).await;
    let dir = tempfile::tempdir().unwrap();
    for row in &rows[STORED..] {
        let name = format!("menu_link.{}.yml", row.link.id);
        write(dir.path(), &name, &json!(row.link));
    }
    let done = import(pool, dir.path()).await;
    assert_eq!(done.counts.get("menu_link"), Some(&(LINKS - STORED)));
    assert!(
        done.warnings
            .iter()
            .any(|w| w.contains("many") && w.contains("10003")),
        "{:?}",
        done.warnings
    );

    let one = MenuLink::update(
        pool,
        rows[7].link.id,
        UpdateMenuLink {
            menu_name: None,
            path: None,
            title: Some("Changed".into()),
            parent_id: Some(Some(rows[8].link.id)),
            weight: Some(3),
            hidden: None,
            plugin: None,
            stage_id: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!((one.title.as_str(), one.weight), ("Changed", 3));
    assert_eq!(one.parent_id, Some(rows[8].link.id));
}

// ---------------------------------------------------------------------------
// Stages
// ---------------------------------------------------------------------------

/// The version of a row of `menu_link` as the release before the move kept it
/// in a publish record.
async fn old_version(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT md5((to_jsonb(t) - 'stage_id' - 'changed' - 'created')::text) \
         FROM menu_link t WHERE t.id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A publish record as that release wrote one, holding `undo`.
async fn old_publish(pool: &PgPool, undo: Value) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO stage_publish (id, stage_id, stage_label, started, finished, fingerprint, \
                                    resolution, plan, counts, items, undo) \
         VALUES ($1, $2, 'Draft', 100, 100, '', '{}', '{}', \
                 $4, '[]', $3)",
    )
    .bind(id)
    .bind(Uuid::now_v7())
    .bind(undo)
    .bind(json!({
        "items_published": 0, "items_deleted": 1, "dependents_published": 1, "conflicts": 0,
        "skipped": 0,
    }))
    .execute(pool)
    .await
    .unwrap();
    id
}

/// Undo `publish` whole, nothing being in its way.
async fn undo(state: &AppState, publish: Uuid) {
    let (_, review) = state.stage().prepare_undo(publish, &admin()).await.unwrap();
    assert_eq!(json!(review)["conflicts"], json!([]), "{:#}", json!(review));
    let outcome = state
        .stage()
        .undo(
            publish,
            &admin(),
            &resolution_from(&[], false),
            &review.fingerprint,
        )
        .await
        .unwrap();
    assert!(outcome.publish_id.is_some());
}

/// A publish made before the move is undone after it: a link it brought goes, a
/// link it deleted comes back as it was with its own id, one that went with its
/// page comes back with it, and a link untouched since is no conflict.
#[tokio::test(flavor = "multi_thread")]
async fn a_publish_from_before_the_move_is_undone_after_it() {
    let db = before_the_move("bg15u_undo").await;
    let pool = db.pool();
    let about = page(pool, NETWORK, LIVE, "About us", None).await;
    address(pool, NETWORK, about, "/about", "en", 10).await;
    let parent = link("main", "/parent", "Parent").store(pool).await;
    // Brought by the publish.
    let brought = link("main", "/about", "Brought").store(pool).await;
    // Deleted by it, under a link that is there still, and written the way no
    // form takes any more.
    let deleted = link("main", "#old", "Deleted")
        .under(&parent)
        .with(|l| l.plugin = "trovato_blog".into())
        .hidden()
        .weighing(4)
        .store(pool)
        .await;
    // Under that one, and named by the record before it.
    let below = link("main", "/below", "Below")
        .under(&deleted)
        .store(pool)
        .await;
    // Gone with its page.
    let gone = page(pool, NETWORK, LIVE, "Gone", None).await;
    address(pool, NETWORK, gone, "/gone", "en", 10).await;
    let with_page = link("main", "/gone", "To the gone page")
        .under(&parent)
        .store(pool)
        .await;
    // By a name its menu no longer has.
    let account = link("account", "/account", "Account").store(pool).await;
    let old_row = |id: Uuid| async move {
        sqlx::query_scalar::<_, Value>("SELECT to_jsonb(t) FROM menu_link t WHERE t.id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let deleted_row = old_row(deleted.link.id).await;
    let mut account_row = old_row(account.link.id).await;
    account_row["menu_name"] = json!("user");
    let below_row = old_row(below.link.id).await;
    let with_page_row = old_row(with_page.link.id).await;
    let one = |sql: &'static str| async move {
        sqlx::query_scalar::<_, Value>(sql)
            .bind(gone)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let page_row = one("SELECT to_jsonb(t) FROM item t WHERE t.id = $1").await;
    let revision = one("SELECT to_jsonb(t) FROM item_revision t WHERE t.item_id = $1").await;
    let alias = one("SELECT to_jsonb(t) FROM url_alias t WHERE t.source = '/item/' || $1").await;
    sqlx::query("DELETE FROM menu_link WHERE id = ANY($1)")
        .bind([
            deleted.link.id,
            account.link.id,
            below.link.id,
            with_page.link.id,
        ])
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM url_alias WHERE alias = '/gone'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(gone)
        .execute(pool)
        .await
        .unwrap();
    let publish = old_publish(
        pool,
        json!([
            {
                "kind": "deletions", "key": format!("deletion:menu_link:{}", below.link.id),
                "before": {
                    "change": "deleted", "entity": "menu_link", "title": "Below",
                    "row": below_row,
                },
            },
            {
                "kind": "deletions", "key": format!("deletion:item:{gone}"),
                "before": {
                    "change": "deleted", "entity": "item", "title": "Gone", "row": page_row,
                    "revisions": [revision], "published": [], "translation_items": [],
                    "aliases": [alias], "menu_links": [with_page_row], "referenced_by": [],
                },
            },
            {
                "kind": "menu_links", "key": format!("menu_link:{}", brought.link.id),
                "before": {
                    "change": "new", "id": brought.link.id, "title": "Brought",
                    "version": old_version(pool, brought.link.id).await,
                },
            },
            {
                "kind": "deletions", "key": format!("deletion:menu_link:{}", deleted.link.id),
                "before": {
                    "change": "deleted", "entity": "menu_link", "title": "Deleted",
                    "row": deleted_row,
                },
            },
            {
                "kind": "deletions", "key": format!("deletion:menu_link:{}", account.link.id),
                "before": {
                    "change": "deleted", "entity": "menu_link", "title": "Account",
                    "row": account_row,
                },
            },
        ]),
    )
    .await;

    upgrade(pool).await;
    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    undo(&state, publish).await;

    assert!(
        MenuLink::find_by_id(pool, brought.link.id)
            .await
            .unwrap()
            .is_none(),
        "what the publish brought goes"
    );
    for row in [&deleted, &below, &with_page] {
        let back = MenuLink::find_by_id(pool, row.link.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(json!(back), json!(row.link));
    }
    let back = MenuLink::find_by_id(pool, account.link.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(back.menu_name, "account");
}

/// A stage open at the move is published after it: its links are on Live,
/// under the links they were under, and undone they are gone again.
#[tokio::test(flavor = "multi_thread")]
async fn a_stage_open_at_the_move_is_published_after_it() {
    let db = before_the_move("bg15u_stage").await;
    let pool = db.pool();
    let open = stage(pool, "Draft").await;
    let coming = page(pool, NETWORK, open, "Coming", None).await;
    let top = link("main", "/top", "Top").store(pool).await;
    let on_open = |row: Row| row.with(|l| l.stage_id = open);
    let first = on_open(link("main", &format!("/item/{coming}"), "First").under(&top))
        .store(pool)
        .await;
    let second = on_open(link("main", "/second", "Second").under(&first))
        .store(pool)
        .await;

    upgrade(pool).await;
    let plugins = tempfile::tempdir().unwrap();
    let state = state_on(&db, &plugins).await;
    let review = state
        .stage()
        .review(open, &admin(), &resolution_from(&[], false))
        .await
        .unwrap();
    assert_eq!(review.menu_links.len(), 2, "each link is reviewed once");
    assert_eq!(review.items.len(), 1, "and no link as an item");
    let outcome = state
        .stage()
        .publish_reviewed(
            open,
            &admin(),
            &resolution_from(&[], false),
            &review.fingerprint,
        )
        .await
        .unwrap();
    for (row, parent) in [(&first, &top), (&second, &first)] {
        let live = MenuLink::find_by_id(pool, row.link.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(live.stage_id, LIVE, "{}", live.title);
        assert_eq!(live.parent_id, Some(parent.link.id), "{}", live.title);
        assert_eq!(live.path, row.link.path);
    }
    let on_the_stage: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM item WHERE stage_id = $1) \
              + (SELECT count(*) FROM item_reference WHERE stage_id = $1)",
    )
    .bind(open)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(on_the_stage, 0, "nothing of it stays behind");

    undo(&state, outcome.publish_id.unwrap()).await;
    for row in [&first, &second] {
        assert!(
            MenuLink::find_by_id(pool, row.link.id)
                .await
                .unwrap()
                .is_none()
        );
    }
}

// ---------------------------------------------------------------------------
// After the move
// ---------------------------------------------------------------------------

/// A page's link follows it: with its address given up, the link draws the one
/// the page has now; with the page deleted, the link goes and what was under it
/// moves up.
#[tokio::test(flavor = "multi_thread")]
async fn a_moved_link_goes_with_its_page() {
    let db = before_the_move("bg15u_page").await;
    let pool = db.pool();
    let about = page(pool, NETWORK, LIVE, "About us", None).await;
    address(pool, NETWORK, about, "/about", "en", 10).await;
    let top = link("main", "/top", "Top").store(pool).await;
    let to_page = link("main", "/about", "About")
        .under(&top)
        .store(pool)
        .await;
    let below = link("main", "/below", "Below")
        .under(&to_page)
        .store(pool)
        .await;
    let beside = link("footer", "/beside", "Beside")
        .under(&to_page)
        .store(pool)
        .await;
    upgrade(pool).await;

    let path = async || {
        let link = MenuLink::find_by_id(pool, to_page.link.id).await.unwrap();
        link.unwrap().path
    };
    assert_eq!(path().await, "/about");
    sqlx::query("UPDATE url_alias SET alias = '/about-us' WHERE alias = '/about'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(path().await, "/about-us");
    sqlx::query("DELETE FROM url_alias")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(path().await, format!("/item/{about}"));

    assert!(Item::delete(pool, about).await.unwrap());
    assert!(
        MenuLink::find_by_id(pool, to_page.link.id)
            .await
            .unwrap()
            .is_none()
    );
    for row in [&below, &beside] {
        let up = MenuLink::find_by_id(pool, row.link.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(up.parent_id, Some(top.link.id), "{}", up.title);
    }
}

/// A site made after the move has its first menu, whose links have the ids an
/// import recognises them by.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_site_gets_its_first_menu() {
    let db = before_the_move("bg15u_seed").await;
    let pool = db.pool();
    upgrade(pool).await;
    let new = site(pool, "new").await;
    let gave: bool = sqlx::query_scalar("SELECT seed_site_main_menu($1)")
        .bind(new)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(gave);
    let home: Uuid = sqlx::query_scalar("SELECT md5($1::text || ':main_menu:/')::uuid")
        .bind(new)
        .fetch_one(pool)
        .await
        .unwrap();
    let links = tenant_scope::scope(scope_of(new), MenuLink::find_by_stage(pool, LIVE))
        .await
        .unwrap()
        .links;
    assert!(
        links.iter().any(|l| l.id == home && l.path == "/"),
        "{links:?}"
    );
    // Outside a site's scope they are not listed with the network's.
    let unscoped = MenuLink::find_by_stage(pool, LIVE).await.unwrap().links;
    assert!(!unscoped.iter().any(|l| l.id == home));
    let storage = DirectConfigStorage::new(pool.clone());
    let exported = storage.list("menu_link", None).await.unwrap();
    assert!(!exported.iter().any(|e| e.id() == home.to_string()));
    let again: bool = sqlx::query_scalar("SELECT seed_site_main_menu($1)")
        .bind(new)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(!again);
    // And the site goes with its links.
    sqlx::query("DELETE FROM tenant WHERE id = $1")
        .bind(new)
        .execute(pool)
        .await
        .unwrap();
    let left: HashMap<String, i64> = sqlx::query_as::<_, (String, i64)>(
        "SELECT 'links', count(*) FROM item WHERE tenant_id = $1",
    )
    .bind(new)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(left["links"], 0);
}
