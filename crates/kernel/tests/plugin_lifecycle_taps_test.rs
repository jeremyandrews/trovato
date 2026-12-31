#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B611a: the plugin lifecycle taps (`tap_enable`, `tap_disable`,
//! `tap_uninstall`) and the category tag taps (`tap_categories_term_*`) are
//! called, once, at the moment the contract names, on every path that
//! performs the action.
//!
//! `plugins/test_lifecycle_taps` records each call in its variables (per
//! site): `lifecycle`, the lifecycle taps in order, and `t.<id>`, each
//! category tag tap for that tag with its payload and whether the write had
//! committed when the tap ran. `fail_<tap>` makes a lifecycle tap return
//! `Err`.
//!
//! The lifecycle tests change the fixture's `plugin_status` row and its
//! network variables, so each takes `SiteLock("plugin_test_lifecycle_taps")`
//! and puts the row back as a fresh, disabled install. The tag tests own
//! their category and tags, and read only their own tags' records; they take
//! the same lock, since building an app (as some tests here do) connects the
//! process's category tag taps to that app's plugins.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{SiteLock, TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::models::tenant::{DEFAULT_TENANT_ID, Tenant};
use trovato_kernel::models::{CreateTag, SiteConfig, UpdateTag};
use trovato_kernel::plugin::lifecycle::{self, LifecycleError};
use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
use trovato_kernel::plugin::{PluginConfig, PluginRuntime, status};
use trovato_kernel::tap::{RequestServices, TapDispatcher, TapRegistry};
use uuid::Uuid;

const PLUGIN: &str = "test_lifecycle_taps";

static FIXTURE: SiteLock = SiteLock::new("plugin_test_lifecycle_taps");

// =============================================================================
// Helpers
// =============================================================================

/// The directory this file's app finds plugins in: a copy of the fixture
/// alone, so starting the app installs no other plugin in the shared
/// database.
fn fixture_plugins_dir() -> std::path::PathBuf {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let source = common::project_root().join("plugins").join(PLUGIN);
        let target = dir.path().join(PLUGIN);
        std::fs::create_dir_all(target.join("migrations")).unwrap();
        for file in [
            format!("{PLUGIN}.info.toml"),
            format!("{PLUGIN}.wasm"),
            "migrations/001_tlt_schema.sql".to_string(),
        ] {
            std::fs::copy(source.join(&file), target.join(&file)).unwrap_or_else(|e| {
                panic!("copy {file}: {e} (build the fixture: ./scripts/ci-build-plugins.sh)")
            });
        }
        dir
    })
    .path()
    .to_path_buf()
}

/// An app over the shared database whose plugins directory holds the
/// fixture: the shared app discovers no plugins.
async fn shared_app() -> &'static TestApp {
    capture_warnings();
    static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        let dir = fixture_plugins_dir();
        std::thread::spawn(move || {
            handle.block_on(TestApp::with_config(move |config| {
                config.plugins_dirs = vec![dir];
            }))
        })
        .join()
        .expect("app init thread panicked")
    })
}

/// A `host` mode app over the shared database with the fixture on its
/// plugin search path.
async fn host_app() -> &'static TestApp {
    static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        let dir = fixture_plugins_dir();
        std::thread::spawn(move || {
            handle.block_on(TestApp::with_config(move |config| {
                config.plugins_dirs = vec![dir];
                config.runtime.tenant_resolution =
                    trovato_kernel::middleware::TenantResolution::Host;
                config.runtime.network_host = Some("lifecycle-network.test".to_string());
                config.runtime.base_domain = Some("lifecycle.test".to_string());
                config.database_max_connections = 8;
            }))
        })
        .join()
        .expect("host app init thread panicked")
    })
}

/// The configuration of an app that finds the fixture, as a CLI command run
/// in the repository would load it.
fn fixture_config() -> trovato_kernel::config::Config {
    let root = common::project_root();
    let mut config = trovato_kernel::config::Config::from_env().unwrap();
    config.plugins_dirs = vec![fixture_plugins_dir()];
    config.templates_dirs = vec![root.join("templates")];
    config.runtime.static_dirs = vec![root.join("static")];
    config.database_max_connections = 4;
    config
}

/// The fixture's recorded variable `name` on `tenant`, as JSON.
async fn recorded(app: &TestApp, tenant: Uuid, name: &str) -> Value {
    let key = format!("plugin.{PLUGIN}.{name}");
    match SiteConfig::get_for_tenant(&app.db, &key, tenant)
        .await
        .unwrap()
    {
        Some(Value::String(raw)) => serde_json::from_str(&raw).unwrap(),
        Some(other) => other,
        None => json!([]),
    }
}

/// The lifecycle taps the fixture recorded on the network's own site.
async fn lifecycle_calls(app: &TestApp) -> Value {
    recorded(app, DEFAULT_TENANT_ID, "lifecycle").await
}

/// Set the fixture's variable `name` on the network's own site.
async fn set_variable(app: &TestApp, name: &str, value: &str) {
    SiteConfig::set_for_tenant(
        &app.db,
        &format!("plugin.{PLUGIN}.{name}"),
        Value::String(value.to_string()),
        DEFAULT_TENANT_ID,
    )
    .await
    .unwrap();
}

/// The fixture's status row and every variable it holds, on any site: what
/// a failed assertion on its recorded calls prints.
async fn fixture_state(app: &TestApp) -> String {
    let status: Option<(i16, bool)> =
        sqlx::query_as("SELECT status, tap_install_called FROM plugin_status WHERE name = $1")
            .bind(PLUGIN)
            .fetch_optional(&app.db)
            .await
            .unwrap();
    let variables: Vec<(String, Uuid, Value)> = sqlx::query_as(
        "SELECT key, tenant_id, value FROM site_config WHERE key LIKE $1 ORDER BY key, tenant_id",
    )
    .bind(format!("plugin.{PLUGIN}.%"))
    .fetch_all(&app.db)
    .await
    .unwrap();
    format!(
        "status (status, tap_install_called): {status:?}; variables: {variables:?}; \
         kernel warnings: {:#?}",
        kernel_warnings()
    )
}

