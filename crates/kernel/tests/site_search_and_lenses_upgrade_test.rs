#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What the upgrade to search weights and lenses of each site's own does
//! (hosted tenancy part S11, `docs/design/hosted-tenancy.md`, "What S11 built"):
//! every site finds and draws after it what it did before, and what a plugin
//! ships stays shared.
//!
//! Each test has a server and a database of its own, and its turn at the
//! process's lenses. Requires Postgres and Redis.

mod common;
// Its plugins are not used here.
#[allow(dead_code)]
#[path = "common/install.rs"]
mod install;

use std::collections::BTreeMap;
use std::path::Path;

use install::Install;
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::display::store;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::search::weights;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

/// The migration of this part, by its description.
const MIGRATION: &str = "search_weights_and_lenses_per_site";

/// The lenses of a process are one registry, and each test has its own
/// database's in it.
static LENSES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

fn text_field(name: &str) -> Value {
    json!({
        "field_name": name, "field_type": { "Text": { "max_length": null } },
        "label": name, "required": false, "cardinality": 1, "settings": {},
        "personal_data": false,
    })
}

/// The fields every type here has.
const FIELDS: [&str; 2] = ["first", "second"];

fn settings() -> Value {
    json!({ "fields": FIELDS.map(text_field) })
}

fn definitions() -> Vec<trovato_sdk::types::FieldDefinition> {
    serde_json::from_value(settings()["fields"].clone()).unwrap()
}

/// A content type as a plugin's migration seeds one: every site reads it.
async fn shipped(pool: &PgPool, name: &str, plugin: &str) {
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind) \
         VALUES ($1, $1, 'As shipped', true, 'Title', $3, $2, 'content') \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(name)
    .bind(settings())
    .bind(plugin)
    .execute(pool)
    .await
    .expect("seed a shipped type");
}

/// A lens as a plugin's migration ships one.
async fn ship_lens(pool: &PgPool, kind: &str, lens: &str, config: Value) {
    sqlx::query(
        "INSERT INTO lens_config (item_type, lens, config, changed) VALUES ($1, $2, $3, 1) \
         ON CONFLICT (item_type, lens) DO UPDATE SET config = EXCLUDED.config, \
         changed = lens_config.changed + 1",
    )
    .bind(kind)
    .bind(lens)
    .bind(config)
    .execute(pool)
    .await
    .expect("ship a lens");
}

/// A search weight as a plugin's migration ships one.
async fn ship_weight(pool: &PgPool, kind: &str, field: &str, weight: &str) {
    sqlx::query(
        "INSERT INTO search_field_config (id, bundle, field_name, weight) VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(kind)
    .bind(field)
    .bind(weight)
    .execute(pool)
    .await
    .expect("ship a weight");
}

/// The configuration of a lens that draws the title and `field`, and no other.
fn only(field: &str) -> Value {
    json!({ "fields": [{ "field": "title" }, { "field": field, "label": "hidden" }] })
}

/// The files of `dir` whose names start with `prefix` and which name `kind`.
fn files(dir: &Path, prefix: &str, kind: &str) -> BTreeMap<String, String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?.to_string();
            let text = std::fs::read_to_string(&p).unwrap();
            (name.starts_with(prefix) && text.contains(kind)).then_some((name, text))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The upgrade
// ---------------------------------------------------------------------------

/// Migrate `pool` to just before the migration of this part.
async fn migrate_to_before(pool: &PgPool) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await.unwrap();
    let first = migrator
        .migrations
        .iter()
        .find(|m| m.description.replace(' ', "_") == MIGRATION)
        .map(|m| m.version)
        .expect(MIGRATION);
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version < first)
        .cloned()
        .collect();
    migrator.run(pool).await.expect("migrate to before it");
}

