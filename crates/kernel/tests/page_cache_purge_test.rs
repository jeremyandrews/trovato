#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every write that changes what an anonymous visitor sees purges the pages
//! that show it (B644), on that site alone.
//!
//! Each test stores a page (a miss, then a hit), makes one write, runs the
//! drain the background task runs once a second, and asserts that the next
//! request renders again and shows the change. The writes are the ones the
//! page cache's Lean model (B400s) listed as recording no purge: an account's
//! name, a plugin's variable and its own tables, a URL alias, the runtime
//! settings and the command line repairs. One test shows that an edit on one
//! site leaves another site's pages stored.
//!
//! The pages live in the shared Redis. Another process's purge may end a
//! stored page at any moment, so a test waits for its hit rather than
//! expecting the second request to be one, and the one test that expects a
//! page to stay stored retries when a purge of every site happened meanwhile.
//!
//! Requires Postgres + Redis and the `test_page_cache` fixture plugin
//! (`./scripts/ci-build-plugins.sh`).

mod common;

use std::sync::OnceLock;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::{TestApp, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, SiteConfig, UpdateItem, UpdateUser};
use trovato_kernel::services::tenant_service;
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const PLUGIN: &str = "test_page_cache";
const ITEM_TYPE: &str = "b644_purge_item";
const TYPE_SEED_LOCK: i64 = 0x_B644_0000_0001;
const HOST: &str = "b644-purge.test";
const HIT_HEADER: &str = "x-trovato-page-cache";
const NETWORK_HOST: &str = "network.b644-purge-test.invalid";
const BASE_DOMAIN: &str = "b644-purge-test.invalid";

/// The counter a purge of every site raises (`cache::page`), read to tell a
/// purge another process made apart from one this test caused.
const NETWORK_PURGES: &str = "page:v2:purges:net";

/// The tests of this file run one at a time: the writes of each purge the
/// pages of the others, and two of them expect a page to stay stored.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

static APP: OnceLock<TestApp> = OnceLock::new();

/// One app for the file, in the default (single site) mode, with the page
/// cache on and the fixture plugin loaded.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let app = common::plugin_turns::in_plugin_status_turns(
                    &[PLUGIN],
                    common::boot_with_plugins_enabled(&[PLUGIN], |c| {
                        c.database_max_connections = 6;
                        c.runtime.page_cache.ttl_secs = 300;
                        c.runtime.edge_cache.max_age = 60;
                        c.runtime.edge_cache.s_maxage = 600;
                        if std::env::var_os("PLUGINS_DIR").is_none() {
                            c.plugins_dirs = vec![common::project_root().join("plugins")];
                        }
                    }),
                )
                .await;
                common::ensure_plugin_tables(&app, PLUGIN);
                app.state.set_plugin_enabled(PLUGIN, true);
                app
            })
        })
        .join()
        .expect("page cache purge app init thread panicked")
    })
}

static HOSTED: OnceLock<TestApp> = OnceLock::new();

/// A `host` mode app, for the test about two sites.
fn hosted() -> &'static TestApp {
    HOSTED.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("b644_sites").await;
                let url = db.url();
                db.drop_at_exit();
                TestApp::for_site(move |c| {
                    c.database_url = url;
                    c.database_max_connections = 6;
                    c.runtime.tenant_resolution = TenantResolution::Host;
                    c.runtime.network_host = Some(NETWORK_HOST.to_string());
                    c.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    c.runtime.page_cache.ttl_secs = 300;
                    c.runtime.edge_cache.max_age = 60;
                    c.runtime.edge_cache.s_maxage = 600;
                    c.site_url = format!("https://{NETWORK_HOST}");
                })
                .await
            })
        })
        .join()
        .expect("hosted app init thread panicked")
    })
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

async fn ensure_item_type(app: &TestApp) {
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");
    let settings = json!({ "fields": [] });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'B644 Purge', 'Fixture type for page cache purge tests', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .expect("seed the item type");
    tx.commit().await.expect("commit type seed");
    if !app.state.content_types().exists(ITEM_TYPE) {
        app.state
            .content_types()
            .reload_from_db()
            .await
            .expect("load the item type");
    }
}