/// The kernel's warnings and errors, from any thread, since [`capture_warnings`].
static WARNINGS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Collect every kernel warning and error this process logs, background
/// tasks' included, so a failed assertion can print what the servers said.
fn capture_warnings() {
    use tracing_subscriber::layer::SubscriberExt;
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let _ =
            tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Warnings));
    });
}

fn kernel_warnings() -> Vec<String> {
    WARNINGS.lock().unwrap().clone()
}

struct Warnings;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let meta = event.metadata();
        if *meta.level() > tracing::Level::WARN || !meta.target().starts_with("trovato_kernel") {
            return;
        }
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        WARNINGS
            .lock()
            .unwrap()
            .push(format!("{} {}:{}", meta.level(), meta.target(), fields.0));
    }
}

struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

async fn stored_status(app: &TestApp) -> Option<i16> {
    sqlx::query_scalar("SELECT status FROM plugin_status WHERE name = $1")
        .bind(PLUGIN)
        .fetch_optional(&app.db)
        .await
        .unwrap()
}

/// Forget the fixture's install and its variables, and install it afresh,
/// disabled, as a start that finds it on disk does.
async fn fresh_install(db: &sqlx::PgPool) {
    for sql in [
        "DELETE FROM plugin_status WHERE name = $1",
        "DELETE FROM plugin_migration WHERE plugin = $1",
        "DELETE FROM plugin_tenant WHERE plugin = $1",
        "DELETE FROM plugin_site_policy WHERE plugin = $1",
    ] {
        sqlx::query(sql).bind(PLUGIN).execute(db).await.unwrap();
    }
    sqlx::query("DELETE FROM site_config WHERE key LIKE $1 AND key NOT LIKE $2")
        .bind(format!("plugin.{PLUGIN}.%"))
        .bind(format!("plugin.{PLUGIN}.t.%"))
        .execute(db)
        .await
        .unwrap();
    sqlx::query("DROP TABLE IF EXISTS tlt_marker")
        .execute(db)
        .await
        .unwrap();
    status::auto_install_new_plugins(db, &[(PLUGIN, "0.107.0", false)])
        .await
        .unwrap();
    site_plugins::reload(db).await.unwrap();
}

/// Take the fixture for this test: a fresh, disabled install now, and again
/// when the test ends.
async fn own_fixture(app: &TestApp) {
    FIXTURE.hold().await;
    let db = app.db.clone();
    defer_cleanup(move || async move { fresh_install(&db).await });
    fresh_install(&app.db).await;
}

async fn text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn admin_page(app: &TestApp, cookies: &str, path: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {path}");
    text(response).await
}

/// Post the plugin listing's form with `action=plugin` as an admin, and
/// return the listing shown after.
async fn admin_toggle(app: &TestApp, cookies: &str, action: &str) -> String {
    let listing = admin_page(app, cookies, "/admin/plugins").await;
    let fields = common::form_fields(&listing, "plugin_toggle_form");
    let response = app
        .request_with_cookies(
            Request::post("/admin/plugins/toggle")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("{fields}&{action}={PLUGIN}")))
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "toggle {action}");
    admin_page(app, cookies, "/admin/plugins").await
}

// =============================================================================
// Lifecycle
// =============================================================================

/// Enabling from the admin calls `tap_install` (a first enable) then
/// `tap_enable`, once; disabling calls `tap_disable` once, before the status
/// is stored. Enabling an enabled plugin calls nothing.
#[test]
fn admin_enable_and_disable_call_their_taps_once() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        let cookies = common::owned_login(app, "lifecycle_admin", true).await.1;

        let listing = admin_page(app, &cookies, "/admin/plugins").await;
        assert!(
            !listing.contains(&format!("act-uninstall-{PLUGIN}")),
            "a plugin never enabled has nothing to uninstall"
        );
        admin_toggle(app, &cookies, "enable").await;
        assert_eq!(stored_status(app).await, Some(status::STATUS_ENABLED));
        assert_eq!(lifecycle_calls(app).await, json!(["install", "enable"]));
        let table: Option<String> = sqlx::query_scalar("SELECT to_regclass('tlt_marker')::text")
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(
            table.is_some(),
            "the enable ran the plugin's migrations first"
        );

        // Already enabled: nothing changes, nothing is called.
        lifecycle::enable(&app.state, PLUGIN).await.unwrap();
        assert_eq!(lifecycle_calls(app).await, json!(["install", "enable"]));

        let listing = admin_toggle(app, &cookies, "disable").await;
        assert_eq!(stored_status(app).await, Some(status::STATUS_DISABLED));
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable", "disable"])
        );
        assert!(
            listing.contains(&format!("act-uninstall-{PLUGIN}")),
            "a disabled plugin that was set up offers Uninstall"
        );
    });
}

/// `trovato plugin enable|disable` calls the same taps through the same
/// path; a second enable is not a first enable, so `tap_install` runs once.
#[test]
fn cli_enable_and_disable_call_their_taps_once() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;

        trovato_kernel::plugin::cli::cmd_plugin_enable(&app.state, PLUGIN)
            .await
            .unwrap();
        trovato_kernel::plugin::cli::cmd_plugin_disable(&app.state, app.state.slots(), PLUGIN)
            .await
            .unwrap();
        trovato_kernel::plugin::cli::cmd_plugin_enable(&app.state, PLUGIN)
            .await
            .unwrap();
        assert_eq!(stored_status(app).await, Some(status::STATUS_ENABLED));
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable", "disable", "enable"])
        );
    });
}

