#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A site's owner administers the site's own group types (BG65).
//!
//! On a site's own host the `trovato_groups` type screens
//! (`/admin/structure/group-types`, its `add`, `:type` and `:type/roles`
//! pages) open for `administer site group types`, which the seeded `owner`
//! role holds. They list, add and edit the site's own types only: each new
//! type is stored for the site and gets the site's own item type. Another
//! site's type and the main site's answer as missing ones; a name a shipped
//! item type already uses is refused. `administer group types` stays network
//! only: granted to a site role it opens nothing there. A single site and the
//! network host behave as before.
//!
//! The screens are driven through the real wasm plugin and the real router,
//! as a browser without JavaScript would use them. `trovato_groups` is
//! `default_enabled = false` and a server loads only the plugins enabled when
//! it starts, so each app here is built with the plugin's status row
//! enabled, as `group_ui_test` does, and the row is put back as it was found
//! as soon as the app is built.
//! Requires Postgres, Redis and `plugins/trovato_groups/trovato_groups.wasm`.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, form_fields, run_test};
use serde_json::json;
use trovato_kernel::group::{GroupType, GroupVisibility};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::services::site_roles;
use uuid::Uuid;

const PLUGIN: &str = "trovato_groups";
/// One turn at the `trovato_groups` status row, across every file that moves
/// it (`plugin_api_test`, `group_ui_test`), held from reading the row until it
/// is put back: another process could otherwise read the row this one
/// installed as the state to restore and leave the plugin enabled for every
/// later target, or put the row back while this one's app is still loading
/// the plugins.
static GROUPS_TURN: common::SiteLock = common::SiteLock::new("plugin_trovato_groups");

/// The `(found, after restore)` `trovato_groups` status rows of every app this
/// file built, for the test that the fixture leaves the row as it found it.
static FIXTURE_ROWS: std::sync::Mutex<Vec<(Option<serde_json::Value>, Option<serde_json::Value>)>> =
    std::sync::Mutex::new(Vec::new());

/// The plugin's whole status row, every column, or `None` with no row.
async fn plugin_row(pool: &sqlx::PgPool) -> Option<serde_json::Value> {
    sqlx::query_scalar("SELECT to_jsonb(p) FROM plugin_status p WHERE name = $1")
        .bind(PLUGIN)
        .fetch_optional(pool)
        .await
        .expect("read the plugin status row")
}

/// Put the plugin's status row back as [`plugin_row`] found it: every column
/// of a row there was, or no row at all.
async fn restore_plugin_row(pool: &sqlx::PgPool, prior: Option<&serde_json::Value>) {
    match prior {
        Some(row) => {
            sqlx::query(
                "UPDATE plugin_status p SET (status, version, installed_at, updated_at, \
                 tap_install_called) = (r.status, r.version, r.installed_at, r.updated_at, \
                 r.tap_install_called) \
                 FROM jsonb_populate_record(NULL::plugin_status, $1) r WHERE p.name = $2",
            )
            .bind(row)
            .bind(PLUGIN)
            .execute(pool)
            .await
            .expect("restore the plugin status row");
        }
        None => {
            sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                .bind(PLUGIN)
                .execute(pool)
                .await
                .expect("remove the plugin status row");
        }
    }
}
const NETWORK_HOST: &str = "network.bg65-group-types.invalid";
const BASE_DOMAIN: &str = "bg65-group-types.invalid";
const PASSWORD: &str = "test-password-123";
const LIST: &str = "/admin/structure/group-types";
const ADD_FORM: &str = "trovato_groups_type_add";
const SETTINGS_FORM: &str = "trovato_groups_type_settings";
const ROLES_FORM: &str = "trovato_groups_roles";
/// The permission this file is about.
const SITE_PERMISSION: &str = "administer site group types";
/// The network's permission, which no site role holds.
const NETWORK_PERMISSION: &str = "administer group types";
/// The migration that grants [`SITE_PERMISSION`] to every site's owner.
const MIGRATION: &str = "20261231003365_site_group_types.sql";