/// A scratch database as the release before left it, which each test upgrades itself.
/// It is migrated once in a process and copied for every test.
async fn the_release_before(label: &str) -> trovato_test_utils::ScratchDb {
    static BEFORE: tokio::sync::OnceCell<(trovato_test_utils::ScratchRun, String)> =
        tokio::sync::OnceCell::const_new();
    let (run, template) = BEFORE
        .get_or_init(|| async {
            let run = trovato_test_utils::ScratchRun::begin_scratch_run().await;
            let db = trovato_test_utils::ScratchDb::create(&run.scratch_label("before")).await;
            migrate_to_before(db.pool()).await;
            (run, db.keep_until_exit().await)
        })
        .await;
    trovato_test_utils::ScratchDb::create_from_template(&run.scratch_label(label), template).await
}

/// A tenant row, a site without the service's roles and domain.
async fn bare_site(pool: &PgPool, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name, created) VALUES ($1, $2, $2, 1)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .expect("a site");
    id
}

async fn bare_item(pool: &PgPool, tenant: Uuid, kind: &str, first: &str, second: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, tenant_id, item_group_id, stage_id) \
         VALUES ($1, $2, 'Untitled', $3, 1, 1, 1, $4, $5, $1, $6)",
    )
    .bind(id)
    .bind(kind)
    .bind(Uuid::nil())
    .bind(json!({ "first": { "value": first }, "second": { "value": second } }))
    .bind(tenant)
    .bind(LIVE_STAGE_ID)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("an item of {kind}: {e}"));
    id
}

/// What each site's visitors get: the ids each of `words` finds in order with
/// their ranks, and a page and a listing row of its items as they are drawn.
/// Before the upgrade, when `shared` is given, every site draws what `lens_config`
/// holds, else the generated default.
async fn served(
    pool: &PgPool,
    sites: &[Uuid],
    words: &[&str],
    shared: Option<&BTreeMap<(String, String), Value>>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for site in sites {
        for word in words {
            let rows: Vec<(Uuid, f32)> = sqlx::query_as(
                "SELECT id, ts_rank(item_search_vector(id, type, title, fields, tenant_id), q) \
                 FROM item, plainto_tsquery('english', $2) q \
                 WHERE tenant_id = $1 AND search_vector @@ q ORDER BY 2 DESC, 1",
            )
            .bind(site)
            .bind(word)
            .fetch_all(pool)
            .await
            .unwrap();
            out.push(json!([site, word, rows]));
        }
        let drawn = tenant_scope::scope(scope_of(*site), async {
            ["ops", "shipped"].map(|kind| {
                ["full", "summary"].map(|lens| {
                    let resolved = store::resolve(kind, lens, &definitions());
                    let held = shared.and_then(|s| s.get(&(kind.into(), lens.into())));
                    let config = held.map_or(resolved.config, |held| {
                        serde_json::from_value(held.clone()).unwrap()
                    });
                    serde_json::to_value(&config).unwrap()
                })
            })
        })
        .await;
        out.push(json!([site, drawn]));
    }
    out
}

