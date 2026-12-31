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
    let install = Install::on(trovato_test_utils::ScratchDb::create("bg57s11_upgrade").await);
    let pool = install.db.pool().clone();
    migrate_to_before(&pool).await;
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
/// told: a later version of the plugin still reaches every site.
#[tokio::test(flavor = "multi_thread")]
async fn the_upgrade_copies_no_shipped_lens() {
    let _turn = LENSES.lock().await;
    let install = Install::on(trovato_test_utils::ScratchDb::create("bg57s11_shipped").await);
    let pool = install.db.pool().clone();
    migrate_to_before(&pool).await;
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
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("the upgrade");
    let copies: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM site_lens_config")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(copies, 0, "a shipped lens was copied");
    store::reload(&pool).await.unwrap();
    for (tenant, kind) in [(DEFAULT_TENANT_ID, "media"), (one, "landing_page")] {
        let drawn = tenant_scope::scope(scope_of(tenant), async {
            store::resolve(kind, "full", &[]).generated
        })
        .await;
        assert!(!drawn, "{kind} is drawn without the shipped lens");
    }
}