/// The lifecycle lock takes no connection from the pool: on a server whose
/// pool holds a single connection, an enable's own queries and the taps' host
/// calls still get it, so every tap runs and records its call.
#[test]
fn the_lifecycle_lock_leaves_the_pool_to_the_action_and_its_taps() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        let one = TestApp::with_config(|c| {
            c.plugins_dirs = vec![fixture_plugins_dir()];
            c.database_max_connections = 1;
        })
        .await;

        let outcome = lifecycle::enable(&one.state, PLUGIN).await.unwrap();
        assert!(outcome.changed);
        assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
        let outcome = lifecycle::disable(&one.state, PLUGIN).await.unwrap();
        assert!(outcome.changed);
        assert_eq!(stored_status(app).await, Some(status::STATUS_DISABLED));
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable", "disable"]),
            "{}",
            fixture_state(app).await
        );
    });
}

/// An `Err` from `tap_enable` leaves the plugin disabled and the admin shows
/// the reason; an `Err` from `tap_disable` is shown and the plugin is
/// disabled anyway.
#[test]
fn a_failing_enable_stays_disabled_and_a_failing_disable_still_disables() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        let cookies = common::owned_login(app, "lifecycle_fail", true).await.1;

        set_variable(app, "fail_enable", "the widget server is unreachable").await;
        let listing = admin_toggle(app, &cookies, "enable").await;
        assert_eq!(stored_status(app).await, Some(status::STATUS_DISABLED));
        assert!(
            listing.contains("the widget server is unreachable"),
            "the admin shows the plugin's reason"
        );
        assert_eq!(lifecycle_calls(app).await, json!(["install", "enable"]));
        match lifecycle::enable(&app.state, PLUGIN).await {
            Err(LifecycleError::EnableFailed { reason, .. }) => {
                assert_eq!(reason, "the widget server is unreachable");
            }
            other => panic!("expected the enable to fail: {other:?}"),
        }
        assert_eq!(stored_status(app).await, Some(status::STATUS_DISABLED));

        set_variable(app, "fail_enable", "").await;
        set_variable(app, "fail_disable", "could not stop the poller").await;
        lifecycle::enable(&app.state, PLUGIN).await.unwrap();
        let listing = admin_toggle(app, &cookies, "disable").await;
        assert_eq!(stored_status(app).await, Some(status::STATUS_DISABLED));
        assert!(
            listing.contains("could not stop the poller"),
            "the admin shows the failed tap_disable"
        );
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable", "enable", "enable", "disable"])
        );
    });
}

async fn own_table_exists(app: &TestApp) -> bool {
    sqlx::query_scalar::<_, Option<String>>("SELECT to_regclass('tlt_marker')::text")
        .fetch_one(&app.db)
        .await
        .unwrap()
        .is_some()
}

async fn applied_migrations(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM plugin_migration WHERE plugin = $1")
        .bind(PLUGIN)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The fixture's variable `name` on the network's own site, as stored.
async fn variable(app: &TestApp, name: &str) -> Option<String> {
    match SiteConfig::get_for_tenant(
        &app.db,
        &format!("plugin.{PLUGIN}.{name}"),
        DEFAULT_TENANT_ID,
    )
    .await
    .unwrap()
    {
        Some(Value::String(raw)) => Some(raw),
        Some(other) => Some(other.to_string()),
        None => None,
    }
}

/// Uninstall is refused while the plugin is enabled; once disabled it calls
/// `tap_uninstall` once, while the plugin's table still exists, then drops
/// the table and forgets its migrations. The plugin stays installed and
/// disabled with nothing left to uninstall (no Uninstall button, a second
/// uninstall calls nothing), and its next enable sets it up afresh.
#[test]
fn uninstall_is_refused_while_enabled_then_calls_tap_uninstall_once() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;

        lifecycle::enable(&app.state, PLUGIN).await.unwrap();
        assert_eq!(
            variable(app, "enable_table").await.as_deref(),
            Some("present"),
            "tap_enable ran after the migrations"
        );
        match lifecycle::uninstall(&app.state, PLUGIN).await {
            Err(LifecycleError::Refused(reason)) => assert!(reason.contains("disable it")),
            other => panic!("uninstall of an enabled plugin must be refused: {other:?}"),
        }
        assert!(
            trovato_kernel::plugin::cli::cmd_plugin_uninstall(&app.state, PLUGIN)
                .await
                .is_err()
        );
        assert_eq!(lifecycle_calls(app).await, json!(["install", "enable"]));

        lifecycle::disable(&app.state, PLUGIN).await.unwrap();
        let cookies = common::owned_login(app, "lifecycle_uninstall", true)
            .await
            .1;
        let listing = admin_toggle(app, &cookies, "uninstall").await;
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable", "disable", "uninstall"])
        );
        assert_eq!(
            variable(app, "uninstall_table").await.as_deref(),
            Some("present"),
            "tap_uninstall ran before the kernel dropped the table"
        );
        assert_eq!(
            stored_status(app).await,
            Some(status::STATUS_DISABLED),
            "the plugin stays installed, disabled"
        );
        assert!(!status::tap_install_called(&app.db, PLUGIN).await.unwrap());
        assert!(!own_table_exists(app).await, "its table was dropped");
        assert_eq!(
            applied_migrations(app).await,
            0,
            "its migrations were forgotten"
        );
        assert!(
            !listing.contains(&format!("act-uninstall-{PLUGIN}")),
            "nothing is left to uninstall"
        );

        // Nothing left to uninstall: nothing is called.
        let again = lifecycle::uninstall(&app.state, PLUGIN).await.unwrap();
        assert!(!again.changed);
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable", "disable", "uninstall"])
        );

        // Its next enable sets it up afresh.
        lifecycle::enable(&app.state, PLUGIN).await.unwrap();
        assert_eq!(
            lifecycle_calls(app).await,
            json!([
                "install",
                "enable",
                "disable",
                "uninstall",
                "install",
                "enable"
            ])
        );
        assert!(own_table_exists(app).await, "its migrations ran again");
    });
}

