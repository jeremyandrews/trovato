#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What the upgrade to gathers per site does (hosted tenancy part S7,
//! `docs/design/hosted-tenancy.md`, "What S7 built"): its migration and the
//! first start after it leave every site the listings it had, at the addresses
//! it had them at, and a second start changes nothing.
//!
//! Each test has a database of its own. Requires Postgres and Redis.

mod common;
// No plugin of its own is started here.
#[allow(dead_code)]
#[path = "common/install.rs"]
mod install;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::TestApp;
use install::Install;
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::cache::page::{Lookup, PageCache, entry_key};
use trovato_kernel::gather::GatherService;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

/// The migration of this part, by its description.
const MIGRATION: &str = "incompatible_gathers_per_site";
const NETWORK_HOST: &str = "network.bg57s7-up.invalid";

/// Everything the upgrade writes.
const STORED: &str = "SELECT 'catalogue' AS k, to_jsonb(g) AS v FROM gather_query g \
     UNION ALL SELECT 'site', to_jsonb(s) FROM site_gather_query s \
     UNION ALL SELECT 'origin', to_jsonb(o) FROM template_origin o WHERE o.kind = 'gather' \
     ORDER BY 1, 2";

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

/// A database of the release before, with a site `one` and a site `two`.
async fn earlier(label: &str) -> (Install, Uuid, Uuid) {
    let install =
        Install::on(common::migrated_db::scratch_db_migrated_before(label, MIGRATION).await);
    let pool = install.db.pool().clone();
    let mut sites = Vec::new();
    for name in ["one", "two"] {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name, created) VALUES ($1, $2, $2, 1)")
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await
            .expect("a site");
        sqlx::query(
            "INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created) \
             VALUES ($1, $2, $3, TRUE, 1)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(host_of(name))
        .execute(&pool)
        .await
        .expect("the site's domain");
        sites.push(id);
    }
    // What the release before stored at its first start.
    for gather in GatherService::default_views() {
        store(&pool, None, &serde_json::to_value(gather).unwrap()).await;
    }
    (install, sites[0], sites[1])
}

fn host_of(site: &str) -> String {
    format!("{site}.bg57s7-up.invalid")
}

/// Store `gather` as the release before did: shared, or the site `tenant`'s.
async fn store(pool: &PgPool, tenant: Option<Uuid>, gather: &Value) {
    sqlx::query(
        "INSERT INTO gather_query (query_id, label, description, definition, display, plugin, \
                                   created, changed, tenant_id) \
         VALUES ($1, $2, $3, $4, $5, $6, 11, 22, $7)",
    )
    .bind(gather["query_id"].as_str())
    .bind(gather["label"].as_str())
    .bind(gather["description"].as_str())
    .bind(&gather["definition"])
    .bind(&gather["display"])
    .bind(gather["plugin"].as_str())
    .bind(tenant)
    .execute(pool)
    .await
    .expect("a stored gather");
}

/// A gather of the pages at `/{path}` and `/rss/{path}.xml`.
fn listing(id: &str, path: &str) -> Value {
    json!({
        "query_id": id, "label": format!("Listing {id}"), "description": "Ours",
        "definition": {
            "base_table": "item", "item_type": "page",
            "sorts": [{ "field": "title", "direction": "asc" }],
        },
        "display": {
            "items_per_page": 50, "canonical_url": format!("/{path}"),
            "routes": [{ "path": format!("/{path}"), "params": [] }],
            "feed": { "path": format!("/rss/{path}.xml"), "items": 50 },
        },
        "plugin": "admin",
    })
}