/// An item authored by `author`, removed when the test ends.
async fn create_item(app: &TestApp, title: &str, author: Uuid) -> Uuid {
    ensure_item_type(app).await;
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("page cache purge test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

async fn retitle(app: &TestApp, id: Uuid, title: &str) {
    app.state
        .items()
        .update(
            id,
            UpdateItem {
                title: Some(title.to_string()),
                log: Some("page cache purge test".to_string()),
                status: None,
                promote: None,
                sticky: None,
                fields: None,
                stage_id: None,
                author_id: None,
                created: None,
            },
            &admin(),
        )
        .await
        .expect("update item");
}

/// An item's page under the `it` prefix (the one language source always
/// shareable), with a query string nothing reads, so no earlier entry answers.
fn item_page(id: Uuid) -> String {
    format!("/it/item/{id}?b644={}", suffix())
}

async fn get_on(app: &TestApp, host: &str, path: &str) -> Response {
    app.request(
        Request::get(path)
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

fn marker(response: &Response) -> Option<String> {
    response
        .headers()
        .get(HIT_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

async fn body_of(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn drain(app: &TestApp) {
    trovato_kernel::edge_cache::drain_now(&app.state).await;
}

/// Load `path` on `host` anonymously: a miss that renders `expect`, then,
/// within a few requests (another process's purge may end the first entry),
/// a hit.
async fn stored_on(app: &TestApp, host: &str, path: &str, expect: &str) {
    let first = get_on(app, host, path).await;
    assert_eq!(first.status(), StatusCode::OK, "{path}");
    assert_eq!(
        marker(&first).as_deref(),
        Some("miss"),
        "{path}: first request"
    );
    let body = body_of(first).await;
    assert!(body.contains(expect), "{path} renders {expect:?}: {body}");
    for _ in 0..20 {
        let again = get_on(app, host, path).await;
        if marker(&again).as_deref() == Some("hit") {
            return;
        }
    }
    panic!("{path} was never served from the page cache");
}

async fn stored(path: &str, expect: &str) {
    stored_on(app(), HOST, path, expect).await;
}

/// After a write: drain, then the next request renders again and shows
/// `expect`.
async fn renders_again_on(app: &TestApp, host: &str, path: &str, expect: &str, what: &str) {
    drain(app).await;
    let next = get_on(app, host, path).await;
    assert_eq!(next.status(), StatusCode::OK, "{what}: {path}");
    assert_eq!(
        marker(&next).as_deref(),
        Some("miss"),
        "{what}: the page stored before it must render again"
    );
    let body = body_of(next).await;
    assert!(
        body.contains(expect),
        "{what}: the page shows {expect:?}: {body}"
    );
}

async fn renders_again(path: &str, expect: &str, what: &str) {
    renders_again_on(app(), HOST, path, expect, what).await;
}

async fn network_purges(app: &TestApp) -> Option<u64> {
    let mut conn = app
        .state
        .redis()
        .get_multiplexed_async_connection()
        .await
        .expect("a Redis connection");
    redis::cmd("GET")
        .arg(NETWORK_PURGES)
        .query_async(&mut conn)
        .await
        .expect("read the network purge counter")
}

// --- accounts ---

/// An author's new display name reaches the byline of a stored item page.
#[test]
fn a_changed_display_name_renders_the_byline_again() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let app = app();
        let (author, _) = common::user_holding(app, "b644name", &[]).await;
        let before = format!("Before {}", suffix());
        let after = format!("After {}", suffix());
        app.state
            .users()
            .update(
                author,
                UpdateUser {
                    display_name: Some(before.clone()),
                    ..Default::default()
                },
                &admin(),
            )
            .await
            .expect("set the display name")
            .expect("the account");
        let id = create_item(app, "B644 byline", author).await;
        let path = item_page(id);
        drain(app).await;
        stored(&path, &before).await;

        app.state
            .users()
            .update(
                author,
                UpdateUser {
                    display_name: Some(after.clone()),
                    ..Default::default()
                },
                &admin(),
            )
            .await
            .expect("change the display name")
            .expect("the account");
        renders_again(&path, &after, "a display name change").await;
    });
}

// --- plugin data ---

/// Run the fixture's write tool as the plugin runs it for a caller: through
/// `tap_tool`, so each write goes through the `db` or `variables` host
/// function `op` names. Returns whether the plugin says it wrote.
async fn plugin_write(op: &str, slug: &str, body: &str) -> bool {
    let app = app();
    let payload = json!({
        "tool": "test_page_cache_write",
        "input": { "op": op, "slug": slug, "body": body },
        "mode": "execute",
        "user_id": Uuid::nil().to_string(),
        "channel": "api",
    })
    .to_string();
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(app.state.tap_dispatcher().runtime().clone());
    let outcome = app
        .state
        .tap_dispatcher()
        .dispatch_to_plugin_outcome(
            "tap_tool",
            &payload,
            PLUGIN,
            RequestState::new(admin(), services),
        )
        .await;
    let trovato_kernel::tap::DispatchOutcome::Ok(output) = outcome else {
        panic!("the fixture's tool did not run: {outcome:?}");
    };
    let answer: serde_json::Value = serde_json::from_str(&output.output).expect("a tool answer");
    answer["output"]["written"].as_bool().unwrap_or(false)
        || answer["written"].as_bool().unwrap_or(false)
        || output.output.contains("\"written\":true")
}

/// The fixture's page listing the rows whose slug starts with `prefix`.
fn plugin_page(prefix: &str) -> String {
    format!("/it/tpc/show?prefix={prefix}&b644={}", suffix())
}

fn forget_rows(prefix: &str) {
    let pool = app().db.clone();
    let prefix = prefix.to_string();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM tpc_row WHERE starts_with(slug, $1)")
            .bind(prefix)
            .execute(&pool)
            .await;
    });
}

/// Each `db` host function that writes, on the plugin's own table, purges the
/// pages the plugin's page stored.
#[test]
fn a_plugin_table_write_renders_its_pages_again() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let prefix = format!("b644{}", suffix());
        forget_rows(&prefix);
        let slug = format!("{prefix}-row");
        let other = format!("{prefix}-other");
        let steps: [(&str, &str, &str, &str); 7] = [
            ("insert", &slug, "inserted", "inserted"),
            ("update", &slug, "updated", "updated"),
            ("upsert", &slug, "upserted", "upserted"),
            ("batch", &slug, "batched", "batched"),
            ("execute_raw", &slug, "raw", "raw"),
            ("insert_many", &other, "many", "many"),
            ("delete", &slug, "", "many"),
        ];
        for (op, slug, body, expect) in steps {
            let path = plugin_page(&prefix);
            stored(&path, "greeting").await;
            assert!(plugin_write(op, slug, body).await, "{op} wrote");
            renders_again(&path, expect, op).await;
            if op == "delete" {
                let page = body_of(get_on(app(), HOST, &plugin_page(&prefix)).await).await;
                assert!(!page.contains("raw"), "the deleted row is gone: {page}");
            }
        }
    });
}