static HOST_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static SINGLE_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Build an app with the plugins of the tree loaded and `trovato_groups`
/// enabled, putting the plugin's status row back as it was found once the
/// app has loaded it: the shared database must come back as it was, or every
/// other target would start with the plugin enabled.
async fn build_app(host_mode: bool) -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("connect for fixture setup");
    // Held from reading the status row until it is put back, in every
    // process: another app built meanwhile (this file's other one, another
    // lane's, `group_ui_test`'s) would otherwise put the row back while this
    // one is still loading the plugins, and start without the plugin.
    GROUPS_TURN
        .hold_while(async {
            let prior = plugin_row(&pool).await;
            trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "0.106.0")
                .await
                .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
            // Built on its own task so that a panic while building still puts
            // the row back before it is raised again.
            let built = tokio::spawn(TestApp::with_config(move |config| {
                if std::env::var_os("PLUGINS_DIR").is_none() {
                    config.plugins_dirs = vec![common::project_root().join("plugins")];
                }
                if host_mode {
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.database_max_connections = 8;
                }
            }))
            .await;
            // The app has loaded the plugin (or failed to): the whole shared
            // row goes back as it was found, at once, or every other target
            // would start with the plugin enabled or another version.
            restore_plugin_row(&pool, prior.as_ref()).await;
            let after = plugin_row(&pool).await;
            FIXTURE_ROWS
                .lock()
                .expect("fixture rows lock")
                .push((prior, after));
            let app = built.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
            pool.close().await;
            app
        })
        .await
}

fn host_app() -> &'static TestApp {
    HOST_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app(true)))
            .join()
            .expect("host mode test app init thread panicked")
    })
}

fn single_app() -> &'static TestApp {
    SINGLE_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app(false)))
            .join()
            .expect("single site test app init thread panicked")
    })
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A group type machine name no other run uses.
fn type_name(tag: &str) -> String {
    format!("bg65_{tag}_{}", suffix())
}

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

/// A network account, removed when the test ends.
async fn account(app: &TestApp, tag: &str) -> trovato_kernel::models::User {
    let name = format!("bg65_{tag}_{}", suffix());
    let mail = format!("{name}@bg65-group-types.invalid");
    app.create_test_user(&name, PASSWORD, &mail).await;
    let user = trovato_kernel::models::User::find_by_name(&app.db, &name)
        .await
        .expect("load the account")
        .expect("the account exists");
    let (db, id) = (app.db.clone(), user.id);
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    user
}