/// An `Err` from `tap_uninstall` is reported and the uninstall completes.
#[test]
fn a_failing_uninstall_still_uninstalls() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        lifecycle::enable(&app.state, PLUGIN).await.unwrap();
        lifecycle::disable(&app.state, PLUGIN).await.unwrap();
        set_variable(app, "fail_uninstall", "the archive is read only").await;

        let outcome = lifecycle::uninstall(&app.state, PLUGIN).await.unwrap();
        assert!(outcome.changed);
        assert_eq!(
            outcome.warnings,
            vec!["the archive is read only".to_string()]
        );
        assert!(!own_table_exists(app).await, "its table was dropped anyway");
        assert_eq!(applied_migrations(app).await, 0);
    });
}

/// An uninstall whose applied migration can no longer be read is refused
/// before anything runs: the tables it created are not known.
#[test]
fn an_uninstall_that_cannot_know_its_tables_is_refused_before_its_tap() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        lifecycle::enable(&app.state, PLUGIN).await.unwrap();
        lifecycle::disable(&app.state, PLUGIN).await.unwrap();
        sqlx::query(
            "INSERT INTO plugin_migration (plugin, migration, applied_at) VALUES ($1, 'migrations/999_gone.sql', 0)",
        )
        .bind(PLUGIN)
        .execute(&app.db)
        .await
        .unwrap();

        match lifecycle::uninstall(&app.state, PLUGIN).await {
            Err(LifecycleError::Refused(reason)) => {
                assert!(reason.contains("999_gone.sql"), "{reason}");
            }
            other => panic!("expected a refusal: {other:?}"),
        }
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable", "disable"]),
            "tap_uninstall was not called"
        );
        assert!(own_table_exists(app).await, "nothing was dropped");
    });
}

/// Two enables at once (two administrators, a CLI and the admin) run the
/// plugin's taps once: the second waits for the first, then finds it enabled.
#[test]
fn two_enables_at_once_call_the_taps_once() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        let (first, second) = tokio::join!(
            lifecycle::enable(&app.state, PLUGIN),
            lifecycle::enable(&app.state, PLUGIN)
        );
        let changed = [first.unwrap().changed, second.unwrap().changed];
        assert_eq!(changed.iter().filter(|c| **c).count(), 1, "{changed:?}");
        assert_eq!(lifecycle_calls(app).await, json!(["install", "enable"]));
    });
}

/// Enabling and disabling on one site calls `tap_enable` and `tap_disable`
/// on that site alone, in its scope: the network's own site records nothing
/// more.
#[test]
fn per_site_enable_and_disable_call_their_taps_on_that_site_only() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        lifecycle::enable(&app.state, PLUGIN).await.unwrap();
        site_plugins::set_policy(&app.db, PLUGIN, SitePolicy::OperatorAssigned)
            .await
            .unwrap();

        let machine = format!("lifecycle-{}", &Uuid::now_v7().simple().to_string()[20..]);
        let site = Tenant::create(&app.db, "Lifecycle site", &machine)
            .await
            .unwrap()
            .id;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM plugin_tenant WHERE tenant_id = $1",
                "DELETE FROM user_tenant_role WHERE tenant_id = $1",
                "DELETE FROM user_tenant WHERE tenant_id = $1",
                "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
                "DELETE FROM roles WHERE tenant_id = $1",
                "DELETE FROM site_config WHERE tenant_id = $1",
                "DELETE FROM tenant WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(site).execute(&db).await;
            }
            let _ = site_plugins::reload(&db).await;
        });

        let menus: Vec<_> = app.state.menu_registry().all().cloned().collect();
        let outcome = lifecycle::enable_on_site(
            &app.state,
            &machine,
            PLUGIN,
            &menus,
            &app.state.plugin_route_skips(),
        )
        .await
        .unwrap();
        assert!(outcome.changed);
        // A site reads the network's value of a variable it has not set, so
        // the site's record starts from the network's: one call more.
        assert_eq!(
            recorded(app, site, "lifecycle").await,
            json!(["install", "enable", "enable"])
        );

        // Already enabled there: nothing is called.
        lifecycle::enable_on_site(
            &app.state,
            &machine,
            PLUGIN,
            &menus,
            &app.state.plugin_route_skips(),
        )
        .await
        .unwrap();
        lifecycle::disable_on_site(&app.state, &machine, PLUGIN)
            .await
            .unwrap();
        assert_eq!(
            recorded(app, site, "lifecycle").await,
            json!(["install", "enable", "enable", "disable"])
        );
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable"]),
            "the network's own site saw only its own enable"
        );

        // A site that chose the plugin itself, then the operator enabling it
        // there: only who enabled it changes, so nothing is called, and a
        // failing tap_enable cannot switch off a plugin that runs.
        site_plugins::set_policy(&app.db, PLUGIN, SitePolicy::SiteChoice)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO plugin_tenant (plugin, tenant_id, enabled, set_by, updated_at) \
             VALUES ($1, $2, TRUE, 'site', 0) \
             ON CONFLICT (plugin, tenant_id) DO UPDATE SET enabled = TRUE, set_by = 'site'",
        )
        .bind(PLUGIN)
        .bind(site)
        .execute(&app.db)
        .await
        .unwrap();
        site_plugins::reload(&app.db).await.unwrap();
        assert!(site_plugins::active_on(site, PLUGIN));
        SiteConfig::set_for_tenant(
            &app.db,
            &format!("plugin.{PLUGIN}.fail_enable"),
            Value::String("no".to_string()),
            site,
        )
        .await
        .unwrap();
        let outcome = lifecycle::enable_on_site(
            &app.state,
            &machine,
            PLUGIN,
            &menus,
            &app.state.plugin_route_skips(),
        )
        .await
        .unwrap();
        assert!(outcome.changed, "who enabled it changed");
        assert_eq!(
            recorded(app, site, "lifecycle").await,
            json!(["install", "enable", "enable", "disable"]),
            "nothing was called"
        );
        assert!(site_plugins::active_on(site, PLUGIN), "it still runs there");
    });
}