/// A batch that rolls back wrote nothing, and purges nothing.
#[test]
fn a_plugin_write_that_rolls_back_purges_nothing() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let prefix = format!("b644{}", suffix());
        forget_rows(&prefix);
        for attempt in 0.. {
            assert!(attempt < 10, "another process purged every site each time");
            let path = plugin_page(&prefix);
            stored(&path, "greeting").await;
            let network = network_purges(app()).await;
            assert!(
                !plugin_write("batch_rollback", &format!("{prefix}-x"), "rolled back").await,
                "the guarded batch rolls back"
            );
            drain(app()).await;
            let next = get_on(app(), HOST, &path).await;
            if marker(&next).as_deref() == Some("hit") {
                assert!(!body_of(next).await.contains("rolled back"));
                return;
            }
            assert_ne!(
                network,
                network_purges(app()).await,
                "a write that rolled back purged the page"
            );
        }
    });
}

/// The plugin's variable, written through `variables` `set`, is shown again.
#[test]
fn a_plugin_variable_renders_its_pages_again() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let app = app();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query(
                "DELETE FROM site_config WHERE key = 'plugin.test_page_cache.greeting'",
            )
            .execute(&pool)
            .await;
        });
        let prefix = format!("b644{}", suffix());
        let path = plugin_page(&prefix);
        stored(&path, "greeting").await;
        let hello = format!("hello-{}", suffix());
        assert!(
            plugin_write("variable", "", &hello).await,
            "the variable is set"
        );
        renders_again(&path, &hello, "a plugin variable").await;

        // The plugin settings form writes the same keys.
        let path = plugin_page(&prefix);
        stored(&path, &hello).await;
        let again = format!("again-{}", suffix());
        SiteConfig::set(&app.db, "plugin.test_page_cache.greeting", json!(again))
            .await
            .expect("set the variable as the settings form does");
        renders_again(&path, &again, "a plugin setting").await;
    });
}