/// The session cookies of `name` signed in on `host`, or through the plain
/// login on a single site (`host` is `None`).
async fn login_as(app: &TestApp, host: Option<&str>, name: &str) -> String {
    let Some(host) = host else {
        return app.login(name, PASSWORD).await;
    };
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

/// GET `path` on `host` (none: a single site's request).
async fn get(app: &TestApp, host: Option<&str>, cookies: &str, path: &str) -> (StatusCode, String) {
    let mut request = Request::get(path).header("accept", "text/html");
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request_with_cookies(request.body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

/// POST the form body `body` to `path` on `host`: the status and where it
/// redirects (its `Location`, or the page its body refreshes to).
async fn post(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    path: &str,
    body: String,
) -> (StatusCode, Option<String>) {
    let mut request = Request::post(path)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "text/html");
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request_with_cookies(request.body(Body::from(body)).unwrap(), cookies)
        .await;
    let status = response.status();
    let header_location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // The plugin's redirect is a `303` whose page refreshes to the target.
    let body = text_of(response).await;
    let location = header_location.or_else(|| {
        let from = body.find("content=\"0;url=")? + "content=\"0;url=".len();
        Some(body[from..from + body[from..].find('"')?].to_string())
    });
    (status, location)
}

/// Open `page`, then post its form `form_id` to `action` with the page's
/// token and `fields`: what a browser does.
async fn submit(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    page: &str,
    form_id: &str,
    action: &str,
    fields: &str,
) -> (StatusCode, Option<String>) {
    let (status, html) = get(app, host, cookies, page).await;
    assert_eq!(status, StatusCode::OK, "{page}: {html}");
    let body = format!("{}&{fields}", form_fields(&html, form_id));
    post(app, host, cookies, action, body).await
}

/// A token any form on the site's own list page carries, for a post to a
/// path whose own page does not render (a missing type's).
async fn token_from_list(app: &TestApp, host: Option<&str>, cookies: &str) -> String {
    let (status, html) = get(app, host, cookies, LIST).await;
    assert_eq!(status, StatusCode::OK, "{LIST}: {html}");
    form_fields(&html, ADD_FORM)
}

/// Add the group type `name` through the add form on `host`.
async fn add_type(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    name: &str,
    label: &str,
) -> (StatusCode, Option<String>) {
    submit(
        app,
        host,
        cookies,
        LIST,
        ADD_FORM,
        "/admin/structure/group-types/add",
        &format!(
            "machine_name={name}&label={}&add=Add+group+type",
            urlencoding::encode(label)
        ),
    )
    .await
}

/// The rows of `name` ([`type_rows`]) of the main site and of the site `of`: a
/// site another test makes meanwhile has a copy of the main site's too.
async fn rows_of(app: &TestApp, name: &str, of: Uuid) -> Vec<(Option<Uuid>, String)> {
    let mut rows = type_rows(app, name).await;
    rows.retain(|(site, _)| site.is_none_or(|site| site == of));
    rows.sort();
    rows
}

/// The stored rows of group type `name`: `(tenant_id, label)` each.
async fn type_rows(app: &TestApp, name: &str) -> Vec<(Option<Uuid>, String)> {
    sqlx::query_as(
        "SELECT tenant_id, label FROM group_type WHERE machine_name = $1 ORDER BY tenant_id",
    )
    .bind(name)
    .fetch_all(&app.db)
    .await
    .expect("read group types")
}

/// The stored config of the group type `name` owned by `owner`.
async fn type_config(app: &TestApp, name: &str, owner: Option<Uuid>) -> serde_json::Value {
    sqlx::query_scalar(
        "SELECT config FROM group_type WHERE machine_name = $1 AND tenant_id IS NOT DISTINCT FROM $2",
    )
    .bind(name)
    .bind(owner)
    .fetch_one(&app.db)
    .await
    .expect("read a group type's config")
}

/// Whether the network has an item type `name`.
async fn network_item_type(app: &TestApp, name: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item_type WHERE type = $1)")
        .bind(name)
        .fetch_one(&app.db)
        .await
        .expect("read item types")
}

/// The site that owns an item type `name`, each.
async fn site_item_type_owners(app: &TestApp, name: &str) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT tenant_id FROM site_item_type WHERE type = $1 ORDER BY tenant_id")
        .bind(name)
        .fetch_all(&app.db)
        .await
        .expect("read site item types")
}

