#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A hosted site's own name, slogan, front page and plugin settings (BG52a,
//! `docs/design/hosted-tenancy.md`, "What a site's config holds").
//!
//! `trovato config import --site` stores `site_name`, `site_slogan`,
//! `site_front_page` and the `plugin.<plugin>.<key>` variables of a plugin
//! the site runs on the site, and skips every other setting; the site's pages
//! show its name and slogan, its `/` serves its own front page (or its own
//! promoted items, never the network's front page), its plugins read their
//! own settings, and mail sent from it names it.
//!
//! The network's own rows are never written here: they are shared with every
//! other test using the database (the front page tests among them), so the
//! network side is checked by what it shows, never by changing it.
//!
//! Requires Postgres + Redis, and the plugins built by
//! `scripts/ci-build-plugins.sh` (a renamed copy of `test_item_background`).

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::smtp_sink::SmtpSink;
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, SiteConfig};
use trovato_kernel::routes::password_reset::reset_mail_key;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg52a-test.invalid";
const BASE_DOMAIN: &str = "bg52a-test.invalid";
/// The fixture item type, one per process: the last test of a process to use
/// it removes it, and two processes of this target on one database (the flake
/// gate's two lanes) would otherwise remove the type under each other.
fn item_type() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| format!("bg52a_own_config_{}", std::process::id()))
}
const TYPE_SEED_LOCK: i64 = 0x_B52A_0000_0001;
const PASSWORD: &str = "test-password-123";
const SITE_URL: &str = "http://network.bg52a-test.invalid";
const FROM: &str = "no-reply@bg52a.example.test";

/// The plugin fixture, renamed so no other suite's variables share its keys.
const JOB_FIXTURE: &str = "test_item_background";
const JOB_PLUGIN: &str = "test_item_background_bg52a";

struct Fixture {
    sink: SmtpSink,
    app: TestApp,
}

static FIXTURE: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();

/// One app for the file: `host` resolution, mail into a loopback sink, and
/// the renamed fixture plugin as its only plugin.
fn fixture() -> &'static Fixture {
    FIXTURE.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &[JOB_PLUGIN],
                async {
                    let source = common::project_root().join("plugins").join(JOB_FIXTURE);
                    let parent = std::env::temp_dir()
                        .join(format!("trovato-bg52a-{}", Uuid::now_v7().simple()));
                    let target = parent.join(JOB_PLUGIN);
                    std::fs::create_dir_all(&target).expect("create the fixture directory");
                    std::fs::copy(
                        source.join(format!("{JOB_FIXTURE}.wasm")),
                        target.join(format!("{JOB_PLUGIN}.wasm")),
                    )
                    .expect("copy the fixture module (build the plugins first)");
                    let manifest =
                        std::fs::read_to_string(source.join(format!("{JOB_FIXTURE}.info.toml")))
                            .expect("read the fixture manifest")
                            .replace(
                                &format!("name = \"{JOB_FIXTURE}\""),
                                &format!("name = \"{JOB_PLUGIN}\""),
                            );
                    std::fs::write(target.join(format!("{JOB_PLUGIN}.info.toml")), manifest)
                        .expect("write the fixture manifest");

                    trovato_test_utils::env::load_dotenv();
                    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
                    common::ensure_database_migrated(&url).await;
                    let pool = sqlx::PgPool::connect(&url).await.expect("connect");
                    trovato_kernel::plugin::status::install_plugin(&pool, JOB_PLUGIN, "1.0.0")
                        .await
                        .expect("enable the fixture");

                    let sink = SmtpSink::start().await;
                    let port = sink.port;
                    let plugins = parent.clone();
                    let app = TestApp::with_config(move |config| {
                        // A public address: account mail is refused on a public
                        // host while `SITE_URL` is loopback.
                        config.site_url = SITE_URL.to_string();
                        config.runtime.site_url = SITE_URL.to_string();
                        config.runtime.tenant_resolution = TenantResolution::Host;
                        config.runtime.network_host = Some(NETWORK_HOST.to_string());
                        config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                        config.plugins_dirs = vec![plugins];
                        config.smtp_host = Some("127.0.0.1".to_string());
                        config.smtp_port = port;
                        config.smtp_encryption = "none".to_string();
                        config.smtp_from_email = FROM.to_string();
                    })
                    .await;
                    // Loaded now; its name is this file's alone, so nothing else
                    // had a row. The test that needs it enabled stores it again.
                    sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                        .bind(JOB_PLUGIN)
                        .execute(&pool)
                        .await
                        .expect("remove the fixture status");
                    pool.close().await;
                    std::fs::remove_dir_all(&parent).ok();
                    Fixture { sink, app }
                },
            ))
        })
        .join()
        .expect("BG52a test app init thread panicked")
    })
}