/// In `host` mode a change of the plugin's site policy calls `tap_disable`
/// on each site the change stops it running on and `tap_enable` on each it
/// starts running on.
#[test]
fn a_policy_change_calls_the_taps_where_it_starts_and_stops_the_plugin() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        let host = host_app().await;
        // Offered by the operator only, and assigned nowhere: enabling it
        // runs it nowhere, so no tap_enable is called.
        site_plugins::set_policy(&host.db, PLUGIN, SitePolicy::OperatorAssigned)
            .await
            .unwrap();
        lifecycle::enable(&host.state, PLUGIN).await.unwrap();
        assert_eq!(lifecycle_calls(host).await, json!(["install"]));

        let machine = format!("policy-{}", &Uuid::now_v7().simple().to_string()[20..]);
        let site = Tenant::create(&host.db, "Policy site", &machine)
            .await
            .unwrap()
            .id;
        let db = host.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM plugin_tenant WHERE tenant_id = $1",
                "DELETE FROM user_tenant_role WHERE tenant_id = $1",
                "DELETE FROM user_tenant WHERE tenant_id = $1",
                "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
                "DELETE FROM roles WHERE tenant_id = $1",
                "DELETE FROM site_config WHERE tenant_id = $1",
                "DELETE FROM tenant WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(site).execute(&db).await;
            }
            let _ = site_plugins::reload(&db).await;
        });
        let menus: Vec<_> = host.state.menu_registry().all().cloned().collect();
        lifecycle::enable_on_site(
            &host.state,
            &machine,
            PLUGIN,
            &menus,
            &host.state.plugin_route_skips(),
        )
        .await
        .unwrap();
        assert_eq!(
            recorded(host, site, "lifecycle").await,
            json!(["install", "enable"])
        );

        // Network only: the site loses it, the network host gains it.
        let (changed, warnings) =
            lifecycle::set_policy(&host.state, PLUGIN, SitePolicy::NetworkOnly)
                .await
                .unwrap();
        assert!(changed);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            recorded(host, site, "lifecycle").await,
            json!(["install", "enable", "disable"])
        );
        assert_eq!(lifecycle_calls(host).await, json!(["install", "enable"]));

        // Back: the site gains it again, the network host loses it.
        lifecycle::set_policy(&host.state, PLUGIN, SitePolicy::OperatorAssigned)
            .await
            .unwrap();
        assert_eq!(
            recorded(host, site, "lifecycle").await,
            json!(["install", "enable", "disable", "enable"])
        );
        assert_eq!(
            lifecycle_calls(host).await,
            json!(["install", "enable", "disable"])
        );
    });
}

// =============================================================================
// Category tags
// =============================================================================

/// Take the fixture's lock and dispatch the category tag taps to the
/// fixture in this process: the shared app loaded only the plugins enabled
/// at its start, and an app another test built may have connected its own.
async fn connect_fixture(app: &TestApp) {
    FIXTURE.hold().await;
    static RUNTIME: tokio::sync::OnceCell<Arc<PluginRuntime>> = tokio::sync::OnceCell::const_new();
    let runtime = RUNTIME
        .get_or_init(|| async {
            let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
            runtime
                .load_plugin(&fixture_plugins_dir().join(PLUGIN))
                .expect("build the fixture first: ./scripts/ci-build-plugins.sh");
            Arc::new(runtime)
        })
        .await
        .clone();
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(runtime);
    trovato_kernel::gather::term_taps::connect(dispatcher, services);
}

/// Dispatch the category tag taps to no plugin in this process, so a test
/// sees only the calls its own code connects.
fn connect_nothing(app: &TestApp) {
    let runtime = Arc::new(PluginRuntime::new(&PluginConfig::default()).unwrap());
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(runtime);
    trovato_kernel::gather::term_taps::connect(dispatcher, services);
}

/// A category of this test's own, removed with its tags when it ends.
async fn own_category(app: &TestApp, hierarchy: i16) -> String {
    let id = format!("tlt_{}", &Uuid::now_v7().simple().to_string()[16..]);
    sqlx::query("INSERT INTO category (id, label, hierarchy, weight) VALUES ($1, 'Taps', $2, 0)")
        .bind(&id)
        .bind(hierarchy)
        .execute(&app.db)
        .await
        .unwrap();
    let (db, owned) = (app.db.clone(), id.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query(
            "DELETE FROM site_config WHERE key IN (SELECT 'plugin.test_lifecycle_taps.t.' || replace(id::text, '-', '') FROM category_tag_rows WHERE category_id = $1)",
        )
        .bind(&owned)
        .execute(&db)
        .await;
        let _ = sqlx::query("DELETE FROM item WHERE category_id = $1")
            .bind(&owned)
            .execute(&db)
            .await;
        let _ = sqlx::query("DELETE FROM category WHERE id = $1")
            .bind(&owned)
            .execute(&db)
            .await;
    });
    id
}

/// Forget the records of a tag this test deleted.
fn forget_term(app: &TestApp, id: Uuid) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
            .bind(format!("plugin.{PLUGIN}.t.{}", id.simple()))
            .execute(&db)
            .await;
    });
}

async fn term_calls(app: &TestApp, id: Uuid) -> Vec<Value> {
    recorded(app, DEFAULT_TENANT_ID, &format!("t.{}", id.simple()))
        .await
        .as_array()
        .cloned()
        .unwrap()
}

/// The taps recorded for `id`, by name, each checked to have run after its
/// write committed.
async fn term_taps(app: &TestApp, id: Uuid) -> Vec<String> {
    term_calls(app, id)
        .await
        .iter()
        .map(|call| {
            assert_eq!(call["committed"], json!(true), "ran before commit: {call}");
            call["tap"].as_str().unwrap().to_string()
        })
        .collect()
}