// --- aliases and settings ---

/// Creating, changing and deleting an alias from the alias admin changes the
/// links every page renders.
#[test]
fn an_alias_write_renders_the_pages_again() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let app = app();
        let id = create_item(app, "B644 aliased", Uuid::nil()).await;
        let target = create_item(app, "B644 linked", Uuid::nil()).await;
        let path = item_page(id);
        drain(app).await;
        stored(&path, "B644 aliased").await;

        let alias = format!("/b644-alias-{}", suffix());
        let created = app
            .state
            .aliases()
            .create(trovato_kernel::models::CreateUrlAlias {
                source: format!("/item/{target}"),
                alias: alias.clone(),
                language: None,
                stage_id: Some(LIVE_STAGE_ID),
            })
            .await
            .expect("create an alias");
        renders_again(&path, "B644 aliased", "an alias created").await;

        let path = item_page(id);
        stored(&path, "B644 aliased").await;
        app.state
            .aliases()
            .update(
                created.id,
                trovato_kernel::models::UpdateUrlAlias {
                    source: None,
                    alias: Some(format!("{alias}-moved")),
                    language: None,
                    stage_id: None,
                },
            )
            .await
            .expect("change the alias");
        renders_again(&path, "B644 aliased", "an alias changed").await;

        let path = item_page(id);
        stored(&path, "B644 aliased").await;
        app.state
            .aliases()
            .delete(created.id)
            .await
            .expect("delete the alias");
        renders_again(&path, "B644 aliased", "an alias deleted").await;
    });
}

/// The runtime settings that change what a page shows (the menu seeded once,
/// where files are stored) purge like every other setting.
#[test]
fn a_runtime_setting_renders_the_pages_again() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let app = app();
        let id = create_item(app, "B644 settings", Uuid::nil()).await;
        drain(app).await;
        for key in ["main_menu_seeded", "file_store"] {
            let path = item_page(id);
            stored(&path, "B644 settings").await;
            let before = SiteConfig::get(&app.db, key)
                .await
                .expect("read the setting");
            // Written as it is, so nothing else of the site changes.
            let value = before.clone().unwrap_or(json!(null));
            SiteConfig::set(&app.db, key, value)
                .await
                .expect("write the setting");
            if before.is_none() {
                let pool = app.db.clone();
                let key = key.to_string();
                common::defer_cleanup(move || async move {
                    let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                        .bind(key)
                        .execute(&pool)
                        .await;
                });
            }
            renders_again(&path, "B644 settings", key).await;
        }
    });
}

// --- the command line ---

/// Run the `trovato` binary against the suite's database and Redis, with the
/// page cache on.
async fn cli(args: &[&str]) -> (Option<i32>, String) {
    let work = tempfile::tempdir().expect("a work directory");
    let root = common::project_root();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", trovato_test_utils::env::database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "3")
        .env("PAGE_CACHE_TTL", "300")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("PLUGINS_DIR", work.path().join("plugins"))
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("run trovato");
    (
        out.status.code(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// `trovato item revision-delete`, `trovato aggregates rebuild` and
/// `trovato references rebuild` reach the pages a running server stored.
#[test]
fn the_command_line_repairs_render_the_pages_again() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let app = app();
        let id = create_item(app, "B644 revisions", Uuid::nil()).await;
        retitle(app, id, "B644 revisions, edited").await;
        let old: Uuid = sqlx::query_scalar(
            "SELECT r.id FROM item_revision r JOIN item i ON i.id = r.item_id \
             WHERE r.item_id = $1 AND r.id <> i.current_revision_id LIMIT 1",
        )
        .bind(id)
        .fetch_one(&app.db)
        .await
        .expect("an earlier revision");
        drain(app).await;

        let path = item_page(id);
        stored(&path, "B644 revisions, edited").await;
        let (code, out) =
            cli(&["item", "revision-delete", &id.to_string(), &old.to_string()]).await;
        assert_eq!(code, Some(0), "{out}");
        renders_again(
            &path,
            "B644 revisions, edited",
            "trovato item revision-delete",
        )
        .await;

        let path = item_page(id);
        stored(&path, "B644 revisions, edited").await;
        let (code, out) = cli(&["aggregates", "rebuild", "comments", "--site", "default"]).await;
        assert_eq!(code, Some(0), "{out}");
        renders_again(
            &path,
            "B644 revisions, edited",
            "trovato aggregates rebuild",
        )
        .await;

        let path = item_page(id);
        stored(&path, "B644 revisions, edited").await;
        let (code, out) = cli(&["references", "rebuild", "--site", "default"]).await;
        assert_eq!(code, Some(0), "{out}");
        renders_again(
            &path,
            "B644 revisions, edited",
            "trovato references rebuild",
        )
        .await;
    });
}