/// Remove the site `machine_name` and every row it holds when the test ends.
fn own_site(app: &'static TestApp, machine_name: &str) {
    let (db, machine) = (app.db.clone(), machine_name.to_string());
    defer_cleanup(move || async move {
        let tenant: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
                .bind(&machine)
                .fetch_optional(&db)
                .await
                .ok()
                .flatten();
        let Some(tenant) = tenant else { return };
        for sql in [
            "DELETE FROM group_type WHERE tenant_id = $1",
            "DELETE FROM site_item_type WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM tenant_domain WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
}

/// A site made through the production service with its owner signed in on
/// its own host.
struct Site {
    machine: String,
    id: Uuid,
    host: String,
    owner: String,
}

async fn site_with_owner(label: &str) -> Site {
    let app = host_app();
    let owner = account(app, &format!("{label}owner")).await;
    let machine = format!("bg65-{label}-{}", suffix());
    own_site(app, &machine);
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine,
        owner.id,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let host = format!("{machine}.{BASE_DOMAIN}");
    // The directory picks the new domain up from its generation bump, on its
    // own task; an explicit reload here could finish behind a concurrent one
    // that read the table before the insert and be overwritten by it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let cookies = login_as(app, Some(&host), &owner.name).await;
    Site {
        machine,
        id: created.tenant.id,
        host,
        owner: cookies,
    }
}

/// A group type `name` of the main site (and so its item type), removed when
/// the test ends.
async fn network_group_type(app: &'static TestApp, name: &str) {
    let gt = name.to_string();
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = app.state.groups().delete_type(&gt).await;
        let _ = sqlx::query("DELETE FROM group_type WHERE machine_name = $1 AND tenant_id IS NULL")
            .bind(&gt)
            .execute(&db)
            .await;
        let _ = common::remove_type(&db, &gt).await;
    });
    app.state
        .groups()
        .save_type(&GroupType::new(
            name,
            "Network clubs",
            GroupVisibility::Public,
        ))
        .await
        .expect("save a network group type");
}

/// The hrefs inside the admin sidebar.
fn sidebar_links(html: &str) -> Vec<String> {
    let Some(start) = html.find(r#"<nav class="admin-sidebar""#) else {
        return Vec::new();
    };
    let end = start + html[start..].find("</nav>").unwrap();
    html[start..end]
        .match_indices("href=\"")
        .map(|(at, _)| {
            let from = start + at + 6;
            html[from..from + html[from..].find('"').unwrap()].to_string()
        })
        .collect()
}

/// (a) A site's owner, on the site's own host, finds the group type screens,
/// adds a type, edits its settings and adds it a role. The type is the
/// site's (`tenant_id` the site) and its item type is the site's own, never
/// a network one.
#[test]
fn a_sites_owner_adds_and_edits_the_sites_own_group_type() {
    run_test(async {
        let app = host_app();
        let a = site_with_owner("owner").await;
        let host = Some(a.host.as_str());
        let name = type_name("club");

        let (status, html) = get(app, host, &a.owner, LIST).await;
        assert_eq!(status, StatusCode::OK, "the owner opens the list: {html}");
        let (status, dashboard) = get(app, host, &a.owner, "/admin").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            sidebar_links(&dashboard).iter().any(|l| l == LIST),
            "the owner's sidebar links the group types: {:?}",
            sidebar_links(&dashboard)
        );

        let (status, location) = add_type(app, host, &a.owner, &name, "Site clubs").await;
        assert!(status.is_redirection(), "add: {status}");
        assert_eq!(
            location.as_deref(),
            Some(format!("{LIST}/{name}").as_str()),
            "add goes to the type"
        );
        assert_eq!(
            type_rows(app, &name).await,
            vec![(Some(a.id), "Site clubs".to_string())],
            "the type is the site's"
        );
        assert_eq!(
            site_item_type_owners(app, &name).await,
            vec![a.id],
            "the type's item type is the site's own"
        );
        assert!(
            !network_item_type(app, &name).await,
            "no network item type is made"
        );
        let (status, html) = get(app, host, &a.owner, LIST).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(&name), "the list shows the new type: {html}");

        // Its settings.
        let page = format!("{LIST}/{name}");
        let (status, location) = submit(
            app,
            host,
            &a.owner,
            &page,
            SETTINGS_FORM,
            &page,
            "label=Renamed+clubs&visibility=private&join_policy=request&max_members=12\
             &invite_expiry_days=5&save=Save+settings",
        )
        .await;
        assert!(status.is_redirection(), "settings: {status}");
        assert_eq!(location.as_deref(), Some(LIST));
        assert_eq!(
            type_rows(app, &name).await,
            vec![(Some(a.id), "Renamed clubs".to_string())]
        );
        let config = type_config(app, &name, Some(a.id)).await;
        assert_eq!(config["join_policy"], "request", "{config}");
        assert_eq!(config["max_members"], 12, "{config}");

        // Its roles.
        let roles = format!("{page}/roles");
        let (status, location) = submit(
            app,
            host,
            &a.owner,
            &roles,
            ROLES_FORM,
            &roles,
            "new_role_name=captain&new_role_label=Captain&new_role_scope=individual\
             &new_role_site_roles=&save=Save+roles",
        )
        .await;
        assert!(status.is_redirection(), "roles: {status}");
        assert_eq!(location.as_deref(), Some(roles.as_str()));
        let config = type_config(app, &name, Some(a.id)).await;
        assert!(
            config["roles"]
                .as_array()
                .is_some_and(|r| r.iter().any(|r| r["name"] == "captain")),
            "the role is saved: {config}"
        );
        let (status, html) = get(app, host, &a.owner, &roles).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("captain"), "{html}");
    });
}