fn app() -> &'static TestApp {
    &fixture().app
}

fn admin_context() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: false,
    }
}

/// How many running tests use the fixture type: the last one to finish
/// removes it.
static TYPE_USERS: tokio::sync::Mutex<usize> = tokio::sync::Mutex::const_new(0);

/// The fixture item type, for the length of the calling test. Called before
/// any site is seeded, so its cleanup runs after theirs.
async fn ensure_item_type(app: &TestApp) {
    let mut users = TYPE_USERS.lock().await;
    *users += 1;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let mut users = TYPE_USERS.lock().await;
        *users -= 1;
        if *users == 0 {
            let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(item_type())
                .execute(&db)
                .await;
        }
    });
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'BG52a Test', 'Fixture type', true, 'Title', 'core', '{}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(item_type())
    .execute(&mut *tx)
    .await
    .expect("seed item type");
    tx.commit().await.expect("commit type seed");
    app.state
        .content_types()
        .replace(
            item_type(),
            "BG52a Test",
            Some("Fixture type"),
            json!({ "fields": [] }),
        )
        .await
        .ok();
    drop(users);
}

/// A site made through the production service, with its own domain; every
/// row a test put on it is removed with it. Returns its host, id and
/// machine name.
async fn seed_site(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid, String) {
    let machine_name = format!("{label}-{}", suffix());
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine_name,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM mail_outbox WHERE tenant_id = $1",
            "DELETE FROM plugin_queue WHERE tenant_id = $1",
            "DELETE FROM config_stage_association WHERE target_revision_id IN \
             (SELECT id FROM config_revision WHERE tenant_id = $1)",
            "DELETE FROM config_revision WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM item_embed_status WHERE item_id IN (SELECT id FROM item WHERE tenant_id = $1)",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    let hostname = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&hostname).map(|t| t.id) != Some(tenant) {
        assert!(
            std::time::Instant::now() < deadline,
            "{hostname} never routed to {tenant}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    (hostname, tenant, machine_name)
}

/// A network administrator, removed afterwards. Returns the id and name.
async fn network_admin(app: &TestApp) -> (Uuid, String) {
    let name = format!("bg52a_admin_{}", suffix());
    app.create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .expect("admin id");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    (id, name)
}

/// The session cookies of `name` signed in on `host`.
async fn login_as(app: &TestApp, host: &str, name: &str) -> String {
    // An account belongs to one tenant and signs in on its host only: one
    // signed in on a site's host is that site's.
    app.put_account_on_host(name, host).await;
    app.state.lockout().clear_all(name).await.ok();
    let ip = common::test_ip_for(name);
    app.state.rate_limiter().reset("login", &ip).await.ok();
    let response = app
        .request(
            Request::post("/user/login/json")
                .header(header::HOST, host)
                .header("content-type", "application/json")
                .header("x-forwarded-for", &ip)
                .body(Body::from(
                    json!({ "username": name, "password": PASSWORD }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "login on {host}");
    extract_cookies(&response)
}

/// `GET path` on `host` as a browser, signed in with `cookies` when given.
async fn page(
    app: &TestApp,
    host: &str,
    path: &str,
    cookies: Option<&str>,
) -> (StatusCode, String) {
    let request = Request::get(path)
        .header(header::HOST, host)
        .header(header::ACCEPT, "text/html")
        .body(Body::empty())
        .unwrap();
    let response = match cookies {
        Some(cookies) => app.request_with_cookies(request, cookies).await,
        None => app.request(request).await,
    };
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// A published item on `tenant`'s site.
async fn item_on(app: &TestApp, tenant: Uuid, title: &str, author: Uuid, promote: bool) -> Uuid {
    // Content names an author of its own site.
    let author = app.account_on(tenant, author).await;
    tenant_scope::scope(scope_of(tenant), async {
        app.state
            .items()
            .create(
                CreateItem {
                    item_type: item_type().to_string(),
                    title: title.to_string(),
                    author_id: author,
                    status: Some(1),
                    promote: Some(i16::from(promote)),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("BG52a test".to_string()),
                },
                &admin_context(),
            )
            .await
            .expect("create item")
            .id
    })
    .await
}

/// A config directory of `files` (file name, YAML; JSON is YAML).
fn config_dir(files: &[(String, serde_json::Value)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("config dir");
    for (file, content) in files {
        std::fs::write(dir.path().join(file), content.to_string()).expect("config file");
    }
    dir
}

fn variable_file(key: &str, value: serde_json::Value) -> (String, serde_json::Value) {
    (
        format!("variable.{key}.yml"),
        json!({ "key": key, "value": value }),
    )
}

/// `trovato config import <dir> --site <machine_name>`.
async fn import_into(
    app: &TestApp,
    machine_name: &str,
    dir: &std::path::Path,
) -> config_yaml::ConfigOpResult {
    let scope = tenant_scope::of_site(&app.db, machine_name)
        .await
        .expect("the site's scope");
    let storage = DirectConfigStorage::new(app.db.clone());
    tenant_scope::scope(
        scope,
        config_yaml::import_config(&storage, &app.db, dir, false),
    )
    .await
    .unwrap_or_else(|e| panic!("import into {machine_name}: {e:#}"))
}

/// `trovato config export <dir> --site <machine_name>`.
async fn export_from(app: &TestApp, machine_name: &str, dir: &std::path::Path) {
    let scope = tenant_scope::of_site(&app.db, machine_name)
        .await
        .expect("the site's scope");
    let storage = DirectConfigStorage::new(app.db.clone());
    tenant_scope::scope(
        scope,
        config_yaml::export_config(&storage, &app.db, dir, false),
    )
    .await
    .unwrap_or_else(|e| panic!("export {machine_name}: {e:#}"));
}

/// The value stored for `key` on `tenant`, exactly.
async fn own_value(app: &TestApp, tenant: Uuid, key: &str) -> Option<serde_json::Value> {
    SiteConfig::get_own_for_tenant(&app.db, key, tenant)
        .await
        .expect("read a setting")
}

/// Remove every row of `keys`, on any tenant, when the test ends: the plugin
/// keys are this test's alone.
fn remove_keys_later(app: &TestApp, keys: Vec<String>) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM site_config WHERE key = ANY($1)")
            .bind(&keys)
            .execute(&db)
            .await;
    });
}

/// A plugin enabled on the network for the length of the test, which every
/// site runs (no site policy: required).
async fn enabled_plugin(app: &TestApp, name: &str) {
    trovato_kernel::plugin::status::install_plugin(&app.db, name, "1.0.0")
        .await
        .expect("enable the plugin");
    let (db, name) = (app.db.clone(), name.to_string());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM plugin_status WHERE name = $1")
            .bind(&name)
            .execute(&db)
            .await;
    });
}

/// `config import --site one` of a directory holding a name, a slogan, an
/// email address, a front page, a variable of a plugin site one runs, one of a
/// plugin it does not run, and `user_registration`: the first five are stored
/// on site one, the last two are skipped with warnings naming them, nothing
/// reaches the network or site two; a second import changes nothing, and so
/// does importing site one's export, which holds the five.
#[test]
fn a_site_import_stores_its_name_slogan_front_page_and_plugin_settings() {
    run_test(async {
        // The app first: its build takes the same turn.
        let app = app();
        common::plugin_turns::plugin_status_turn(JOB_PLUGIN)
            .hold()
            .await;
        ensure_item_type(app).await;
        let (admin, _) = network_admin(app).await;
        let (_, one, one_name) = seed_site(app, "bg52a-imp1", admin).await;
        let (_, two, _) = seed_site(app, "bg52a-imp2", admin).await;
        let m = suffix();
        let runs = format!("bg52a_runs_{m}");
        let absent = format!("bg52a_absent_{m}");
        enabled_plugin(app, &runs).await;
        let (runs_key, absent_key) = (format!("plugin.{runs}.x"), format!("plugin.{absent}.x"));
        remove_keys_later(app, vec![runs_key.clone(), absent_key.clone()]);
        let front = item_on(app, one, &format!("BG52a front {m}"), admin, false).await;

        let stored = [
            ("site_name", json!(format!("BG52a One {m}"))),
            ("site_slogan", json!(format!("Slogan one {m}"))),
            ("site_mail", json!(format!("one-{m}@bg52a.example.test"))),
            ("site_front_page", json!(format!("/item/{front}"))),
            (runs_key.as_str(), json!({ "setting": format!("one {m}") })),
        ];
        let skipped = [
            (absent_key.as_str(), json!("never")),
            ("user_registration", json!(format!("open-{m}"))),
        ];
        let files: Vec<_> = stored
            .iter()
            .chain(skipped.iter())
            .map(|(key, value)| variable_file(key, value.clone()))
            .collect();
        let dir = config_dir(&files);

        let result = import_into(app, &one_name, dir.path()).await;

        let mut failures = Vec::new();
        if result.total() != stored.len() || result.skipped != skipped.len() {
            failures.push(format!("summary: {result:?}"));
        }
        for (key, value) in &stored {
            let own = own_value(app, one, key).await;
            if own.as_ref() != Some(value) {
                failures.push(format!("{key}: site one holds {own:?}, expected {value}"));
            }
        }
        for (key, _) in &skipped {
            if own_value(app, one, key).await.is_some() {
                failures.push(format!("{key}: stored on site one"));
            }
        }
        if !result
            .warnings
            .iter()
            .any(|w| w.contains("variable.user_registration.yml") && w.contains("network"))
        {
            failures.push(format!(
                "no warning names user_registration: {:?}",
                result.warnings
            ));
        }
        if !result
            .warnings
            .iter()
            .any(|w| w.contains(&format!("variable.{absent_key}.yml")) && w.contains(&absent))
        {
            failures.push(format!(
                "no warning names the plugin {absent}: {:?}",
                result.warnings
            ));
        }
        // Nothing of the file reached the network or site two.
        let values: Vec<serde_json::Value> = stored
            .iter()
            .chain(skipped.iter())
            .map(|(_, v)| v.clone())
            .collect();
        let elsewhere: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT tenant_id, key FROM site_config WHERE tenant_id <> $1 \
             AND (key = ANY($2) OR value = ANY($3))",
        )
        .bind(one)
        .bind(vec![runs_key.clone(), absent_key.clone()])
        .bind(&values)
        .fetch_all(&app.db)
        .await
        .expect("rows elsewhere");
        if !elsewhere.is_empty() {
            failures.push(format!(
                "written outside site one (network {DEFAULT_TENANT_ID}, two {two}): {elsewhere:?}"
            ));
        }

        // A second import changes nothing.
        let again = import_into(app, &one_name, dir.path()).await;
        if again.total() != 0 || again.unchanged != stored.len() {
            failures.push(format!("second import changed something: {again:?}"));
        }

        // The export holds the five, and imports back unchanged.
        let out = tempfile::tempdir().expect("export dir");
        export_from(app, &one_name, out.path()).await;
        for (key, _) in &stored {
            if !out.path().join(format!("variable.{key}.yml")).exists() {
                failures.push(format!("{key} not exported"));
            }
        }
        for (key, _) in &skipped {
            if out.path().join(format!("variable.{key}.yml")).exists() {
                failures.push(format!("{key} exported"));
            }
        }
        let reimported = import_into(app, &one_name, out.path()).await;
        if reimported.total() != 0 {
            failures.push(format!(
                "the export did not reimport unchanged: {reimported:?}"
            ));
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// A plugin enabled on the network but offered per site
/// (`site_choice`), enabled on site one only: its variable imports into
/// site one and is exported from it, and is skipped on site two naming the
/// plugin, in an import and in an export of a row site two holds.
#[test]
fn a_plugin_variable_follows_the_sites_own_plugin_choice() {
    use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
    run_test(async {
        // The app first: its build takes the same turn.
        let app = app();
        common::plugin_turns::plugin_status_turn(JOB_PLUGIN)
            .hold()
            .await;
        let (admin, _) = network_admin(app).await;
        let (_, one, one_name) = seed_site(app, "bg52a-choice1", admin).await;
        let (_, two, two_name) = seed_site(app, "bg52a-choice2", admin).await;
        let plugin = format!("bg52a_choice_{}", suffix());
        enabled_plugin(app, &plugin).await;
        {
            let (db, plugin) = (app.db.clone(), plugin.clone());
            defer_cleanup(move || async move {
                for sql in [
                    "DELETE FROM plugin_tenant WHERE plugin = $1",
                    "DELETE FROM plugin_site_policy WHERE plugin = $1",
                ] {
                    let _ = sqlx::query(sql).bind(&plugin).execute(&db).await;
                }
                let _ = site_plugins::reload(&db).await;
            });
        }
        site_plugins::set_policy(&app.db, &plugin, SitePolicy::SiteChoice)
            .await
            .expect("offer the plugin per site");
        site_plugins::set_for_site(&app.db, &one_name, &plugin, true)
            .await
            .expect("enable the plugin on site one");
        let key = format!("plugin.{plugin}.x");
        remove_keys_later(app, vec![key.clone()]);
        let dir = config_dir(&[variable_file(&key, json!("chosen"))]);

        let mut failures = Vec::new();
        let on_one = import_into(app, &one_name, dir.path()).await;
        if on_one.total() != 1 || own_value(app, one, &key).await != Some(json!("chosen")) {
            failures.push(format!(
                "site one did not take its plugin's variable: {on_one:?}"
            ));
        }
        let on_two = import_into(app, &two_name, dir.path()).await;
        if on_two.total() != 0
            || on_two.skipped != 1
            || !on_two.warnings.iter().any(|w| w.contains(&plugin))
            || own_value(app, two, &key).await.is_some()
        {
            failures.push(format!(
                "site two took a plugin it does not run: {on_two:?}"
            ));
        }

        let out = tempfile::tempdir().expect("export dir");
        export_from(app, &one_name, out.path()).await;
        if !out.path().join(format!("variable.{key}.yml")).exists() {
            failures.push("site one's plugin variable not exported".to_string());
        }
        // A row site two holds for a plugin it does not run (left from
        // before the plugin was switched off there) is not exported.
        SiteConfig::set_for_tenant(&app.db, &key, json!("left over"), two)
            .await
            .expect("site two's row");
        let out = tempfile::tempdir().expect("export dir");
        export_from(app, &two_name, out.path()).await;
        if out.path().join(format!("variable.{key}.yml")).exists() {
            failures.push("site two exported a plugin it does not run".to_string());
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// Site one's pages (its front page, an item, the 404 page, the sign in
/// page) show the name and slogan imported into it; site two's and the
/// network host's show the network's name, never site one's.
#[test]
fn a_sites_pages_show_its_own_name_and_slogan() {
    run_test(async {
        let app = app();
        ensure_item_type(app).await;
        let (admin, admin_name) = network_admin(app).await;
        let (host_one, one, one_name) = seed_site(app, "bg52a-name1", admin).await;
        let (host_two, two, _) = seed_site(app, "bg52a-name2", admin).await;
        let m = suffix();
        let (name, slogan) = (format!("BG52a Named {m}"), format!("Slogan named {m}"));
        let front = item_on(app, one, &format!("BG52a named front {m}"), admin, false).await;
        let other = item_on(app, one, &format!("BG52a named other {m}"), admin, false).await;
        let two_item = item_on(app, two, &format!("BG52a two item {m}"), admin, false).await;
        let dir = config_dir(&[
            variable_file("site_name", json!(name)),
            variable_file("site_slogan", json!(slogan)),
            variable_file("site_front_page", json!(format!("/item/{front}"))),
        ]);
        import_into(app, &one_name, dir.path()).await;
        let network_name = SiteConfig::site_name(&app.db).await.expect("network name");

        let one_cookies = login_as(app, &host_one, &admin_name).await;
        let two_cookies = login_as(app, &host_two, &admin_name).await;
        let network_cookies = login_as(app, NETWORK_HOST, &admin_name).await;
        let missing = format!("/bg52a-missing-{m}");
        let mut failures = Vec::new();

        for (what, path, cookies, status) in [
            (
                "front page",
                "/".to_string(),
                Some(one_cookies.as_str()),
                StatusCode::OK,
            ),
            (
                "item page",
                format!("/item/{other}"),
                Some(one_cookies.as_str()),
                StatusCode::OK,
            ),
            ("404 page", missing.clone(), None, StatusCode::NOT_FOUND),
            (
                "sign in page",
                "/user/login".to_string(),
                None,
                StatusCode::OK,
            ),
        ] {
            let (got, body) = page(app, &host_one, &path, cookies).await;
            if got != status {
                failures.push(format!("site one {what} {path}: {got}"));
            }
            for shown in [&name, &slogan] {
                if !body.contains(shown.as_str()) {
                    failures.push(format!("site one {what} {path} does not show {shown:?}"));
                }
            }
        }

        for (host, label, cookies, item_path) in [
            (
                host_two.as_str(),
                "site two",
                two_cookies.as_str(),
                format!("/item/{two_item}"),
            ),
            (
                NETWORK_HOST,
                "the network host",
                network_cookies.as_str(),
                "/user/login".to_string(),
            ),
        ] {
            for (path, cookies) in [
                ("/".to_string(), Some(cookies)),
                (item_path.clone(), Some(cookies)),
                (missing.clone(), None),
                ("/user/login".to_string(), None),
            ] {
                let (_, body) = page(app, host, &path, cookies).await;
                if body.contains(&name) || body.contains(&slogan) {
                    failures.push(format!("{label} {path} shows site one's name or slogan"));
                }
                if !body.contains(&network_name) {
                    failures.push(format!(
                        "{label} {path} does not show the network's name {network_name:?}"
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// Site one's `/` serves the front page imported into it, and a write to it
/// takes effect on the next request; site two, with none configured, serves
/// its own promoted items, never site one's front page nor the network's;
/// the network host never serves site one's.
#[test]
fn each_site_serves_its_own_front_page() {
    run_test(async {
        let app = app();
        ensure_item_type(app).await;
        let (admin, admin_name) = network_admin(app).await;
        let (host_one, one, one_name) = seed_site(app, "bg52a-front1", admin).await;
        let (host_two, two, _) = seed_site(app, "bg52a-front2", admin).await;
        let m = suffix();
        let first = format!("BG52a first front {m}");
        let second = format!("BG52a second front {m}");
        let promoted_two = format!("BG52a two promoted {m}");
        let first_id = item_on(app, one, &first, admin, false).await;
        let second_id = item_on(app, one, &second, admin, false).await;
        item_on(app, two, &promoted_two, admin, true).await;
        import_into(
            app,
            &one_name,
            config_dir(&[variable_file(
                "site_front_page",
                json!(format!("/item/{first_id}")),
            )])
            .path(),
        )
        .await;
        common::settle_cache_generations().await;

        let one_cookies = login_as(app, &host_one, &admin_name).await;
        let two_cookies = login_as(app, &host_two, &admin_name).await;
        let network_cookies = login_as(app, NETWORK_HOST, &admin_name).await;
        let mut failures = Vec::new();

        let (status, body) = page(app, &host_one, "/", Some(&one_cookies)).await;
        if status != StatusCode::OK || !body.contains(&first) {
            failures.push(format!("site one's / is not its front page: {status}"));
        }
        let (status, body) = page(app, &host_two, "/", Some(&two_cookies)).await;
        if status != StatusCode::OK || !body.contains(&promoted_two) {
            failures.push(format!(
                "site two's / does not list its own promoted item: {status}"
            ));
        }
        if body.contains(&first) {
            failures.push("site two's / serves site one's front page".to_string());
        }
        let (_, body) = page(app, NETWORK_HOST, "/", Some(&network_cookies)).await;
        if body.contains(&first) || body.contains(&promoted_two) {
            failures.push("the network host's / serves a site's front page".to_string());
        }

        // A write to site one's front page takes effect on the next request
        // once the write's cache generation bump has landed.
        SiteConfig::set_for_tenant(
            &app.db,
            "site_front_page",
            json!(format!("/item/{second_id}")),
            one,
        )
        .await
        .expect("set site one's front page");
        common::settle_cache_generations().await;
        let (status, body) = page(app, &host_one, "/", Some(&one_cookies)).await;
        if status != StatusCode::OK || !body.contains(&second) || body.contains(&first) {
            failures.push(format!("site one's / did not follow the write: {status}"));
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// A plugin variable imported into site one is what the plugin reads there
/// through the `variables` host interface; on site two, which holds none,
/// it reads the network's.
#[test]
fn a_plugin_reads_its_sites_own_settings() {
    run_test(async {
        // The app first: its build takes the same turn.
        let app = app();
        common::plugin_turns::plugin_status_turn(JOB_PLUGIN)
            .hold()
            .await;
        ensure_item_type(app).await;
        let (admin, _) = network_admin(app).await;
        let (_, one, one_name) = seed_site(app, "bg52a-var1", admin).await;
        let (_, two, _) = seed_site(app, "bg52a-var2", admin).await;
        enabled_plugin(app, JOB_PLUGIN).await;
        let step_key = format!("plugin.{JOB_PLUGIN}.step");
        let answer_key = format!("plugin.{JOB_PLUGIN}.cron_result");
        remove_keys_later(app, vec![step_key.clone(), answer_key.clone()]);
        let m = suffix();
        let (one_nonce, network_nonce) = (format!("one-{m}"), format!("network-{m}"));
        // The plugin runs whatever step it reads; an unknown `op` only
        // answers with the step's nonce.
        let step = |nonce: &str| json!(json!({ "nonce": nonce, "op": "read" }).to_string());
        SiteConfig::set_for_tenant(&app.db, &step_key, step(&network_nonce), DEFAULT_TENANT_ID)
            .await
            .expect("the network's step");
        let result = import_into(
            app,
            &one_name,
            config_dir(&[variable_file(&step_key, step(&one_nonce))]).path(),
        )
        .await;
        assert_eq!(result.total(), 1, "site one's step imported: {result:?}");

        let answer_on = |tenant: Uuid| {
            let db = app.db.clone();
            let answer_key = answer_key.clone();
            async move {
                let stored = SiteConfig::get_own_for_tenant(&db, &answer_key, tenant)
                    .await
                    .expect("read an answer");
                stored.and_then(|v| {
                    v.as_str()
                        .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
                })
            }
        };
        let cron = app.state.cron();
        for tenant in [one, two] {
            let ran = tenant_scope::scope(
                scope_of(tenant),
                cron.dispatch_background_tap("tap_cron", JOB_PLUGIN, "{}"),
            )
            .await;
            assert!(ran.is_some(), "tap_cron was dispatched on {tenant}");
        }
        let one_answer = answer_on(one).await.expect("site one answered");
        let two_answer = answer_on(two).await.expect("site two answered");
        assert_eq!(
            one_answer["nonce"],
            json!(one_nonce),
            "site one read its own step"
        );
        assert_eq!(
            two_answer["nonce"],
            json!(network_nonce),
            "site two read the network's step"
        );
    });
}

/// Mail queued from a request on site one (a password reset) names site one
/// in its sender name and subject.
#[test]
fn mail_from_a_site_request_names_the_site() {
    run_test(async {
        let fixture = fixture();
        let app = &fixture.app;
        ensure_item_type(app).await;
        let (admin, _) = network_admin(app).await;
        let (host_one, one, one_name) = seed_site(app, "bg52a-mail1", admin).await;
        let m = suffix();
        let name = format!("BG52a Mail {m}");
        import_into(
            app,
            &one_name,
            config_dir(&[variable_file("site_name", json!(name))]).path(),
        )
        .await;
        let reader = format!("bg52a_reader_{m}");
        let email = format!("{reader}@bg52a.example.test");
        app.create_test_user(&reader, PASSWORD, &email).await;
        // The reader is an account of site one: the reset finds it there only.
        app.put_account_on_host(&reader, &host_one).await;
        {
            let db = app.db.clone();
            let email = email.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM mail_outbox WHERE recipient = $1")
                    .bind(&email)
                    .execute(&db)
                    .await;
                let _ = sqlx::query("DELETE FROM users WHERE mail = $1")
                    .bind(&email)
                    .execute(&db)
                    .await;
            });
        }
        let ip = common::test_ip_for(&format!("bg52a-reset-{m}"));
        let limiter = app.state.rate_limiter();
        limiter.reset("recovery", &ip).await.ok();
        limiter
            .reset("recovery", &format!("password-reset:{ip}"))
            .await
            .ok();
        limiter
            .reset("reset_mail", &reset_mail_key(one, &email))
            .await
            .ok();

        let response = app
            .request(
                Request::post("/user/password-reset")
                    .header(header::HOST, &host_one)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-forwarded-for", &ip)
                    .body(Body::from(json!({ "email": email }).to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);

        let mut found = Vec::new();
        for _ in 0..50 {
            app.deliver_mail_to(&[&email]).await;
            found = fixture
                .sink
                .messages()
                .into_iter()
                .filter(|m| m.recipients.iter().any(|r| r == &email))
                .collect::<Vec<_>>();
            if !found.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(!found.is_empty(), "the reset mail must reach the sink");
        let data = &found[0].data;
        let from = data
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("from:"))
            .unwrap_or_default();
        assert!(from.contains(&name), "the sender names site one: {from:?}");
        let subject = data
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("subject:"))
            .unwrap_or_default();
        assert!(
            subject.contains(&name),
            "the subject names site one: {subject:?}"
        );
    });
}