/// Every site finds and draws after the upgrade what it did before it, with
/// weights and lenses an operator had set, and the main site's later change
/// reaches no other. Two starts change nothing more.
#[tokio::test(flavor = "multi_thread")]
async fn the_upgrade_changes_no_sites_search_or_pages() {
    let _turn = LENSES.lock().await;
    let install = Install::on(the_release_before("upgrade").await);
    let pool = install.db.pool().clone();
    // An install in use, not a new one.
    let (one, two) = (bare_site(&pool, "one").await, bare_site(&pool, "two").await);
    let sites = [DEFAULT_TENANT_ID, one, two];
    for kind in ["ops", "shipped"] {
        shipped(&pool, kind, "trovato_probe").await;
        for site in sites {
            bare_item(&pool, site, kind, "elder", "rowan").await;
            bare_item(&pool, site, kind, "rowan", "elder").await;
        }
    }
    // The operator weighted `ops` and changed its page and its listings.
    ship_weight(&pool, "ops", "second", "B").await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM search_field_config WHERE bundle = 'ops'")
        .fetch_one(&pool)
        .await
        .unwrap();
    for lens in ["full", "summary"] {
        ship_lens(&pool, "ops", lens, only("second")).await;
    }
    sqlx::query(
        "UPDATE item SET search_vector = item_search_vector(id, type, title, fields, tenant_id)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let shared = sqlx::query_as::<_, (String, String, Value)>(
        "SELECT item_type, lens, config FROM lens_config",
    )
    .fetch_all(&pool)
    .await
    .unwrap()
    .into_iter()
    .map(|(kind, lens, config)| ((kind, lens), config))
    .collect();
    let before = served(&pool, &sites, &["elder", "rowan"], Some(&shared)).await;

    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("the upgrade");
    trovato_kernel::models::SiteConfig::mark_installed(&pool)
        .await
        .unwrap();
    for start in 0..2 {
        let state = install.start().await;
        assert_eq!(
            served(&pool, &sites, &["elder", "rowan"], None).await,
            before,
            "after start {start}"
        );
        drop(state);
    }
    // Each site has its own copy, of what the operator set and of nothing else.
    for (table, rows) in [("site_search_field_config", 3), ("site_lens_config", 6)] {
        let copies: Vec<(Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT tenant_id, item_type::text FROM {table} WHERE to_jsonb({table}) ->> 'field_name' IS DISTINCT FROM ''"
        )))
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(copies.len(), rows, "{table}: {copies:?}");
        assert!(copies.iter().all(|(_, kind)| kind == "ops"), "{copies:?}");
    }

    // The main site's files are those it exported before.
    let dir = tempfile::tempdir().unwrap();
    let storage = DirectConfigStorage::new(pool.clone());
    config_yaml::export_config(&storage, &pool, dir.path(), true)
        .await
        .expect("export");
    let weights = files(dir.path(), "search_field_config.", "ops");
    // An id that begins as a number does is quoted.
    let weights = weights
        .into_iter()
        .map(|(name, text)| (name, text.replace('\'', "")));
    assert_eq!(
        weights.collect::<Vec<_>>(),
        [(
            format!("search_field_config.{id}.yml"),
            format!("id: {id}\nbundle: ops\nfield_name: second\nweight: B\n")
        )]
    );
    assert_eq!(
        files(dir.path(), "lens.", "item_type")
            .into_keys()
            .collect::<Vec<_>>(),
        ["lens.ops.full.yml", "lens.ops.summary.yml"]
    );

    // A new site reads what is shipped: the operator's were never that.
    let new = bare_site(&pool, "new").await;
    let drawn = tenant_scope::scope(scope_of(new), async {
        store::resolve("ops", "full", &definitions()).generated
    })
    .await;
    assert!(drawn, "a new site draws the operator's lens");

    // The main site changes its own.
    let config = serde_json::from_value(only("first")).unwrap();
    store::save(&pool, "ops", "full", &config, &definitions())
        .await
        .unwrap()
        .unwrap();
    let after = served(&pool, &sites, &["elder", "rowan"], None).await;
    assert_ne!(after[2], before[2], "the main site draws its change");
    assert_eq!(after[3..], before[3..], "another site changed");
}

/// What a plugin ships is copied to nobody by the upgrade, where that can be
/// told: a later version of the plugin still reaches every site. So is one that an
/// earlier `config import` of the install's own export wrote again, its defaults
/// filled in.
#[tokio::test(flavor = "multi_thread")]
async fn the_upgrade_copies_no_shipped_lens() {
    let _turn = LENSES.lock().await;
    for rewritten in [false, true] {
        copies_no_shipped_lens(rewritten).await;
    }
}