/// (b) Another site's owner sees none of the first site's types, and no
/// group type route on its own host reaches one of them: each answers as a
/// missing type, and adding a type of the same name makes the second site's
/// own, leaving the first site's as it was.
#[test]
fn another_sites_owner_never_sees_or_changes_the_sites_group_types() {
    run_test(async {
        let app = host_app();
        let a = site_with_owner("first").await;
        let b = site_with_owner("second").await;
        let name = type_name("own");
        let (status, _) = add_type(app, Some(&a.host), &a.owner, &name, "First clubs").await;
        assert!(status.is_redirection(), "A adds its type: {status}");
        let before = type_config(app, &name, Some(a.id)).await;

        let bh = Some(b.host.as_str());
        let (status, html) = get(app, bh, &b.owner, LIST).await;
        assert_eq!(status, StatusCode::OK, "B's owner opens B's list");
        assert!(!html.contains(&name), "B's list names A's type: {html}");
        for path in [format!("{LIST}/{name}"), format!("{LIST}/{name}/roles")] {
            let (status, html) = get(app, bh, &b.owner, &path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "GET {path} on B: {html}");
            assert!(
                !html.contains("First clubs"),
                "GET {path} on B leaks: {html}"
            );
        }
        // The settings and roles forms B renders for its own type, posted to
        // A's type's paths: a valid form, so only the site stands between
        // the handler and A's type.
        let decoy = type_name("decoy");
        let (status, _) = add_type(app, bh, &b.owner, &decoy, "Decoy").await;
        assert!(status.is_redirection(), "B adds its own type: {status}");
        for (form_id, own, path, fields) in [
            (
                SETTINGS_FORM,
                format!("{LIST}/{decoy}"),
                format!("{LIST}/{name}"),
                "label=Taken+from+B&visibility=public&join_policy=open&max_members=\
                 &invite_expiry_days=1&save=Save+settings",
            ),
            (
                ROLES_FORM,
                format!("{LIST}/{decoy}/roles"),
                format!("{LIST}/{name}/roles"),
                "new_role_name=thief&new_role_label=Thief&new_role_scope=individual\
                 &new_role_site_roles=&save=Save+roles",
            ),
        ] {
            let (status, _) = submit(app, bh, &b.owner, &own, form_id, &path, fields).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "POST {path} on B");
        }
        assert_eq!(
            type_config(app, &name, Some(a.id)).await,
            before,
            "A's type is as it was"
        );

        // B adding the same name makes B's own type and item type.
        let (status, _) = add_type(app, bh, &b.owner, &name, "Second clubs").await;
        assert!(status.is_redirection(), "B adds its own: {status}");
        let mut expected = vec![
            (Some(a.id), "First clubs".to_string()),
            (Some(b.id), "Second clubs".to_string()),
        ];
        expected.sort();
        assert_eq!(type_rows(app, &name).await, expected);
        let mut owners = vec![a.id, b.id];
        owners.sort();
        assert_eq!(site_item_type_owners(app, &name).await, owners);
        assert_eq!(type_config(app, &name, Some(a.id)).await, before);
        let (_, html) = get(app, Some(&a.host), &a.owner, LIST).await;
        assert!(!html.contains("Second clubs"), "A's list shows B's: {html}");
    });
}