async fn rows(pool: &PgPool, sql: &'static str) -> Vec<Value> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT to_jsonb(q) FROM ({sql}) q"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The sites with a gather `id` of their own, by machine name.
async fn owners(pool: &PgPool, id: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT t.machine_name FROM site_gather_query s JOIN tenant t ON t.id = s.tenant_id \
         WHERE s.query_id = $1 ORDER BY 1",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn migrate(install: &Install) {
    trovato_kernel::db::run_migrations(install.db.pool())
        .await
        .expect("the upgrade");
    trovato_kernel::models::SiteConfig::mark_installed(install.db.pool())
        .await
        .unwrap();
}

/// A `host` mode server on `install`'s database, started as an upgrade starts one.
async fn serve(install: &Install) -> TestApp {
    let url = install.db.url();
    TestApp::for_site(move |config| {
        config.database_url = url;
        config.database_max_connections = 5;
        config.runtime.tenant_resolution = TenantResolution::Host;
        config.runtime.network_host = Some(NETWORK_HOST.to_string());
        config.runtime.base_domain = Some("bg57s7-up.invalid".to_string());
        config.site_url = format!("https://{NETWORK_HOST}");
        config.runtime.page_cache.ttl_secs = 300;
    })
    .await
}

/// What a visitor of `host` gets at `path`: the status and the page.
async fn get(app: &TestApp, host: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request(
            Request::get(path)
                .header(header::HOST, host)
                .header("accept", "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Every site is served at each address what it was served there before, whoever
/// wrote the gather: as shipped, changed by the operator, the operator's own,
/// network wide, or a site's own. A second start changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn the_upgrade_changes_no_sites_listings() {
    let (install, one, two) = earlier("bg57s7_upgrade").await;
    let pool = install.db.pool().clone();
    // The operator put a header and an address on a shipped gather, wrote one
    // and wrote a network wide one; site one wrote one.
    sqlx::query(
        "UPDATE gather_query SET label = 'House list', \
             definition = definition || '{\"item_type\": \"page\"}', \
             display = display || $1 WHERE query_id = 'core.published_items'",
    )
    .bind(json!({
        "header": "From the house",
        "routes": [{ "path": "/house", "params": [] }],
        "feed": { "path": "/rss/house.xml" },
    }))
    .execute(&pool)
    .await
    .unwrap();
    store(&pool, None, &listing("fairs", "fairs")).await;
    let mut everywhere = listing("everywhere", "everywhere");
    everywhere["definition"]["network_wide"] = json!(true);
    store(&pool, None, &everywhere).await;
    store(&pool, Some(one), &listing("diary", "diary")).await;
    // One of a plugin that is not this repository's.
    sqlx::query(
        "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
         VALUES ('bakery', 1, '1.0.0', 1, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut bread = listing("bread", "bread");
    bread["plugin"] = json!("bakery");
    store(&pool, None, &bread).await;
    for (tenant, name) in [(DEFAULT_TENANT_ID, "main"), (one, "one"), (two, "two")] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                               tenant_id, item_group_id, stage_id) \
             VALUES ($1, 'page', $2, $3, 1, 1, 1, '{}', $4, $1, $5)",
        )
        .bind(id)
        .bind(format!("Page of {name}"))
        .bind(Uuid::nil())
        .bind(tenant)
        .bind(LIVE_STAGE_ID)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) \
         SELECT id, 'access content' FROM roles WHERE machine_name = 'anonymous' \
         ON CONFLICT DO NOTHING",
    )
    .execute(&pool)
    .await
    .unwrap();
    let redirects = "SELECT source, tenant_id FROM redirect ORDER BY 1, 2";
    let has_redirects: bool = sqlx::query_scalar("SELECT to_regclass('redirect') IS NOT NULL")
        .fetch_one(&pool)
        .await
        .unwrap();

    migrate(&install).await;
    let app = serve(&install).await;
    for (host, name) in [
        (NETWORK_HOST.to_string(), "main"),
        (host_of("one"), "one"),
        (host_of("two"), "two"),
    ] {
        let served = [
            ("house", true),
            ("fairs", true),
            ("bread", true),
            ("everywhere", name == "main"),
            ("diary", name == "one"),
        ];
        for (path, answers) in served {
            for address in [format!("/{path}"), format!("/rss/{path}.xml")] {
                let (status, body) = get(&app, &host, &address).await;
                let expected = if answers {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                };
                assert_eq!(status, expected, "{address} on {name}");
                for other in ["main", "one", "two"] {
                    assert_eq!(
                        body.contains(&format!("Page of {other}")),
                        answers && (other == name || path == "everywhere"),
                        "{other}'s page at {address} on {name}"
                    );
                }
                if path == "house" && address == "/house" {
                    assert!(body.contains("From the house"), "{address} on {name}");
                }
            }
        }
        let (status, _) = get(&app, &host, "/gather/core.all_items").await;
        assert_eq!(status, StatusCode::OK, "a shipped listing on {name}");
    }

    // Each site's own rows, and the catalogue as shipped.
    let all = ["default", "one", "two"];
    for (id, expected) in [
        ("core.published_items", &all[..]),
        ("core.all_items", &[]),
        ("fairs", &all[..]),
        ("everywhere", &["default"]),
        ("diary", &["one"]),
        ("bread", &[]),
    ] {
        assert_eq!(owners(&pool, id).await, expected, "{id}");
    }
    let in_catalogue: Vec<String> =
        sqlx::query_scalar("SELECT query_id FROM gather_query ORDER BY 1")
            .fetch_all(&pool)
            .await
            .unwrap();
    for id in ["fairs", "everywhere", "diary"] {
        assert!(!in_catalogue.contains(&id.to_string()), "{id}");
    }
    let label: String = sqlx::query_scalar(
        "SELECT label FROM gather_query WHERE query_id = 'core.published_items'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        label, "Published items",
        "the catalogue still holds the edit"
    );
    let marked: Vec<(String, bool)> = sqlx::query_as(
        "SELECT query_id, template FROM site_gather_query WHERE tenant_id = $1 ORDER BY 1",
    )
    .bind(DEFAULT_TENANT_ID)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        marked,
        [
            ("core.published_items".to_string(), false),
            ("everywhere".to_string(), true),
            ("fairs".to_string(), true),
        ]
    );
    let origins: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.machine_name, o.template_id FROM template_origin o \
         JOIN tenant t ON t.id = o.tenant_id WHERE o.kind = 'gather' ORDER BY 1, 2",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        origins,
        [("one", "fairs"), ("two", "fairs")].map(|(s, t)| (s.to_string(), t.to_string()))
    );
    // A copy is as it was stored, its times too.
    let times: Vec<(i64, i64)> =
        sqlx::query_as("SELECT created, changed FROM site_gather_query WHERE query_id = 'fairs'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(times.iter().all(|(created, _)| *created == 11), "{times:?}");
    if has_redirects {
        // `/gather/fairs` went to `/fairs` on the main site alone, and does still.
        app.state.gather().reload_from_db().await.unwrap();
        for row in rows(&pool, redirects).await {
            if row["source"] == "/gather/fairs" {
                assert_eq!(row["tenant_id"], json!(DEFAULT_TENANT_ID));
            }
        }
    }

    let stored = rows(&pool, STORED).await;
    drop(app);
    drop(serve(&install).await);
    assert_eq!(rows(&pool, STORED).await, stored, "a second start");
}