async fn copies_no_shipped_lens(rewritten: bool) {
    let install = Install::on(the_release_before("shipped").await);
    let pool = install.db.pool().clone();
    let one = bare_site(&pool, "one").await;
    let plugins = common::project_root().join("plugins");
    for (kind, plugin, file) in [
        ("media", "trovato_media", "004_media_full_lens.sql"),
        (
            "landing_page",
            "trovato_page_builder",
            "001_landing_page_lens.sql",
        ),
    ] {
        shipped(&pool, kind, plugin).await;
        let file = plugins.join(plugin).join("migrations").join(file);
        let sql = std::fs::read_to_string(&file).unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&pool)
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    }
    if rewritten {
        let rows: Vec<(String, Value)> =
            sqlx::query_as("SELECT item_type::text, config FROM lens_config")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(rows.len(), 2);
        for (kind, config) in rows {
            let read: trovato_kernel::display::lens::LensConfig =
                serde_json::from_value(config.clone()).unwrap();
            let written = serde_json::to_value(&read).unwrap();
            assert_ne!(written, config, "nothing was filled in");
            sqlx::query("UPDATE lens_config SET config = $2, changed = $3 WHERE item_type = $1")
                .bind(kind)
                .bind(written)
                .bind(chrono::Utc::now().timestamp())
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("the upgrade");
    let copies: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM site_lens_config")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        copies, 0,
        "a shipped lens was copied, rewritten: {rewritten}"
    );
    store::reload(&pool).await.unwrap();
    for (tenant, kind) in [(DEFAULT_TENANT_ID, "media"), (one, "landing_page")] {
        let drawn = tenant_scope::scope(scope_of(tenant), async {
            store::resolve(kind, "full", &[]).generated
        })
        .await;
        assert!(!drawn, "{kind} is drawn without the shipped lens");
    }
}

/// A site made after the upgrade draws a type an operator had stored a lens for as
/// the type comes, though no site had the type when the upgrade ran.
#[tokio::test(flavor = "multi_thread")]
async fn an_operators_lens_of_a_type_no_site_had_reaches_no_later_type() {
    let _turn = LENSES.lock().await;
    let install = Install::on(the_release_before("later").await);
    let pool = install.db.pool().clone();
    // An operator's weight has no such gap: it goes with its type.
    ship_lens(&pool, "later", "full", only("second")).await;
    ship_lens(&pool, "later", "old_listing", only("second")).await;
    let refused = sqlx::query(
        "INSERT INTO search_field_config (id, bundle, field_name, weight) \
         VALUES (gen_random_uuid(), 'later', 'second', 'B')",
    )
    .execute(&pool)
    .await;
    assert!(refused.is_err(), "a weight of no type was stored");

    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("the upgrade");
    let site = bare_site(&pool, "new").await;
    sqlx::query(
        "INSERT INTO site_item_type (tenant_id, type, label, has_title, plugin, settings, kind) \
         VALUES ($1, 'later', 'Later', true, 'core', $2, 'content')",
    )
    .bind(site)
    .bind(settings())
    .execute(&pool)
    .await
    .expect("the site makes a type of the name");
    store::reload(&pool).await.unwrap();
    for lens in ["full", "old_listing"] {
        let generated = tenant_scope::scope(scope_of(site), async {
            store::resolve("later", lens, &definitions()).generated
        })
        .await;
        assert!(
            generated,
            "the new type is drawn with the operator's {lens}"
        );
    }
}