/// (c) A site role without `administer site group types` is refused by the
/// group type routes' own gate on its site (the list, a type's settings and
/// its roles, and the add form's post), while the owner is let in; nothing is
/// written.
#[test]
fn a_site_role_without_the_permission_is_refused() {
    run_test(async {
        let app = host_app();
        let a = site_with_owner("author").await;
        let author = account(app, "author").await;
        site_roles::add_member(&app.db, &a.machine, &author.name, &[site_roles::AUTHOR])
            .await
            .expect("make an author");
        let cookies = login_as(app, Some(&a.host), &author.name).await;
        let host = Some(a.host.as_str());
        let own = type_name("owned");
        let (status, _) = add_type(app, host, &a.owner, &own, "Owned").await;
        assert!(status.is_redirection(), "the owner adds a type: {status}");

        for path in [
            LIST.to_string(),
            format!("{LIST}/{own}"),
            format!("{LIST}/{own}/roles"),
        ] {
            let (status, _) = get(app, host, &a.owner, &path).await;
            assert_eq!(status, StatusCode::OK, "the owner opens {path}");
            let (status, _) = get(app, host, &cookies, &path).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "the author is refused {path}"
            );
        }
        // The post is refused by the route's permission gate, which runs before
        // the form's token is read: its own answer, not a token's refusal.
        let name = type_name("nope");
        let token = token_from_list(app, host, &a.owner).await;
        let response = app
            .request_with_cookies(
                Request::post("/admin/structure/group-types/add")
                    .header(header::HOST, &a.host)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header("accept", "application/json")
                    .body(Body::from(format!(
                        "{token}&machine_name={name}&label=Nope&add=Add+group+type"
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let body = text_of(response).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "the author's add: {body}");
        assert!(
            body.contains("\"error\":\"Access denied\""),
            "refused by the permission gate: {body}"
        );
        assert!(type_rows(app, &name).await.is_empty(), "nothing is saved");
    });
}

/// (d) `administer group types` stays network only: a site's own role
/// cannot be given it, and a grant of it stored anyway opens nothing on the
/// site, where the owner is let in.
#[test]
fn administer_group_types_on_a_site_role_opens_nothing() {
    run_test(async {
        let app = host_app();
        let a = site_with_owner("netperm").await;
        let refused =
            site_roles::add_role(&app.db, &a.machine, "typekeeper", &[NETWORK_PERMISSION]).await;
        assert!(
            refused.is_err(),
            "a site role cannot hold {NETWORK_PERMISSION}"
        );
        let role = site_roles::add_role(&app.db, &a.machine, "typekeeper", &["access content"])
            .await
            .expect("a site role");
        // Stored past the service, as a hand edit would.
        sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
            .bind(role)
            .bind(NETWORK_PERMISSION)
            .execute(&app.db)
            .await
            .expect("store the grant");
        let keeper = account(app, "keeper").await;
        site_roles::add_member(&app.db, &a.machine, &keeper.name, &["typekeeper"])
            .await
            .expect("assign the role");
        let cookies = login_as(app, Some(&a.host), &keeper.name).await;

        let (status, _) = get(app, Some(&a.host), &a.owner, LIST).await;
        assert_eq!(status, StatusCode::OK, "the owner is let in");
        let (status, _) = get(app, Some(&a.host), &cookies, LIST).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{NETWORK_PERMISSION} on a site role opens nothing"
        );
    });
}

/// (e) A group type of the main site's is not the site's: its owner's list does
/// not show it, its pages answer as missing ones, and a post to them changes
/// nothing. The owner adds one of its name, which is the site's own and changes
/// nothing of the main site's, which the network host still lists.
#[test]
fn a_group_type_of_the_main_site_cannot_be_edited_from_a_sites_host() {
    run_test(async {
        let app = host_app();
        let a = site_with_owner("network").await;
        let net = type_name("net");
        network_group_type(app, &net).await;
        let before = type_config(app, &net, None).await;
        let host = Some(a.host.as_str());

        let (status, html) = get(app, host, &a.owner, LIST).await;
        assert_eq!(status, StatusCode::OK, "the owner opens the list");
        assert!(
            !html.contains(&net),
            "the site's list names the main site's type: {html}"
        );
        for path in [format!("{LIST}/{net}"), format!("{LIST}/{net}/roles")] {
            let (status, _) = get(app, host, &a.owner, &path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "GET {path}");
        }
        // The settings form the owner renders for the site's own type,
        // posted to the path of the main site's.
        let own = type_name("own");
        let (status, _) = add_type(app, host, &a.owner, &own, "Own").await;
        assert!(status.is_redirection(), "the owner adds a type: {status}");
        let (status, _) = submit(
            app,
            host,
            &a.owner,
            &format!("{LIST}/{own}"),
            SETTINGS_FORM,
            &format!("{LIST}/{net}"),
            "label=Taken&visibility=private&join_policy=open&max_members=\
             &invite_expiry_days=1&save=Save+settings",
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "POST to the main site's type"
        );
        assert_eq!(
            rows_of(app, &net, a.id).await,
            vec![(None, "Network clubs".to_string())]
        );
        let (status, location) = add_type(app, host, &a.owner, &net, "Ours").await;
        assert!(
            status.is_redirection(),
            "adding a type of the name: {status} {location:?}"
        );
        assert_eq!(
            rows_of(app, &net, a.id).await,
            vec![
                (None, "Network clubs".to_string()),
                (Some(a.id), "Ours".to_string())
            ]
        );
        assert_eq!(type_config(app, &net, None).await, before);

        // The network's administrator still has it on the network host.
        let keeper = account(app, "netkeeper").await;
        common::grant_via_role(app, keeper.id, &[NETWORK_PERMISSION]).await;
        let cookies = login_as(app, Some(NETWORK_HOST), &keeper.name).await;
        let (status, html) = get(app, Some(NETWORK_HOST), &cookies, LIST).await;
        assert_eq!(status, StatusCode::OK, "the network host's list: {html}");
        assert!(
            html.contains(&net),
            "the main site's type is listed there: {html}"
        );
    });
}

/// (f) A site type named like a shipped item type is refused with the name
/// clash item types give, and neither a type nor an item type is made.
#[test]
fn a_site_type_named_like_a_shipped_item_type_is_refused() {
    run_test(async {
        let app = host_app();
        let a = site_with_owner("clash").await;
        let name = type_name("taken");
        let db = app.db.clone();
        let gone = name.clone();
        defer_cleanup(move || async move {
            let _ = common::remove_type(&db, &gone).await;
        });
        app.state
            .content_types()
            .replace(&name, "Shipped kind", None, json!({ "fields": [] }))
            .await
            .expect("a shipped item type");

        let (status, _) = add_type(app, Some(&a.host), &a.owner, &name, "Clash").await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "the add is refused as a clash"
        );
        assert!(
            type_rows(app, &name).await.is_empty(),
            "no group type is made"
        );
        assert!(site_item_type_owners(app, &name).await.is_empty());

        // The service says why, in the words item types use.
        let scope = trovato_kernel::tenant_scope::Scope {
            tenant: a.id,
            network_host: false,
        };
        let err = trovato_kernel::tenant_scope::scope(
            scope,
            app.state
                .groups()
                .save_type(&GroupType::new(&name, "Clash", GroupVisibility::Public)),
        )
        .await
        .expect_err("the service refuses the name");
        assert_eq!(
            err.to_string(),
            format!("A content type with machine name '{name}' already exists.")
        );
    });
}