/// The search index rebuild cron makes changes what a search page finds.
#[test]
fn a_search_rebuild_renders_search_pages_again() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let app = app();
        let id = create_item(app, "B644 findable", Uuid::nil()).await;
        drain(app).await;
        let _ = id;
        let path = format!("/it/search?q=findable&b644={}", suffix());
        stored(&path, "search").await;
        trovato_kernel::cron::request_search_index_rebuild(&app.db).await;
        trovato_kernel::cron::maybe_rebuild_index(
            &app.db,
            &app.state.runtime().pagefind_output_dir,
            app.state.items(),
            20.0,
        )
        .await
        .expect("rebuild the index");
        renders_again(&path, "search", "a search index rebuild").await;
    });
}

// --- sites ---

struct Site {
    host: String,
    tenant: Uuid,
    owner: Uuid,
}

async fn seed_site(label: &str) -> Site {
    let app = hosted();
    let machine = format!("{label}-{}", suffix());
    let created = tenant_service::create_site_with_new_owner(
        &app.db,
        label,
        &machine,
        "owner",
        &format!("owner-{machine}@{BASE_DOMAIN}"),
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        app.state
            .tenant_domains()
            .reload_from_db(&app.db)
            .await
            .expect("load the sites' addresses");
    }
    Site {
        host,
        tenant: created.tenant.id,
        owner: created.owner_id,
    }
}

async fn site_item(site: &Site, title: &str) -> Uuid {
    let app = hosted();
    ensure_item_type(app).await;
    let input = CreateItem {
        item_type: ITEM_TYPE.to_string(),
        title: title.to_string(),
        author_id: site.owner,
        status: Some(1),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(json!({})),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    };
    let scope = Scope {
        tenant: site.tenant,
        network_host: site.tenant == DEFAULT_TENANT_ID,
    };
    tenant_scope::scope(scope, app.state.items().create(input, &admin()))
        .await
        .expect("create an item")
        .id
}

async fn site_retitle(site: &Site, id: Uuid, title: &str) {
    let scope = Scope {
        tenant: site.tenant,
        network_host: false,
    };
    tenant_scope::scope(scope, retitle(hosted(), id, title)).await;
}

/// An edit on site A purges site A's pages, and site B's stored pages stay
/// stored: its visitors are served from the cache.
#[test]
fn one_sites_edit_leaves_another_sites_pages_stored() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let app = hosted();
        let a = seed_site("b644a").await;
        let b = seed_site("b644b").await;
        let on_a = site_item(&a, "B644 on A").await;
        let on_b = site_item(&b, "B644 on B").await;
        drain(app).await;
        for attempt in 0.. {
            assert!(attempt < 10, "another process purged every site each time");
            let path_a = format!("/it/item/{on_a}?b644={}", suffix());
            let path_b = format!("/it/item/{on_b}?b644={}", suffix());
            stored_on(app, &a.host, &path_a, "B644 on A").await;
            stored_on(app, &b.host, &path_b, "B644 on B").await;
            let network = network_purges(app).await;

            let title = format!("B644 on A, edited {}", suffix());
            site_retitle(&a, on_a, &title).await;
            renders_again_on(app, &a.host, &path_a, &title, "site A's edit").await;
            let on_b_next = get_on(app, &b.host, &path_b).await;
            if marker(&on_b_next).as_deref() == Some("hit") {
                return;
            }
            assert_ne!(
                network,
                network_purges(app).await,
                "site A's edit purged site B's page"
            );
        }
    });
}