/// A lens of a type that a plugin outside the repository brings may be the
/// plugin's, whatever time it carries: each site keeps what it draws, and a later
/// site draws it too. One an operator set for a type of their own is still theirs.
#[tokio::test(flavor = "multi_thread")]
async fn an_outside_plugins_lens_stays_shared_whatever_its_time() {
    let _turn = LENSES.lock().await;
    let install = Install::on(the_release_before("outside").await);
    let pool = install.db.pool().clone();
    let one = bare_site(&pool, "one").await;
    sqlx::raw_sql(
        "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
             VALUES ('acme_shop', 1, '1.0.0', 1700000000, 1790000000); \
         INSERT INTO plugin_migration (plugin, migration, applied_at) \
             VALUES ('acme_shop', '001_lenses.sql', 1790000000)",
    )
    .execute(&pool)
    .await
    .unwrap();
    // `ware`'s lens was written at the plugin's first install, which a reinstall
    // forgot; `offer`'s carries a date written in the migration. `notice` is
    // the operator's own type.
    for (kind, plugin, changed) in [
        ("ware", "acme_shop", 1_700_000_005_i64),
        ("offer", "acme_shop", 1_735_689_600),
        ("notice", "core", 1_750_000_000),
    ] {
        shipped(&pool, kind, plugin).await;
        ship_lens(&pool, kind, "full", only("second")).await;
        sqlx::query("UPDATE lens_config SET changed = $2 WHERE item_type = $1")
            .bind(kind)
            .bind(changed)
            .execute(&pool)
            .await
            .unwrap();
    }
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("the upgrade");
    let new = bare_site(&pool, "new").await;
    store::reload(&pool).await.unwrap();
    for (site, kind, stored) in [
        (one, "ware", true),
        (one, "offer", true),
        (one, "notice", true),
        (new, "ware", true),
        (new, "offer", true),
        (new, "notice", false),
    ] {
        let generated = tenant_scope::scope(scope_of(site), async {
            store::resolve(kind, "full", &definitions()).generated
        })
        .await;
        assert_eq!(!generated, stored, "{kind}, the new site: {}", site == new);
    }
}

// ---------------------------------------------------------------------------
// The command line, whose process has loaded no lens
// ---------------------------------------------------------------------------

/// `trovato config import <dir> <args>` on `db`, in a process of its own: whether
/// it succeeded, and what it said.
async fn import_command(
    db: &trovato_test_utils::ScratchDb,
    plugins: &Path,
    dir: &Path,
    args: &[&str],
) -> (bool, String) {
    let root = common::project_root();
    let work = tempfile::tempdir().unwrap();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", db.url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("PLUGINS_DIR", plugins)
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("COOKIE_SECURE", "never")
        .args(["config", "import"])
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), said)
}

/// The file of an item type whose field `rel` names an item of the type `aa_card`.
fn type_file(name: &str) -> String {
    format!(
        "type: {name}\nlabel: {name}\ndescription: null\nhas_title: true\ntitle_label: null\n\
         plugin: core\nsettings:\n  fields:\n  - field_name: rel\n    field_type:\n      \
         RecordReference: aa_card\n    label: Rel\n    required: false\n    cardinality: 1\n    \
         settings: {{}}\n"
    )
}

/// The file of `lens` of `kind`, which draws `rel` through the lens `through`.
fn lens_file(kind: &str, lens: &str, through: Option<&str>) -> String {
    let rel = through.map_or(String::new(), |through| {
        format!("  - field: rel\n    look: reference_lens\n    settings:\n      lens: {through}\n")
    });
    format!("item_type: {kind}\nlens: {lens}\nfields:\n  - field: title\n{rel}")
}