/// A shipped gather an older release stored is nobody's edit, whatever keys it
/// left out or wrote with their default: no site gets a copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_gather_an_older_release_stored_is_no_edit() {
    let (install, _, _) = earlier("bg57s7_older").await;
    let pool = install.db.pool().clone();
    sqlx::query(
        "UPDATE gather_query SET definition = definition - 'includes' - 'stage_aware' - 'fields' \
             || '{\"network_wide\": false}', \
             display = display - 'header' - 'footer' - 'canonical_url' || '{\"routes\": []}' \
         WHERE query_id IN ('core.all_items', 'core.published_items')",
    )
    .execute(&pool)
    .await
    .unwrap();
    migrate(&install).await;
    drop(install.start().await);
    let copies: Vec<String> = sqlx::query_scalar("SELECT query_id FROM site_gather_query")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(
        copies.is_empty(),
        "an unedited gather was copied: {copies:?}"
    );
}

/// A shipped gather the operator made network wide was served by no site, and is
/// by none after the upgrade: each has a copy of it that says the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_shipped_gather_made_network_wide_stays_off_the_sites() {
    let (install, one, _) = earlier("bg57s7_wide").await;
    let pool = install.db.pool().clone();
    sqlx::query(
        "UPDATE gather_query SET definition = definition || '{\"network_wide\": true}' \
         WHERE query_id = 'core.all_items'",
    )
    .execute(&pool)
    .await
    .unwrap();
    migrate(&install).await;
    let state = install.start().await;
    for (tenant, served) in [(DEFAULT_TENANT_ID, true), (one, false)] {
        let found = tenant_scope::scope(scope_of(tenant), async {
            state.gather().get_query("core.all_items").is_some()
        })
        .await;
        assert_eq!(found, served, "{tenant}");
    }
}