async fn tag_id_by_label(app: &TestApp, category: &str, label: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM category_tag_rows WHERE category_id = $1 AND label = $2")
        .bind(category)
        .bind(label)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// From the categories admin: create, edit (label and parent, one change)
/// and delete each call their tap once, after the commit, with the tag as
/// it was stored.
#[test]
fn admin_tag_writes_call_the_category_taps_once() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;
        connect_fixture(app).await;
        let category = own_category(app, 1).await;
        let parent = app
            .state
            .categories()
            .create_tag(CreateTag {
                category_id: category.clone(),
                label: "Parent".to_string(),
                description: None,
                slug: None,
                weight: None,
                parent_ids: None,
            })
            .await
            .unwrap();
        let cookies = common::owned_login(app, "tag_taps_admin", true).await.1;

        let add = format!("/admin/structure/categories/{category}/tags/add");
        let form = admin_page(app, &cookies, &add).await;
        let fields = common::form_fields(&form, "category_tag_form");
        let response = app
            .request_with_cookies(
                Request::post(&add)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!("{fields}&label=Rust&weight=3")))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "add tag");
        let id = tag_id_by_label(app, &category, "Rust").await;
        assert_eq!(term_taps(app, id).await, vec!["insert"]);
        let term = &term_calls(app, id).await[0]["term"];
        assert_eq!(term["id"], json!(id.to_string()));
        assert_eq!(term["category"], json!(category));
        assert_eq!(term["label"], json!("Rust"));
        assert_eq!(term["slug"], json!("rust"));
        assert_eq!(term["weight"], json!(3));
        assert_eq!(term["parent_ids"], json!([]));
        assert_eq!(term["tenant"], json!(DEFAULT_TENANT_ID.to_string()));

        let edit = format!("/admin/structure/tags/{id}/edit");
        let form = admin_page(app, &cookies, &edit).await;
        let fields = common::form_fields(&form, "category_tag_form");
        let response = app
            .request_with_cookies(
                Request::post(&edit)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "{fields}&label=Rust+lang&weight=3&slug=rust&parent_id={}",
                        parent.id
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "edit tag");
        assert_eq!(term_taps(app, id).await, vec!["insert", "update"]);
        let term = &term_calls(app, id).await[1]["term"];
        assert_eq!(term["label"], json!("Rust lang"));
        assert_eq!(term["parent_ids"], json!([parent.id.to_string()]));

        let delete = format!("/admin/structure/tags/{id}/delete");
        let confirm = admin_page(app, &cookies, &delete).await;
        let response = app
            .request_with_cookies(
                Request::post(&delete)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(common::form_fields(
                        &confirm,
                        "category_tag_delete_form",
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "delete tag");
        forget_term(app, id);
        assert_eq!(term_taps(app, id).await, vec!["insert", "update", "delete"]);
        assert_eq!(term_calls(app, id).await[2]["term"], json!(id.to_string()));
    });
}

/// A fresh CSRF token from the profile page's meta tag.
async fn csrf(app: &TestApp, cookies: &str) -> String {
    let html = admin_page(app, cookies, "/user/profile").await;
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("csrf meta") + marker.len();
    html[start..].split('"').next().unwrap().to_string()
}