/// The stored lenses of the types of these sets, by id, as the main site has them.
async fn main_lenses(pool: &PgPool) -> BTreeMap<String, Value> {
    sqlx::query_as::<_, (String, Value)>(
        "SELECT item_type || '.' || lens, config FROM site_lens_config \
         WHERE tenant_id = $1 AND item_type IN ('aa_card', 'zz_page')",
    )
    .bind(DEFAULT_TENANT_ID)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

/// A database at this release, or one that was upgraded to it from the one before
/// with a lens an operator had set.
async fn new_or_upgraded(upgraded: bool) -> trovato_test_utils::ScratchDb {
    if !upgraded {
        return common::migrated_db::migrated_scratch_db("bg57s11_command").await;
    }
    let db = the_release_before("command").await;
    shipped(db.pool(), "ops", "core").await;
    ship_lens(db.pool(), "ops", "full", only("second")).await;
    trovato_kernel::db::run_migrations(db.pool())
        .await
        .expect("the upgrade");
    db
}

/// The command imports a set in which one lens draws a reference through another,
/// whichever comes first and as often as it is run; one that names a lens neither
/// stored nor in the set is refused before anything is written.
#[tokio::test(flavor = "multi_thread")]
async fn the_command_imports_a_lens_that_names_another_of_the_set() {
    let set = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("item_type.aa_card.yml", type_file("aa_card")),
        ("item_type.zz_page.yml", type_file("zz_page")),
        ("lens.aa_card.mini.yml", lens_file("aa_card", "mini", None)),
        (
            "lens.zz_page.full.yml",
            lens_file("zz_page", "full", Some("mini")),
        ),
        // Named by a file that comes before it.
        (
            "lens.aa_card.full.yml",
            lens_file("aa_card", "full", Some("wide")),
        ),
        ("lens.zz_page.wide.yml", lens_file("zz_page", "wide", None)),
    ] {
        std::fs::write(set.path().join(name), text).unwrap();
    }
    // Set aside: a name stored already, and one nobody has.
    let (stored, unknown) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(
        stored.path().join("lens.zz_page.full.yml"),
        lens_file("zz_page", "full", Some("wide")),
    )
    .unwrap();
    std::fs::write(
        unknown.path().join("lens.aa_card.mini.yml"),
        lens_file("aa_card", "mini", Some("wide")),
    )
    .unwrap();
    std::fs::write(
        unknown.path().join("lens.zz_page.full.yml"),
        lens_file("zz_page", "full", Some("nowhere")),
    )
    .unwrap();
    let plugins = tempfile::tempdir().unwrap();

    // Each on a database of its own, so all four at once.
    let imports = async |upgraded: bool, skip: bool| {
        let db = new_or_upgraded(upgraded).await;
        let run = async |dir: &Path, dry: bool| {
            let mut args = Vec::new();
            args.extend(dry.then_some("--dry-run"));
            args.extend(skip.then_some("--skip-unchanged"));
            import_command(&db, plugins.path(), dir, &args).await
        };
        let which = format!("upgraded: {upgraded}, --skip-unchanged: {skip}");
        for round in 0..2 {
            for dry in [true, false] {
                let (ok, said) = run(set.path(), dry).await;
                assert!(ok, "{which}, round {round}, dry run {dry}:\n{said}");
                let held = main_lenses(db.pool()).await.len();
                let expected = if dry && round == 0 { 0 } else { 4 };
                assert_eq!(held, expected, "{which}, round {round}, dry run {dry}");
            }
        }
        let (ok, said) = run(stored.path(), false).await;
        assert!(ok, "{which}, a stored name:\n{said}");
        let before = main_lenses(db.pool()).await;
        assert_eq!(
            before["zz_page.full"]["fields"][1]["settings"]["lens"],
            "wide"
        );
        for dry in [true, false] {
            let (ok, said) = run(unknown.path(), dry).await;
            assert!(!ok, "{which}, dry run {dry}: an unknown name passed");
            assert!(said.contains("lens.zz_page.full"), "{which}:\n{said}");
            assert!(said.contains("nowhere"), "{which}:\n{said}");
        }
        assert_eq!(
            main_lenses(db.pool()).await,
            before,
            "{which}: half of a refused set was written"
        );
    };
    tokio::join!(
        imports(false, false),
        imports(false, true),
        imports(true, false),
        imports(true, true),
    );
}