/// Two gathers one site serves at one address: the upgrade stops before it
/// changes anything, and names them, the site and the address.
#[tokio::test(flavor = "multi_thread")]
async fn two_gathers_at_one_address_stop_the_upgrade() {
    let (install, one, two) = earlier("bg57s7_clash").await;
    let pool = install.db.pool().clone();
    store(&pool, None, &listing("fairs", "fairs")).await;
    // Two sites each have one address of their own: no clash.
    store(&pool, Some(one), &listing("diary", "diary")).await;
    store(&pool, Some(two), &listing("journal", "diary")).await;
    let mut taken = listing("markets", "markets");
    taken["display"]["feed"]["path"] = json!("/rss/fairs.rss");
    store(&pool, Some(one), &taken).await;
    let before = rows(&pool, "SELECT * FROM gather_query ORDER BY query_id").await;
    let refused = trovato_kernel::db::run_migrations(&pool)
        .await
        .expect_err("two gathers give one Atom address");
    let message = format!("{refused:#}");
    for named in ["fairs", "markets", "one", "/rss/fairs.atom"] {
        assert!(message.contains(named), "{named} is not in: {message}");
    }
    assert!(!message.contains("journal"), "{message}");
    assert_eq!(
        rows(&pool, "SELECT * FROM gather_query ORDER BY query_id").await,
        before
    );
    // The release before still runs on it, so the operator can change one.
    sqlx::query(
        "UPDATE gather_query SET display = jsonb_set(display, '{feed,path}', \
         '\"/rss/markets.xml\"') WHERE query_id = 'markets'",
    )
    .execute(&pool)
    .await
    .unwrap();
    migrate(&install).await;
    assert_eq!(owners(&pool, "markets").await, ["one"]);
}