/// (g) The upgrade grants `administer site group types` to every site's
/// `owner` role, and to no other role.
#[test]
fn the_migration_grants_the_permission_to_every_sites_owner() {
    run_test(async {
        let app = common::shared_app().await;
        let sql = std::fs::read_to_string(
            common::project_root()
                .join("crates/kernel/migrations")
                .join(MIGRATION),
        )
        .expect("the migration exists");
        // On one transaction, rolled back: nothing is left behind.
        let mut tx = app.db.begin().await.expect("begin");
        let site = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(format!("bg65-upgrade-{}", site.simple()))
            .execute(&mut *tx)
            .await
            .expect("a site made before the upgrade");
        let mut roles = Vec::new();
        for local in ["owner", "author"] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO roles (id, name, tenant_id, local_name) VALUES ($1, $2, $3, $4)",
            )
            .bind(id)
            .bind(format!("{local}@{site}"))
            .bind(site)
            .bind(local)
            .execute(&mut *tx)
            .await
            .expect("a seeded role");
            roles.push(id);
        }
        // The migration reads `roles`; inside this transaction that name is
        // a temporary table holding this test's two roles alone (the session's
        // temporary schema is searched first, and `raw_sql` is parsed afresh,
        // never a prepared statement), so it neither touches nor races the
        // roles of other tests' sites. Its grants still go to the real
        // `role_permissions`, whose key names the real roles.
        sqlx::query(
            "CREATE TEMPORARY TABLE roles ON COMMIT DROP AS \
             SELECT * FROM public.roles WHERE tenant_id = $1",
        )
        .bind(site)
        .execute(&mut *tx)
        .await
        .expect("shadow the roles with this test's own");
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await
            .expect("run the migration");
        let held: Vec<bool> = {
            let mut held = Vec::new();
            for role in &roles {
                held.push(
                    sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM role_permissions \
                         WHERE role_id = $1 AND permission = $2)",
                    )
                    .bind(role)
                    .bind(SITE_PERMISSION)
                    .fetch_one(&mut *tx)
                    .await
                    .expect("read the grant"),
                );
            }
            held
        };
        tx.rollback().await.expect("roll back");
        assert_eq!(
            held,
            vec![true, false],
            "the owner holds it, the author does not"
        );
    });
}