/// The command knows the looks and layouts the enabled plugins declare, those the
/// set enables among them, and refuses one of a plugin that is not enabled.
#[tokio::test(flavor = "multi_thread")]
async fn the_command_knows_the_looks_plugins_declare() {
    let plugins = tempfile::tempdir().unwrap();
    let dir = plugins.path().join("acme_look");
    std::fs::create_dir_all(dir.join("looks")).unwrap();
    std::fs::create_dir_all(dir.join("templates/looks")).unwrap();
    std::fs::write(
        dir.join("acme_look.info.toml"),
        "name = \"acme_look\"\ndescription = \"probe\"\nversion = \"1.0.0\"\n\
         default_enabled = false\n[taps]\nimplements = []\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("acme_look.wasm"),
        "(module (memory (export \"memory\") 1))",
    )
    .unwrap();
    std::fs::write(
        dir.join("looks/acme_loud.look.toml"),
        "label = \"Loud\"\naccepts = [\"text\"]\ntemplate = \"looks/acme_loud.html\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("templates/looks/acme_loud.html"),
        "<strong>{{ value }}</strong>",
    )
    .unwrap();

    let set = tempfile::tempdir().unwrap();
    std::fs::write(
        set.path().join("item_type.aa_card.yml"),
        "type: aa_card\nlabel: Card\ndescription: null\nhas_title: true\ntitle_label: null\n\
         plugin: core\nsettings:\n  fields:\n  - field_name: note\n    field_type:\n      Text:\n        \
         max_length: null\n    label: Note\n    required: false\n    cardinality: 1\n    settings: {}\n",
    )
    .unwrap();
    std::fs::write(
        set.path().join("lens.aa_card.full.yml"),
        "item_type: aa_card\nlens: full\nfields:\n  - field: note\n    look: acme_loud\n",
    )
    .unwrap();

    let db = new_or_upgraded(false).await;
    let (ok, said) = import_command(&db, plugins.path(), set.path(), &["--dry-run"]).await;
    assert!(!ok && said.contains("acme_loud"), "not enabled:\n{said}");
    std::fs::write(
        set.path().join("plugin_status.acme_look.yml"),
        "name: acme_look\nenabled: true\n",
    )
    .unwrap();
    for args in [
        &["--dry-run"][..],
        &[],
        &["--dry-run"],
        &["--skip-unchanged"],
    ] {
        let (ok, said) = import_command(&db, plugins.path(), set.path(), args).await;
        assert!(ok, "{args:?}:\n{said}");
    }
}

// ---------------------------------------------------------------------------
// The order of the locks
// ---------------------------------------------------------------------------

/// A change of a weight or a lens waits for a deletion of sites that is running
/// before it locks a row, as every write of a type does. On a database of its own:
/// any other write of a site waits for the same lock.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_waits_for_a_deletion_of_sites() {
    let _turn = LENSES.lock().await;
    let db = common::migrated_db::migrated_scratch_db("bg57s11_locks").await;
    let pool = db.pool().clone();
    let site = bare_site(&pool, "one").await;
    for kind in ["set", "restored"] {
        shipped(&pool, kind, "core").await;
    }
    weights::set(&pool, site, "restored", "first", 'B')
        .await
        .unwrap();
    let mut deletion = pool.begin().await.unwrap();
    // What `tenant_delete_waits_for_grants` takes.
    sqlx::query("SELECT pg_advisory_xact_lock(96, 1)")
        .execute(&mut *deletion)
        .await
        .unwrap();
    let config = serde_json::from_value(only("second")).unwrap();
    let fields = definitions();
    let writes = async {
        tokio::join!(
            weights::set(&pool, site, "set", "first", 'B'),
            weights::restore(&pool, site, "restored"),
            tenant_scope::scope(
                scope_of(site),
                store::save(&pool, "set", "full", &config, &fields)
            ),
        )
    };
    let watch = async {
        let bound = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pg_locks WHERE NOT granted AND locktype = 'advisory' \
                   AND classid = 96 AND objid = 1 \
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
            )
            .fetch_one(&mut *deletion)
            .await
            .unwrap();
            if waiting == 3 {
                break;
            }
            assert!(
                std::time::Instant::now() < bound,
                "{waiting} of the three changes wait for the deletion"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        deletion.rollback().await.unwrap();
    };
    let ((set, restored, saved), ()) = tokio::join!(writes, watch);
    assert!(set.unwrap() && restored.unwrap());
    saved.unwrap().unwrap();
}