async fn api(
    app: &TestApp,
    cookies: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let token = csrf(app, cookies).await;
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("X-CSRF-Token", token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    (status, text(response).await)
}

/// From `/api/v1/tag`: create, update and delete each call their tap once;
/// a write that rolled back (a slug another tag holds) and a delete of no
/// tag call nothing.
#[test]
fn api_tag_writes_call_the_category_taps_once_and_a_rollback_none() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;
        connect_fixture(app).await;
        let category = own_category(app, 0).await;
        let cookies = common::owned_login(app, "tag_taps_api", true).await.1;

        let (status, body) = api(
            app,
            &cookies,
            "POST",
            "/api/v1/tag",
            Some(json!({"category_id": category, "label": "Go", "slug": "go"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let id: Uuid = serde_json::from_str::<Value>(&body).unwrap()["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(term_taps(app, id).await, vec!["insert"]);

        let (status, body) = api(
            app,
            &cookies,
            "PUT",
            &format!("/api/v1/tag/{id}"),
            Some(json!({"label": "Golang"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(term_taps(app, id).await, vec!["insert", "update"]);
        assert_eq!(
            term_calls(app, id).await[1]["term"]["label"],
            json!("Golang")
        );

        // Rolled back: the slug is another tag's, so the update fails.
        let other = app
            .state
            .categories()
            .create_tag(CreateTag {
                category_id: category.clone(),
                label: "Zig".to_string(),
                description: None,
                slug: Some("zig".to_string()),
                weight: None,
                parent_ids: None,
            })
            .await
            .unwrap();
        let refused = app
            .state
            .categories()
            .update_tag(
                other.id,
                UpdateTag {
                    label: None,
                    description: None,
                    slug: Some("go".to_string()),
                    weight: None,
                },
            )
            .await;
        assert!(refused.is_err(), "a duplicate slug is refused");
        assert_eq!(term_taps(app, other.id).await, vec!["insert"]);

        let (status, body) = api(app, &cookies, "DELETE", &format!("/api/v1/tag/{id}"), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        forget_term(app, id);
        assert_eq!(term_taps(app, id).await, vec!["insert", "update", "delete"]);

        // Nothing deleted, nothing called.
        let nothing = Uuid::now_v7();
        assert!(!app.state.categories().delete_tag(nothing).await.unwrap());
        assert!(term_calls(app, nothing).await.is_empty());
    });
}

/// A config import calls `tap_categories_term_insert` once for a new tag,
/// with the parents the import gave it, and `_update` once for a tag it
/// writes again.
#[test]
fn config_import_calls_the_category_taps_once() {
    run_test(async {
        let app = shared_app().await;
        connect_fixture(app).await;
        let category = own_category(app, 1).await;
        let parent = Uuid::now_v7();
        let child = Uuid::now_v7();
        let dir = tempfile::tempdir().unwrap();
        let write =
            |name: String, body: String| std::fs::write(dir.path().join(name), body).unwrap();
        write(
            format!("tag.{parent}.yml"),
            format!(
                "id: {parent}\ncategory_id: {category}\nlabel: Languages\ndescription: null\n\
                 slug: null\nweight: 0\n"
            ),
        );
        write(
            format!("tag.{child}.yml"),
            format!(
                "id: {child}\ncategory_id: {category}\nlabel: Elixir\ndescription: null\n\
                 slug: elixir\nweight: 2\nparents:\n- {parent}\n"
            ),
        );
        let storage = trovato_kernel::config_storage::DirectConfigStorage::new(app.db.clone());
        trovato_kernel::config_storage::yaml::import_config(&storage, &app.db, dir.path(), false)
            .await
            .unwrap();
        assert_eq!(term_taps(app, child).await, vec!["insert"]);
        assert_eq!(term_taps(app, parent).await, vec!["insert"]);
        let term = &term_calls(app, child).await[0]["term"];
        assert_eq!(term["parent_ids"], json!([parent.to_string()]));
        assert_eq!(term["slug"], json!("elixir"));
        assert_eq!(term["weight"], json!(2));

        // The same files again: each tag is written again, an update.
        trovato_kernel::config_storage::yaml::import_config(&storage, &app.db, dir.path(), false)
            .await
            .unwrap();
        assert_eq!(term_taps(app, child).await, vec!["insert", "update"]);
    });
}

/// Deleting a category announces a delete of every tag it held; deleting a
/// parent announces the delete and an update of each child it leaves, whose
/// parents no longer name it. A re-parent that fails after the tag's fields
/// were stored still announces that change.
#[test]
fn cascades_and_a_failed_reparent_are_announced() {
    run_test(async {
        let app = shared_app().await;
        connect_fixture(app).await;
        let category = own_category(app, 1).await;
        let tag = |label: &str, parents: Option<Vec<Uuid>>| CreateTag {
            category_id: category.clone(),
            label: label.to_string(),
            description: None,
            slug: None,
            weight: None,
            parent_ids: parents,
        };
        let categories = app.state.categories();
        let parent = categories.create_tag(tag("Parent", None)).await.unwrap();
        let child = categories
            .create_tag(tag("Child", Some(vec![parent.id])))
            .await
            .unwrap();
        assert_eq!(term_taps(app, child.id).await, vec!["insert"]);

        // A parent that does not exist: the label is stored, the parents not.
        let refused = categories
            .update_tag_with_parents(
                child.id,
                UpdateTag {
                    label: Some("Child renamed".to_string()),
                    description: None,
                    slug: None,
                    weight: None,
                },
                Some(&[Uuid::now_v7()]),
            )
            .await;
        assert!(refused.is_err(), "the re-parent failed");
        assert_eq!(term_taps(app, child.id).await, vec!["insert", "update"]);
        assert_eq!(
            term_calls(app, child.id).await[1]["term"]["label"],
            json!("Child renamed")
        );

        assert!(categories.delete_tag(parent.id).await.unwrap());
        forget_term(app, parent.id);
        assert_eq!(term_taps(app, parent.id).await, vec!["insert", "delete"]);
        assert_eq!(
            term_taps(app, child.id).await,
            vec!["insert", "update", "update"]
        );
        assert_eq!(
            term_calls(app, child.id).await[2]["term"]["parent_ids"],
            json!([])
        );

        // The category goes, and its last tag with it.
        assert!(categories.delete_category(&category).await.unwrap());
        forget_term(app, child.id);
        assert_eq!(
            term_taps(app, child.id).await,
            vec!["insert", "update", "update", "delete"]
        );
    });
}

/// A server started with the fixture enabled calls its tag taps through its
/// own plugins (no connection made by the test), and a config import that
/// enables the fixture and writes a tag in one run enables it through its
/// lifecycle and calls its tag tap with the plugins enabled by then.
#[test]
fn a_started_server_and_an_import_reach_the_enabled_plugins_tag_taps() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        let category = own_category(app, 0).await;
        connect_nothing(app);

        // An import that enables the plugin and writes a tag.
        let tag = Uuid::now_v7();
        forget_term(app, tag);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(format!("plugin_status.{PLUGIN}.yml")),
            format!("name: {PLUGIN}\nenabled: true\n"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join(format!("tag.{tag}.yml")),
            format!(
                "id: {tag}\ncategory_id: {category}\nlabel: Imported\ndescription: null\n\
                 slug: null\nweight: 0\n"
            ),
        )
        .unwrap();
        let config = fixture_config();
        let storage = trovato_kernel::config_storage::DirectConfigStorage::new(app.db.clone())
            .with_plugins(
                trovato_kernel::config_storage::PluginConfigSet::discover(&config.plugins_dirs)
                    .await,
            )
            .with_lifecycle(config.clone());
        trovato_kernel::config_storage::yaml::import_config(&storage, &app.db, dir.path(), false)
            .await
            .unwrap();
        assert_eq!(stored_status(app).await, Some(status::STATUS_ENABLED));
        assert_eq!(lifecycle_calls(app).await, json!(["install", "enable"]));
        assert_eq!(term_taps(app, tag).await, vec!["insert"]);

        // A server started now loads the fixture and calls it.
        connect_nothing(app);
        let started = TestApp::with_config(|c| {
            c.plugins_dirs = vec![fixture_plugins_dir()];
            c.database_max_connections = 4;
        })
        .await;
        let written = started
            .state
            .categories()
            .create_tag(CreateTag {
                category_id: category.clone(),
                label: "Started".to_string(),
                description: None,
                slug: None,
                weight: None,
                parent_ids: None,
            })
            .await
            .unwrap();
        assert_eq!(term_taps(app, written.id).await, vec!["insert"]);
    });
}

/// A config import that writes a stage again announces it changed: a stage
/// is a tag of the `stages` category.
#[test]
fn a_reimported_stage_is_announced_changed() {
    run_test(async {
        let app = shared_app().await;
        connect_fixture(app).await;
        let id = Uuid::now_v7();
        let machine = format!("tlt_{}", &id.simple().to_string()[20..]);
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM stage_config WHERE tag_id = $1")
                .bind(id)
                .execute(&db)
                .await;
            let _ = sqlx::query("DELETE FROM category_tag WHERE id = $1")
                .bind(id)
                .execute(&db)
                .await;
            let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                .bind(format!("plugin.{PLUGIN}.t.{}", id.simple()))
                .execute(&db)
                .await;
        });
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(format!("stage.{id}.yml")),
            format!(
                "id: {id}\nlabel: Lifecycle review\ndescription: null\nmachine_name: {machine}\n\
                 visibility: internal\nis_default: false\nweight: 40\ncreated: 1\nchanged: 1\n"
            ),
        )
        .unwrap();
        let storage = trovato_kernel::config_storage::DirectConfigStorage::new(app.db.clone());
        for _ in 0..2 {
            trovato_kernel::config_storage::yaml::import_config(
                &storage,
                &app.db,
                dir.path(),
                false,
            )
            .await
            .unwrap();
        }
        assert_eq!(term_taps(app, id).await, vec!["insert", "update"]);
        assert_eq!(
            term_calls(app, id).await[1]["term"]["category"],
            json!("stages")
        );
    });
}

/// A server that finds the fixture enabled by default runs its first
/// enable through the lifecycle: `tap_install`, then `tap_enable`; when
/// that fails the plugin is stored disabled and stops on that server.
#[test]
fn a_first_enable_at_start_that_fails_stops_the_plugin() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        // Enabled by default, and not installed yet: the start installs it.
        let dir = default_enabled_copy();
        sqlx::query("DELETE FROM plugin_status WHERE name = $1")
            .bind(PLUGIN)
            .execute(&app.db)
            .await
            .unwrap();
        set_variable(app, "fail_enable", "no licence").await;

        let plugins = dir.path().to_path_buf();
        let started = TestApp::with_config(move |c| {
            c.plugins_dirs = vec![plugins];
            c.database_max_connections = 4;
        })
        .await;
        let mut disabled = false;
        for _ in 0..600 {
            if stored_status(app).await == Some(status::STATUS_DISABLED)
                && !started.state.is_plugin_enabled(PLUGIN)
            {
                disabled = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(disabled, "the failed first enable stopped the plugin");
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable"]),
            "{}",
            fixture_state(app).await
        );
    });
}