/// A first start that stops half way leaves nothing of it, and the next does it
/// all; of two that start together both read the gathers as divided.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_start_stopped_half_way_or_run_twice_at_once() {
    let (install, one, _) = earlier("bg57s7_two").await;
    let pool = install.db.pool().clone();
    for n in 0..5 {
        let id = format!("fair_{n}");
        store(&pool, None, &listing(&id, &id)).await;
    }
    migrate(&install).await;
    for sql in [
        "CREATE FUNCTION stop_it() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'stopped half way'; END $$",
        "CREATE TRIGGER stop_it BEFORE INSERT ON site_gather_query \
         FOR EACH ROW WHEN (NEW.query_id = 'fair_3') EXECUTE FUNCTION stop_it()",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    let before = rows(&pool, STORED).await;
    let stopped = install
        .try_start()
        .await
        .err()
        .expect("the first start stops");
    assert!(format!("{stopped:#}").contains("stopped half way"));
    assert_eq!(rows(&pool, STORED).await, before, "half of it was kept");
    sqlx::query("DROP TRIGGER stop_it ON site_gather_query")
        .execute(&pool)
        .await
        .unwrap();

    // Both servers have read the gathers, and wait for their turn.
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(96, 2)")
        .execute(&mut *gate)
        .await
        .unwrap();
    let release = async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = 96 \
                 AND objid = 2 AND NOT granted \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
            )
            .fetch_one(&mut *gate)
            .await
            .unwrap();
            if waiting == 2 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{waiting} servers wait, not two"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        gate.commit().await.unwrap();
    };
    let (first, second, ()) = tokio::join!(install.start(), install.start(), release);
    for state in [&first, &second] {
        for tenant in [DEFAULT_TENANT_ID, one] {
            let found = tenant_scope::scope(scope_of(tenant), async {
                state.gather().get_query("fair_3").is_some()
            })
            .await;
            assert!(found, "{tenant}");
        }
    }
    assert_eq!(owners(&pool, "fair_3").await, ["default", "one", "two"]);
}

/// The plugin `name` of this repository in `install`'s plugins folder, without what
/// it runs.
fn put_on_disk(install: &Install, name: &str) {
    let from = common::project_root().join("plugins").join(name);
    let to = install.plugin_dir(name);
    std::fs::create_dir_all(to.join("migrations")).unwrap();
    let manifest = format!("{name}.info.toml");
    std::fs::copy(from.join(&manifest), to.join(&manifest)).unwrap();
    for file in std::fs::read_dir(from.join("migrations")).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), to.join("migrations").join(file.file_name())).unwrap();
    }
}

/// `name` in the database, off, with `migrations` applied.
async fn known_plugin(pool: &PgPool, name: &str, migrations: &[&str]) {
    sqlx::query(
        "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
         VALUES ($1, 0, '0.99.0', 1, 1)",
    )
    .bind(name)
    .execute(pool)
    .await
    .unwrap();
    for file in migrations {
        sqlx::query(
            "INSERT INTO plugin_migration (plugin, migration, applied_at) VALUES ($1, $2, 1)",
        )
        .bind(name)
        .bind(file)
        .execute(pool)
        .await
        .unwrap();
    }
}

/// A gather as an earlier release's migration stored it, of a plugin that has a later
/// migration to run, is nobody's edit: no site gets a copy, whether the plugin is in
/// the plugins folder at the first start or comes back later, and the migration then
/// brings it up to date for all.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_is_behind_keeps_its_gather() {
    const PLUGIN: &str = "trovato_scheduled_publishing";
    const FIRST: &str = include_str!(
        "../../../plugins/trovato_scheduled_publishing/migrations/001_gather_queries.sql"
    );
    const SECOND: &str = include_str!(
        "../../../plugins/trovato_scheduled_publishing/migrations/002_scheduled_items_listing.sql"
    );
    for on_disk in [true, false] {
        let (install, one, _) = earlier("bg57s7_behind").await;
        let pool = install.db.pool().clone();
        sqlx::raw_sql(FIRST).execute(&pool).await.unwrap();
        known_plugin(&pool, PLUGIN, &["migrations/001_gather_queries.sql"]).await;
        if on_disk {
            put_on_disk(&install, PLUGIN);
        }
        migrate(&install).await;
        drop(install.start().await);
        let copies = owners(&pool, "scheduled_items").await;
        assert!(copies.is_empty(), "on disk {on_disk}: {copies:?}");
        // The plugin is back: its waiting migration runs.
        sqlx::raw_sql(SECOND).execute(&pool).await.unwrap();
        let state = install.start().await;
        for tenant in [DEFAULT_TENANT_ID, one] {
            let served = tenant_scope::scope(scope_of(tenant), async {
                assert!(state.gather().copy_and_shipped("scheduled_items").is_none());
                state.gather().shipped_query("scheduled_items")
            })
            .await
            .expect("the plugin's gather");
            let text = serde_json::to_string(&served).unwrap();
            assert!(!text.contains("->>"), "the first release's form: {text}");
            assert!(text.contains("/admin/content/scheduled"), "{text}");
        }
    }
}

