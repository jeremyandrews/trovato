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
//! their category and tags, and read only their own tags' records.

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
            listing.contains(&format!("act-uninstall-{PLUGIN}")),
            "a disabled plugin offers Uninstall"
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

        admin_toggle(app, &cookies, "disable").await;
        assert_eq!(stored_status(app).await, Some(status::STATUS_DISABLED));
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable", "disable"])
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

/// Uninstall is refused while the plugin is enabled; once disabled it calls
/// `tap_uninstall` once, then drops the plugin's table and forgets its
/// migrations and status.
#[test]
fn uninstall_is_refused_while_enabled_then_calls_tap_uninstall_once() {
    run_test(async {
        let app = shared_app().await;
        own_fixture(app).await;

        lifecycle::enable(&app.state, PLUGIN).await.unwrap();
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
        admin_toggle(app, &cookies, "uninstall").await;
        assert_eq!(
            lifecycle_calls(app).await,
            json!(["install", "enable", "disable", "uninstall"])
        );
        assert_eq!(
            stored_status(app).await,
            None,
            "the plugin is not installed"
        );
        let table: Option<String> = sqlx::query_scalar("SELECT to_regclass('tlt_marker')::text")
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(table.is_none(), "its table was dropped");
        let migrations: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM plugin_migration WHERE plugin = $1")
                .bind(PLUGIN)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(migrations, 0, "its migrations were forgotten");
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
    });
}

// =============================================================================
// Category tags
// =============================================================================

/// Dispatch the category tag taps to the fixture in this process: the shared
/// app loaded only the plugins enabled at its start.
async fn connect_fixture(app: &TestApp) {
    static CONNECTED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    CONNECTED
        .get_or_init(|| async {
            let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
            runtime
                .load_plugin(&fixture_plugins_dir().join(PLUGIN))
                .expect("build the fixture first: ./scripts/ci-build-plugins.sh");
            let runtime = Arc::new(runtime);
            let registry = Arc::new(TapRegistry::from_plugins(&runtime));
            let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
            let services =
                RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
                    .with_plugin_runtime(runtime);
            trovato_kernel::gather::term_taps::connect(dispatcher, services);
        })
        .await;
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
            "DELETE FROM site_config WHERE key IN (SELECT 'plugin.test_lifecycle_taps.t.' || replace(id::text, '-', '') FROM category_tag WHERE category_id = $1)",
        )
        .bind(&owned)
        .execute(&db)
        .await;
        let _ = sqlx::query("DELETE FROM category_tag WHERE category_id = $1")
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
    sqlx::query_scalar("SELECT id FROM category_tag WHERE category_id = $1 AND label = $2")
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