/// A plugins directory holding only the fixture, enabled by default.
fn default_enabled_copy() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join(PLUGIN);
    std::fs::create_dir_all(target.join("migrations")).unwrap();
    for file in [
        format!("{PLUGIN}.wasm"),
        "migrations/001_tlt_schema.sql".to_string(),
    ] {
        std::fs::copy(
            fixture_plugins_dir().join(PLUGIN).join(&file),
            target.join(&file),
        )
        .unwrap();
    }
    let manifest = std::fs::read_to_string(
        fixture_plugins_dir()
            .join(PLUGIN)
            .join(format!("{PLUGIN}.info.toml")),
    )
    .unwrap()
    .replace("default_enabled = false", "default_enabled = true");
    std::fs::write(target.join(format!("{PLUGIN}.info.toml")), manifest).unwrap();
    dir
}

/// A server that starts without the plugin leaves its `tap_install`, and
/// so its first `tap_enable`, to a server that has it.
#[test]
fn a_server_without_the_plugin_leaves_its_install_to_one_that_has_it() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;
        sqlx::query("UPDATE plugin_status SET status = $1 WHERE name = $2")
            .bind(status::STATUS_ENABLED)
            .bind(PLUGIN)
            .execute(&app.db)
            .await
            .unwrap();

        let empty = tempfile::tempdir().unwrap();
        let nowhere = empty.path().to_path_buf();
        let _without = TestApp::with_config(move |c| {
            c.plugins_dirs = vec![nowhere];
            c.database_max_connections = 4;
        })
        .await;
        let dir = default_enabled_copy();
        let plugins = dir.path().to_path_buf();
        let _with = TestApp::with_config(move |c| {
            c.plugins_dirs = vec![plugins];
            c.database_max_connections = 4;
        })
        .await;

        let mut calls = json!([]);
        for _ in 0..600 {
            calls = lifecycle_calls(app).await;
            if calls == json!(["install", "enable"]) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(
            calls,
            json!(["install", "enable"]),
            "{}",
            fixture_state(app).await
        );
        assert_eq!(stored_status(app).await, Some(status::STATUS_ENABLED));
    });
}

/// Deleting a category deletes its tag items as a delete of each tag does:
/// each tag's delete tap is called once, after the commit, and the child left
/// by its parent hears no update for a parent that went with it.
#[test]
fn deleting_a_category_calls_each_tags_delete_tap() {
    run_test(async {
        let app = shared_app().await;
        connect_fixture(app).await;
        let category = own_category(app, 1).await;
        let make = |label: &str, parents: Option<Vec<Uuid>>| CreateTag {
            category_id: category.clone(),
            label: label.to_string(),
            description: None,
            slug: None,
            weight: None,
            parent_ids: parents,
        };
        let categories = app.state.categories();
        let root = categories.create_tag(make("Root", None)).await.unwrap();
        let child = categories
            .create_tag(make("Child", Some(vec![root.id])))
            .await
            .unwrap();
        let kinds: Vec<i16> =
            sqlx::query_scalar("SELECT kind FROM item WHERE id = ANY($1) ORDER BY id")
                .bind(vec![root.id, child.id])
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(kinds, vec![2, 2], "each tag is a tag item");

        assert!(categories.delete_category(&category).await.unwrap());
        for tag in [root.id, child.id] {
            forget_term(app, tag);
            assert_eq!(term_taps(app, tag).await, vec!["insert", "delete"]);
            assert_eq!(
                term_calls(app, tag).await[1]["term"],
                json!(tag.to_string())
            );
        }
    });
}