/// A new site's seeded owner holds the permission (`trovato site create`).
#[test]
fn a_new_sites_owner_is_seeded_with_the_permission() {
    run_test(async {
        let a = site_with_owner("seeded").await;
        let grants =
            site_roles::list_role_grants(&host_app().db, &a.machine, Some(site_roles::OWNER))
                .await
                .expect("list the owner's grants");
        assert!(
            grants
                .iter()
                .any(|g| g.permissions.iter().any(|p| p == SITE_PERMISSION)),
            "the owner holds {SITE_PERMISSION}: {grants:?}"
        );
    });
}

/// (h) A single site's group type screens are as they were: `administer
/// group types` lists and adds a network type with a network item type, and
/// `administer site group types` opens nothing there.
#[test]
fn a_single_sites_group_type_screens_are_unchanged() {
    run_test(async {
        let app = single_app();
        let keeper = account(app, "single").await;
        common::grant_via_role(app, keeper.id, &[NETWORK_PERMISSION]).await;
        let cookies = login_as(app, None, &keeper.name).await;
        let name = type_name("single");
        let gt = name.clone();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = single_app().state.groups().delete_type(&gt).await;
            let _ = sqlx::query("DELETE FROM group_type WHERE machine_name = $1")
                .bind(&gt)
                .execute(&db)
                .await;
            let _ = common::remove_type(&db, &gt).await;
        });

        let (status, html) = get(app, None, &cookies, LIST).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let (status, location) = add_type(app, None, &cookies, &name, "Single clubs").await;
        assert!(status.is_redirection(), "add: {status}");
        assert_eq!(location.as_deref(), Some(format!("{LIST}/{name}").as_str()));
        assert_eq!(
            rows_of(app, &name, Uuid::nil()).await,
            vec![(None, "Single clubs".to_string())]
        );
        assert!(
            network_item_type(app, &name).await,
            "the item type is the network's"
        );
        // The main site has no copy of its own type; the sites other tests made
        // in this database are each given one.
        assert!(
            !site_item_type_owners(app, &name)
                .await
                .contains(&trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        );
        let (status, html) = get(app, None, &cookies, &format!("{LIST}/{name}/roles")).await;
        assert_eq!(status, StatusCode::OK, "{html}");

        let other = account(app, "singlesite").await;
        common::grant_via_role(app, other.id, &[SITE_PERMISSION]).await;
        let other_cookies = login_as(app, None, &other.name).await;
        let (status, _) = get(app, None, &other_cookies, LIST).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{SITE_PERMISSION} opens nothing on a single site"
        );
    });
}

/// Each app's fixture leaves the shared `trovato_groups` status row exactly as
/// it found it, every column (its version and times as well as its status),
/// or no row when there was none.
#[test]
fn the_fixture_leaves_the_plugin_status_row_as_it_found_it() {
    host_app();
    single_app();
    let rows = FIXTURE_ROWS.lock().expect("fixture rows lock").clone();
    assert_eq!(rows.len(), 2, "one record per app: {rows:?}");
    for (found, after) in rows {
        assert_eq!(after, found, "the row is put back as it was found");
    }
}