/// An edited gather of a plugin of ours that is there and up to date is divided, and
/// one the operator wrote is theirs though its row names that plugin: each site has
/// it, a new site gets a copy, and it can be deleted.
#[tokio::test(flavor = "multi_thread")]
async fn an_operators_gather_that_names_our_plugin_is_the_operators() {
    let (install, one, _) = earlier("bg57s7_named").await;
    let pool = install.db.pool().clone();
    put_on_disk(&install, "trovato_blog");
    for sql in [
        include_str!("../../../plugins/trovato_blog/migrations/001_seed_gather_query.sql"),
        include_str!("../../../plugins/trovato_blog/migrations/002_author_and_tag_feeds.sql"),
    ] {
        sqlx::raw_sql(sql).execute(&pool).await.unwrap();
    }
    known_plugin(
        &pool,
        "trovato_blog",
        &[
            "migrations/001_seed_gather_query.sql",
            "migrations/002_author_and_tag_feeds.sql",
        ],
    )
    .await;
    sqlx::query("UPDATE gather_query SET label = 'Journal' WHERE query_id = 'blog_listing'")
        .execute(&pool)
        .await
        .unwrap();
    for (id, plugin) in [("my_posts", "trovato_blog"), ("my_notes", "blog")] {
        let mut mine = listing(id, id);
        mine["plugin"] = json!(plugin);
        store(&pool, None, &mine).await;
    }
    migrate(&install).await;
    let state = install.start().await;
    let all = ["default", "one", "two"];
    for id in ["blog_listing", "my_posts", "my_notes"] {
        assert_eq!(owners(&pool, id).await, all, "{id}");
    }
    for id in ["my_posts", "my_notes"] {
        let template: bool = sqlx::query_scalar(
            "SELECT template FROM site_gather_query WHERE tenant_id = $1 AND query_id = $2",
        )
        .bind(DEFAULT_TENANT_ID)
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(template, "{id}");
        let deleted = tenant_scope::scope(scope_of(one), state.gather().delete_query(id))
            .await
            .unwrap();
        assert!(deleted, "{id} cannot be deleted");
        assert_eq!(owners(&pool, id).await, ["default", "two"], "{id}");
    }
}

/// A page the release before kept carries the tag `site` and no site's own, which a
/// gather change on a site purges now: the first start purges them all, once.
#[tokio::test(flavor = "multi_thread")]
async fn no_page_the_release_before_kept_outlives_the_first_start() {
    let (install, one, _) = earlier("bg57s7_kept").await;
    migrate(&install).await;
    let redis_url = std::env::var("REDIS_URL").expect("REDIS_URL must be set");
    let cache = PageCache::new(
        redis::Client::open(redis_url).unwrap(),
        std::sync::Arc::new(trovato_kernel::metrics::Metrics::new()),
        300,
    );
    let key = entry_key(one, true, &host_of("one"), "/fairs", "").unwrap();
    let Lookup::Miss {
        purges: Some(purges),
    } = cache.lookup(&key).await
    else {
        panic!("nothing is kept yet, and Redis answers");
    };
    let tags = vec!["site".to_string(), "items".to_string()];
    let html = "text/html; charset=utf-8";
    assert!(
        cache
            .store(
                &key,
                purges,
                200,
                html,
                None,
                "Kept".to_string(),
                tags,
                false
            )
            .await
    );
    assert!(matches!(cache.lookup(&key).await, Lookup::Hit(_)));
    let app = serve(&install).await;
    trovato_kernel::edge_cache::drain_now(&app.state).await;
    assert!(
        matches!(cache.lookup(&key).await, Lookup::Miss { .. }),
        "the kept page is still served"
    );
}
