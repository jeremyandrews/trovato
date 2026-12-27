#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Each site's own `anonymous user` and `authenticated user` roles (BG52b).
//!
//! On a site's own host what a visitor holds for being anonymous, and what
//! an account holds for being signed in, come from the site's two roles, not
//! the network's: a site that takes `access content` from them closes its
//! published items to outsiders while every other site stays open. Network
//! only permissions stay the network's, and an account's own network roles
//! still apply on every site. A plugin the operator assigned to one site
//! runs there only, not on the network host unless enabled for the network's
//! own site.
//!
//! The two roles are seeded by the database whenever a site is inserted.
//!
//! Requires Postgres + Redis, and the plugins built (the routes fixture is
//! `test_plugin_api`, renamed). Builds its own `host` mode app, and a single
//! site app over the same fixture, once for every test here.

mod common;

use std::collections::BTreeSet;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::role::well_known::{ANONYMOUS_ROLE_ID, AUTHENTICATED_ROLE_ID};
use trovato_kernel::models::role::{copied_to_new_sites, is_network_only};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, Role, User};
use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
use trovato_kernel::services::site_roles;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg52b-implicit-roles.invalid";
const BASE_DOMAIN: &str = "bg52b-implicit-roles.invalid";
const ITEM_TYPE: &str = "bg52b_implicit_roles";
const PASSWORD: &str = "test-password-123";
/// The site roles every visitor and every signed in account holds on a site.
const ANONYMOUS: &str = "anonymous";
const AUTHENTICATED: &str = "authenticated";
/// The catalogue plugin that serves routes (`test_plugin_api`, renamed so no
/// other suite shares its name, its policy or its per site rows).
const ROUTES_PLUGIN: &str = "bg52b_routes";
/// A public route `ROUTES_PLUGIN` serves, which reads no table.
const PLUGIN_ROUTE: &str = "/tpa/headers/none";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static SINGLE_SITE: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Taken alone by a test that changes what the network's two implicit roles
/// grant, and shared by every test that reads them, so a seeding compared
/// with the network's grants never sees one of these tests' changes. Held in
/// every process on the database, through the test's cleanups.
static NETWORK_ROLES: common::SiteLock = common::SiteLock::new("network_implicit_roles");

/// Taken by every test of the routes plugin, in every process on the
/// database: they share its catalogue rows.
static PLUGIN_TURN: common::SiteLock = common::SiteLock::new("plugin:bg52b_routes");

/// Copy the `test_plugin_api` fixture into `parent` as [`ROUTES_PLUGIN`]:
/// its module, and its manifest renamed, without migrations and without
/// `tap_perm` (its permissions are the original's).
fn copy_fixture(parent: &std::path::Path) {
    let source = "test_plugin_api";
    let from = common::project_root().join("plugins").join(source);
    let target = parent.join(ROUTES_PLUGIN);
    std::fs::create_dir_all(&target).expect("create the fixture directory");
    std::fs::copy(
        from.join(format!("{source}.wasm")),
        target.join(format!("{ROUTES_PLUGIN}.wasm")),
    )
    .expect("copy the fixture module (build the plugins first)");
    let manifest = std::fs::read_to_string(from.join(format!("{source}.info.toml")))
        .expect("read the fixture manifest")
        .replace(
            &format!("name = \"{source}\""),
            &format!("name = \"{ROUTES_PLUGIN}\""),
        )
        .replace("\"tap_perm\",", "")
        .replace("\"tap_admin_nav\"", "");
    let manifest = match manifest.find("[migrations]") {
        Some(start) => {
            let rest = &manifest[start + 1..];
            let end = rest
                .find("\n[")
                .map_or(manifest.len(), |i| start + 1 + i + 1);
            format!("{}{}", &manifest[..start], &manifest[end..])
        }
        None => manifest,
    };
    std::fs::write(target.join(format!("{ROUTES_PLUGIN}.info.toml")), manifest)
        .expect("write the fixture manifest");
}

/// The `host` mode app, with the routes fixture enabled network wide while
/// it boots; built with the single site app over the same fixture.
fn host_app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let parent =
                    std::env::temp_dir().join(format!("trovato-bg52b-{}", Uuid::now_v7().simple()));
                copy_fixture(&parent);
                trovato_test_utils::env::load_dotenv();
                let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
                common::ensure_database_migrated(&url).await;
                // The fixture's rows are the ones every plugin test's turn
                // owns: the build takes the same turn, across processes, so
                // another process's build never removes them in the middle of
                // a test. Every test builds the app before it takes its turn.
                let app = PLUGIN_TURN
                    .hold_while(async {
                        let pool = sqlx::PgPool::connect(&url).await.expect("connect");
                        trovato_kernel::plugin::status::install_plugin(
                            &pool,
                            ROUTES_PLUGIN,
                            "1.0.0",
                        )
                        .await
                        .expect("enable the fixture");
                        let plugins = parent.clone();
                        let app = TestApp::with_config(move |config| {
                            config.plugins_dirs = vec![plugins];
                            config.database_max_connections = 8;
                            config.runtime.tenant_resolution = TenantResolution::Host;
                            config.runtime.network_host = Some(NETWORK_HOST.to_string());
                            config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                        })
                        .await;
                        let plugins = parent.clone();
                        let single_site = TestApp::with_config(move |config| {
                            config.plugins_dirs = vec![plugins];
                            config.database_max_connections = 4;
                        })
                        .await;
                        let _ = SINGLE_SITE.set(single_site);
                        // The name is this file's alone; each test adds the rows it
                        // needs and removes them.
                        sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                            .bind(ROUTES_PLUGIN)
                            .execute(&pool)
                            .await
                            .expect("remove the fixture status");
                        pool.close().await;
                        app
                    })
                    .await;
                std::fs::remove_dir_all(&parent).ok();
                app
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
}

/// The single site app (default tenant resolution), built with [`host_app`].
fn single_site_app() -> &'static TestApp {
    host_app();
    SINGLE_SITE.get().expect("built with the host app")
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: false,
    }
}

fn admin_context() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// Held shared by every test that uses the fixture item type, in every
/// process on the database: the last to finish, the one that can then take it
/// alone, removes the type. A count kept in one process's memory let one
/// process remove the type while another's test was still making items of it.
static TYPE_IN_USE: common::SiteLock = common::SiteLock::new("type:bg52b_implicit_roles");

/// The fixture item type, for the length of the calling test. Called before
/// any item of it is made: cleanups run last first, so the type goes after
/// the items.
async fn ensure_item_type(app: &TestApp) {
    let db = app.db.clone();
    // Registered before the hold below, so it runs after the hold is
    // released: it removes the type only if no test anywhere holds it.
    defer_cleanup(move || async move {
        let url = trovato_test_utils::env::database_url();
        let Ok(mut conn) = <sqlx::PgConnection as sqlx::Connection>::connect(&url).await else {
            return;
        };
        let alone: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
                .bind(TYPE_IN_USE.name())
                .fetch_one(&mut conn)
                .await
                .unwrap_or(false);
        if alone {
            let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(ITEM_TYPE)
                .execute(&db)
                .await;
            let _ = sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                .bind(TYPE_IN_USE.name())
                .execute(&mut conn)
                .await;
        }
        let _ = sqlx::Connection::close(conn).await;
    });
    TYPE_IN_USE.hold_shared().await;
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'BG52b implicit roles', 'Fixture type', true, 'Title', 'core', '{}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .execute(&app.db)
    .await
    .expect("seed item type");
    app.state
        .content_types()
        .replace(
            ITEM_TYPE,
            "BG52b implicit roles",
            Some("Fixture type"),
            json!({ "fields": [] }),
        )
        .await
        .ok();
}

/// An account with [`PASSWORD`] that is no administrator, removed when the
/// test ends (its memberships and assignments go with it).
async fn account(app: &TestApp, tag: &str) -> User {
    let name = format!("bg52b_{tag}_{}", &Uuid::now_v7().simple().to_string()[20..]);
    app.create_test_user(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
        .await;
    let user = User::find_by_name(&app.db, &name)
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

async fn wait_for_route(app: &TestApp, hostname: &str, tenant: Uuid) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(hostname).map(|t| t.id) != Some(tenant) {
        assert!(
            std::time::Instant::now() < deadline,
            "{hostname} never routed to {tenant}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A site made through the production service, with its own domain: its
/// host, id and machine name. Every row a test put on it goes with it.
async fn seed_site(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid, String) {
    let suffix = &Uuid::now_v7().simple().to_string()[16..];
    let machine = format!("{label}-{suffix}");
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    delete_site_later(app, tenant);
    let hostname = created.primary_domain.expect("a primary domain");
    wait_for_route(app, &hostname, tenant).await;
    (hostname, tenant, machine)
}

/// Remove the site `tenant`, and every row a test put on it, when the test
/// ends.
fn delete_site_later(app: &TestApp, tenant: Uuid) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM search_query_daily WHERE tenant_id = $1",
            "DELETE FROM plugin_queue WHERE tenant_id = $1",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM redirect WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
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

/// A published item on the live stage of the site `tenant`.
async fn item_on(app: &TestApp, tenant: Uuid, title: &str, author: Uuid) -> Uuid {
    // Content names an author of its own site.
    let author = app.account_on(tenant, author).await;
    tenant_scope::scope(scope_of(tenant), async {
        app.state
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
                    log: Some("bg52b implicit roles test".to_string()),
                },
                &admin_context(),
            )
            .await
            .expect("create the item")
            .id
    })
    .await
}

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The session cookies of `name` (password [`PASSWORD`]) signed in on `host`.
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

/// A GET of `path` on `host`, signed in with `cookies` (empty: anonymous):
/// status and body.
async fn get_on(app: &TestApp, host: &str, path: &str, cookies: &str) -> (StatusCode, String) {
    let request = Request::get(path)
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap();
    let response = if cookies.is_empty() {
        app.request(request).await
    } else {
        app.request_with_cookies(request, cookies).await
    };
    let status = response.status();
    (status, text_of(response).await)
}

fn refused(status: StatusCode) -> bool {
    status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND
}

/// The permissions of the site `tenant`'s own role `name`, `None` when the
/// site has no such role.
async fn site_role_grants(app: &TestApp, tenant: Uuid, name: &str) -> Option<BTreeSet<String>> {
    let id: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id = $1 AND machine_name = $2")
            .bind(tenant)
            .bind(name)
            .fetch_optional(&app.db)
            .await
            .expect("find the site role");
    Some(
        Role::get_permissions(&app.db, id?)
            .await
            .expect("read the site role's grants")
            .into_iter()
            .collect(),
    )
}

/// [`site_role_grants`] read on `conn`, inside its transaction.
async fn site_role_grants_in(
    conn: &mut sqlx::PgConnection,
    tenant: Uuid,
    name: &str,
) -> Option<BTreeSet<String>> {
    let rows: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT rp.permission FROM roles r \
         LEFT JOIN role_permissions rp ON rp.role_id = r.id \
         WHERE r.tenant_id = $1 AND r.machine_name = $2",
    )
    .bind(tenant)
    .bind(name)
    .fetch_all(conn)
    .await
    .expect("read the site role's grants");
    if rows.is_empty() {
        return None;
    }
    Some(rows.into_iter().flatten().collect())
}

/// What the network role `role` grants that a site role may hold.
async fn site_holdable_grants_of(app: &TestApp, role: Uuid) -> BTreeSet<String> {
    Role::get_permissions(&app.db, role)
        .await
        .expect("read the network role's grants")
        .into_iter()
        .filter(|p| copied_to_new_sites(p))
        .collect()
}

/// Assert `held` is what a seeding copied from a network role whose site
/// holdable grants were `before` when it started and `after` when it ended:
/// another test binary of the shard may change the network's roles meanwhile,
/// so only a grant held throughout must be there, and only a grant held at
/// some point may be.
fn assert_seeded(
    held: Option<BTreeSet<String>>,
    before: &BTreeSet<String>,
    after: &BTreeSet<String>,
    what: &str,
) {
    let held = held.unwrap_or_else(|| panic!("{what}: no such role"));
    let throughout: BTreeSet<String> = before.intersection(after).cloned().collect();
    let ever: BTreeSet<String> = before.union(after).cloned().collect();
    assert!(
        throughout.is_subset(&held) && held.is_subset(&ever),
        "{what}: held {held:?}, the network's {before:?} then {after:?}"
    );
}

/// Take `permissions` from the site `machine`'s own role `role`, through the
/// service the CLI and the admin screens call, with this server's
/// permission cache cleared after.
async fn take_from(app: &TestApp, machine: &str, role: &str, permissions: &[&str]) {
    site_roles::remove_permissions(&app.db, machine, role, permissions)
        .await
        .expect("remove the grants from the site role");
    app.state.permissions().invalidate_all();
}

/// `user`'s permissions as the real permission service loads them on the
/// site `tenant`.
async fn permissions_on(app: &TestApp, tenant: Uuid, user: &User) -> BTreeSet<String> {
    tenant_scope::scope(
        scope_of(tenant),
        app.state.permissions().user_access_fresh(user),
    )
    .await
    .expect("load the user's access on the site")
    .permissions
    .into_iter()
    .collect()
}

/// A new site holds its own `anonymous user` and `authenticated user` roles,
/// each holding what the network's role of that name grants that a site role
/// may hold, and nothing the network keeps to itself.
#[test]
fn a_new_site_holds_its_own_two_implicit_roles_with_the_networks_grants() {
    run_test(async {
        let app = host_app();
        NETWORK_ROLES.hold_shared().await;
        let owner = account(app, "owner").await;
        let anonymous = site_holdable_grants_of(app, ANONYMOUS_ROLE_ID).await;
        let authenticated = site_holdable_grants_of(app, AUTHENTICATED_ROLE_ID).await;
        let (_host, tenant, _machine) = seed_site(app, "bg52b-new", owner.id).await;

        assert!(
            anonymous.contains("access content"),
            "premise: the network's anonymous role grants access content"
        );
        assert_seeded(
            site_role_grants(app, tenant, ANONYMOUS).await,
            &anonymous,
            &site_holdable_grants_of(app, ANONYMOUS_ROLE_ID).await,
            "the site's anonymous user role",
        );
        assert_seeded(
            site_role_grants(app, tenant, AUTHENTICATED).await,
            &authenticated,
            &site_holdable_grants_of(app, AUTHENTICATED_ROLE_ID).await,
            "the site's authenticated user role",
        );
        let roles = site_roles::list_roles(&app.db, tenant)
            .await
            .expect("list the site's roles");
        for name in [ANONYMOUS, AUTHENTICATED] {
            assert!(roles.iter().any(|r| r == name), "{name} in {roles:?}");
        }
    });
}

/// The migration gives every site that existed before it the two roles with
/// the network's grants, and a site that already had a role of that name
/// keeps what it held there. Run again, it changes nothing.
#[test]
fn the_migration_seeds_existing_sites_and_keeps_what_their_roles_held() {
    run_test(async {
        let app = host_app();
        NETWORK_ROLES.hold_shared().await;
        let suffix = &Uuid::now_v7().simple().to_string()[20..];
        // Two sites as an earlier release left them: neither has the two
        // roles, and one has an `anonymous user` role of its own already.
        let mut tenants = Vec::new();
        for label in ["bare", "kept"] {
            let tenant = trovato_kernel::models::tenant::Tenant::create(
                &app.db,
                &format!("bg52b {label}"),
                &format!("bg52b-{label}-{suffix}"),
            )
            .await
            .expect("create an existing site")
            .id;
            delete_site_later(app, tenant);
            sqlx::query("DELETE FROM roles WHERE tenant_id = $1 AND machine_name = ANY($2)")
                .bind(tenant)
                .bind([ANONYMOUS, AUTHENTICATED])
                .execute(&app.db)
                .await
                .expect("an existing site has neither role");
            tenants.push(tenant);
        }
        let (bare, kept) = (tenants[0], tenants[1]);
        let mut conn = app.db.acquire().await.expect("a connection");
        site_roles::create_role_in(&mut conn, kept, ANONYMOUS, &["bg52b kept grant"])
            .await
            .expect("an earlier anonymous user role on the site");
        drop(conn);

        let dir = common::project_root().join("crates/kernel/migrations");
        let migration = std::fs::read_dir(&dir)
            .expect("list the migrations")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with("_blog_implicit_roles.sql"))
            })
            .expect("the migration seeding the two roles");
        let sql = std::fs::read_to_string(&migration).expect("read the migration");
        let anonymous_before = site_holdable_grants_of(app, ANONYMOUS_ROLE_ID).await;
        let authenticated_before = site_holdable_grants_of(app, AUTHENTICATED_ROLE_ID).await;
        // Run (twice, to show a rerun changes nothing) inside a transaction
        // that is rolled back: the migration seeds every site in the
        // database, and committed it would give back a grant another test
        // running at the same time has just removed from its own site.
        let mut tx = app.db.begin().await.expect("begin");
        for _ in 0..2 {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone()))
                .execute(&mut *tx)
                .await
                .expect("run the migration");
        }
        let bare_anonymous = site_role_grants_in(&mut tx, bare, ANONYMOUS).await;
        let bare_authenticated = site_role_grants_in(&mut tx, bare, AUTHENTICATED).await;
        let kept_anonymous = site_role_grants_in(&mut tx, kept, ANONYMOUS).await;
        let kept_authenticated = site_role_grants_in(&mut tx, kept, AUTHENTICATED).await;
        let network_site = site_role_grants_in(&mut tx, DEFAULT_TENANT_ID, ANONYMOUS).await;
        tx.rollback().await.expect("roll the migration back");

        let anonymous = site_holdable_grants_of(app, ANONYMOUS_ROLE_ID).await;
        let authenticated = site_holdable_grants_of(app, AUTHENTICATED_ROLE_ID).await;
        assert_seeded(
            bare_anonymous,
            &anonymous_before,
            &anonymous,
            "an existing site's anonymous user role",
        );
        assert_seeded(
            bare_authenticated,
            &authenticated_before,
            &authenticated,
            "an existing site's authenticated user role",
        );
        let mut kept_before = anonymous_before.clone();
        kept_before.insert("bg52b kept grant".to_string());
        let mut kept_after = anonymous.clone();
        kept_after.insert("bg52b kept grant".to_string());
        let held = kept_anonymous;
        assert!(
            held.as_ref()
                .is_some_and(|h| h.contains("bg52b kept grant")),
            "an anonymous user role the site had lost its grant: {held:?}"
        );
        assert_seeded(
            held,
            &kept_before,
            &kept_after,
            "an anonymous user role the site had",
        );
        assert_seeded(
            kept_authenticated,
            &authenticated_before,
            &authenticated,
            "the kept site's authenticated user role",
        );
        assert_eq!(
            network_site, None,
            "the network's own site has the network's roles, no site role"
        );
    });
}

/// A site inserted by any writer, not only this release's `create_site` (the
/// previous release's runs beside it during an upgrade and knows nothing of
/// the two roles), holds both, with the network's grants.
#[test]
fn a_site_inserted_by_any_writer_holds_both_implicit_roles() {
    run_test(async {
        let app = host_app();
        NETWORK_ROLES.hold_shared().await;
        let anonymous = site_holdable_grants_of(app, ANONYMOUS_ROLE_ID).await;
        let authenticated = site_holdable_grants_of(app, AUTHENTICATED_ROLE_ID).await;
        let tenant = Uuid::now_v7();
        delete_site_later(app, tenant);
        // What a release without the two roles writes for a new site.
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(tenant)
            .bind(format!("bg52b-raw-{}", &tenant.simple().to_string()[20..]))
            .execute(&app.db)
            .await
            .expect("insert a site");

        assert_seeded(
            site_role_grants(app, tenant, ANONYMOUS).await,
            &anonymous,
            &site_holdable_grants_of(app, ANONYMOUS_ROLE_ID).await,
            "an inserted site's anonymous user role",
        );
        assert_seeded(
            site_role_grants(app, tenant, AUTHENTICATED).await,
            &authenticated,
            &site_holdable_grants_of(app, AUTHENTICATED_ROLE_ID).await,
            "an inserted site's authenticated user role",
        );
    });
}

/// A network role that holds the storage name one of a new site's implicit
/// roles needs stops the site's insert, rather than leaving the site without
/// the role, and is left as it was.
#[test]
fn a_network_role_holding_an_implicit_roles_name_stops_the_site() {
    run_test(async {
        let app = host_app();
        let tenant = Uuid::now_v7();
        let taken = Uuid::now_v7();
        sqlx::query("INSERT INTO roles (id, name) VALUES ($1, $2)")
            .bind(taken)
            .bind(format!("authenticated user@{tenant}"))
            .execute(&app.db)
            .await
            .expect("a network role of the name");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM roles WHERE id = $1")
                .bind(taken)
                .execute(&db)
                .await;
        });
        delete_site_later(app, tenant);

        let refused =
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(tenant)
                .bind(format!(
                    "bg52b-taken-{}",
                    &tenant.simple().to_string()[20..]
                ))
                .execute(&app.db)
                .await
                .expect_err("a site whose role name a network role holds");
        assert!(
            refused.to_string().contains("taken by a network role"),
            "{refused}"
        );
        let (sites, roles): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM tenant WHERE id = $1), \
                    (SELECT COUNT(*) FROM roles WHERE tenant_id = $1)",
        )
        .bind(tenant)
        .fetch_one(&app.db)
        .await
        .expect("count what the insert left");
        assert_eq!((sites, roles), (0, 0), "the refused insert left rows");
        let network: (Option<Uuid>, Vec<String>) = (
            sqlx::query_scalar("SELECT tenant_id FROM roles WHERE id = $1")
                .bind(taken)
                .fetch_one(&app.db)
                .await
                .expect("the network role"),
            Role::get_permissions(&app.db, taken)
                .await
                .expect("the network role's grants"),
        );
        assert_eq!(network, (None, Vec::new()), "the network role changed");
    });
}

/// The database's rule for what a new site's roles are given from the
/// network's is the kernel's (`copied_to_new_sites`): for every network only permission, every format a
/// site role may use, every permission a role holds now, and a few others.
#[test]
fn the_database_and_the_kernel_agree_on_what_a_site_role_may_hold() {
    run_test(async {
        let app = host_app();
        let mut permissions: Vec<String> = trovato_kernel::models::role::NETWORK_ONLY_PERMISSIONS
            .iter()
            .chain(trovato_kernel::models::role::SITE_USABLE_FORMAT_PERMISSIONS)
            .chain(&[
                "access content",
                "search content",
                "post comments",
                "use full_html",
                "use plain_text",
                "use ai",
                "use editorial transition publish",
                "use stages and more",
                "administer site configuration extra",
            ])
            .map(|p| (*p).to_string())
            .collect();
        let held: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT permission::text FROM role_permissions")
                .fetch_all(&app.db)
                .await
                .expect("every permission a role holds");
        permissions.extend(held);
        let answers: Vec<(String, bool)> = sqlx::query_as(
            "SELECT p, site_implicit_role_may_hold(p) FROM UNNEST($1::text[]) AS t(p)",
        )
        .bind(&permissions)
        .fetch_all(&app.db)
        .await
        .expect("ask the database");
        assert_eq!(answers.len(), permissions.len());
        let disagree: Vec<&(String, bool)> = answers
            .iter()
            .filter(|(p, may)| *may != copied_to_new_sites(p))
            .collect();
        assert!(
            disagree.is_empty(),
            "the database and the kernel disagree on (permission, a site role may hold it): {disagree:?}"
        );
    });
}

/// Taking `access content` from a site's `anonymous user` role reaches a
/// server that has already served the site's item to a visitor, with nothing
/// cleared by hand: its permission cache follows the generation the change
/// bumps, and the pages the edge cache keeps are purged.
#[test]
fn taking_a_grant_away_reaches_a_warm_server_and_purges_the_edge_cache() {
    run_test(async {
        let app = host_app();
        NETWORK_ROLES.hold_shared().await;
        ensure_item_type(app).await;
        let owner = account(app, "owner").await;
        let (host, tenant, machine) = seed_site(app, "bg52b-warm", owner.id).await;
        let item = item_on(app, tenant, "bg52b warm item", owner.id).await;
        let path = format!("/item/{item}");
        let (status, _) = get_on(app, &host, &path, "").await;
        assert_eq!(status, StatusCode::OK, "premise: a visitor reads the item");
        // Nothing in this file drains but here: what was pending is
        // dropped, and what is pending next is the change's.
        trovato_kernel::edge_cache::drain_now_with(app.state.tap_dispatcher(), &app.db).await;

        site_roles::remove_permissions(&app.db, &machine, ANONYMOUS, &["access content"])
            .await
            .expect("take access content from the site's anonymous user role");
        assert!(
            trovato_kernel::edge_cache::everything_pending(),
            "taking a grant queued no edge cache purge"
        );
        let deadline = std::time::Instant::now() + trovato_kernel::cache::generation::SETTLE * 3;
        loop {
            let (status, _) = get_on(app, &host, &path, "").await;
            if refused(status) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "a visitor still reads the item after the grant was taken: {status}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });
}

/// With `access content` taken from site one's `authenticated user` role,
/// an account that is no member of site one cannot read its published item,
/// a member holding `author` there still can, and the same outsider still
/// reads site two's published item.
#[test]
fn a_site_closes_its_items_to_signed_in_outsiders_and_no_other_site_does() {
    run_test(async {
        let app = host_app();
        NETWORK_ROLES.hold_shared().await;
        ensure_item_type(app).await;
        let owner = account(app, "owner").await;
        let outsider = account(app, "outsider").await;
        let author = account(app, "author").await;
        let (host_one, one, machine_one) = seed_site(app, "bg52b-one", owner.id).await;
        let (host_two, two, _machine_two) = seed_site(app, "bg52b-two", owner.id).await;
        let item_one = item_on(app, one, "bg52b site one item", owner.id).await;
        let item_two = item_on(app, two, "bg52b site two item", owner.id).await;
        app.put_account_on_tenant(author.id, one).await;
        site_roles::add_member(&app.db, &machine_one, &author.name, &[site_roles::AUTHOR])
            .await
            .expect("make the author a member of site one");
        take_from(app, &machine_one, AUTHENTICATED, &["access content"]).await;

        let outsider_on_one = login_as(app, &host_one, &outsider.name).await;
        let (status, _) = get_on(
            app,
            &host_one,
            &format!("/item/{item_one}"),
            &outsider_on_one,
        )
        .await;
        assert!(
            refused(status),
            "an outsider read site one's item: {status}"
        );
        assert!(
            !permissions_on(app, one, &outsider)
                .await
                .contains("access content"),
            "an outsider holds access content on site one"
        );

        let author_on_one = login_as(app, &host_one, &author.name).await;
        let (status, _) =
            get_on(app, &host_one, &format!("/item/{item_one}"), &author_on_one).await;
        assert_eq!(status, StatusCode::OK, "site one's author reads its item");

        let outsider_on_two = login_as(app, &host_two, &outsider.name).await;
        let (status, _) = get_on(
            app,
            &host_two,
            &format!("/item/{item_two}"),
            &outsider_on_two,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "the outsider reads site two's item");
    });
}

/// With `access content` taken from site one's `anonymous user` role, an
/// anonymous visitor neither reads nor finds site one's published item, and
/// still reads and finds site two's.
#[test]
fn a_site_closes_its_items_to_anonymous_visitors_and_no_other_site_does() {
    run_test(async {
        let app = host_app();
        NETWORK_ROLES.hold_shared().await;
        ensure_item_type(app).await;
        let owner = account(app, "owner").await;
        let (host_one, one, machine_one) = seed_site(app, "bg52b-anon-one", owner.id).await;
        let (host_two, two, machine_two) = seed_site(app, "bg52b-anon-two", owner.id).await;
        // Both sites let anonymous visitors search; site one then takes
        // `access content` from them.
        for machine in [&machine_one, &machine_two] {
            site_roles::add_role(&app.db, machine, ANONYMOUS, &["search content"])
                .await
                .expect("let anonymous visitors search");
        }
        take_from(app, &machine_one, ANONYMOUS, &["access content"]).await;
        let word = format!("bg52banon{}", &Uuid::now_v7().simple().to_string()[20..]);
        let item_one = item_on(app, one, &format!("{word} one"), owner.id).await;
        let item_two = item_on(app, two, &format!("{word} two"), owner.id).await;

        let (status, _) = get_on(app, &host_one, &format!("/item/{item_one}"), "").await;
        assert!(
            refused(status),
            "an anonymous visitor read site one's item: {status}"
        );
        let (status, body) = get_on(app, &host_one, &format!("/api/v1/search?q={word}"), "").await;
        // Searching needs `access content` as well as `search content`.
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "an anonymous search on site one was not refused"
        );
        assert!(
            !body.contains(&item_one.to_string()),
            "an anonymous search on site one found its item: {body}"
        );
        let anonymous = tenant_scope::scope(
            scope_of(one),
            app.state.permissions().anonymous_permissions(),
        )
        .await
        .expect("the anonymous permissions on site one");
        assert!(
            !anonymous.contains("access content"),
            "the anonymous visitor holds access content on site one"
        );

        let (status, _) = get_on(app, &host_two, &format!("/item/{item_two}"), "").await;
        assert_eq!(
            status,
            StatusCode::OK,
            "an anonymous visitor reads site two's item"
        );
        let (status, body) = get_on(app, &host_two, &format!("/api/v1/search?q={word}"), "").await;
        assert_eq!(status, StatusCode::OK, "an anonymous search on site two");
        assert!(
            body.contains(&item_two.to_string()),
            "an anonymous search on site two missed its item: {body}"
        );
        assert!(
            !body.contains(&item_one.to_string()),
            "an anonymous search on site two found site one's item"
        );
    });
}

/// A network only permission granted to the network's `authenticated user`
/// is still held on a site, where no site role may hold it.
#[test]
fn a_network_only_grant_of_the_networks_authenticated_role_holds_on_a_site() {
    run_test(async {
        let app = host_app();
        NETWORK_ROLES.hold().await;
        let owner = account(app, "owner").await;
        let user = account(app, "cronuser").await;
        let (_host, one, machine) = seed_site(app, "bg52b-cron", owner.id).await;
        assert!(is_network_only("run cron"), "premise: it is network only");
        let added = Role::add_permission(&app.db, AUTHENTICATED_ROLE_ID, "run cron")
            .await
            .expect("grant run cron to the network's authenticated user");
        if added {
            let db = app.db.clone();
            let state = app.state.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query(
                    "DELETE FROM role_permissions WHERE role_id = $1 AND permission = 'run cron'",
                )
                .bind(AUTHENTICATED_ROLE_ID)
                .execute(&db)
                .await;
                state.permissions().invalidate_all();
            });
        }
        app.state.permissions().invalidate_all();

        assert!(
            permissions_on(app, one, &user).await.contains("run cron"),
            "run cron from the network's authenticated user on the site"
        );
        assert!(
            site_roles::add_role(&app.db, &machine, AUTHENTICATED, &["run cron"])
                .await
                .is_err(),
            "the site's authenticated user role took a network only grant"
        );
        assert!(
            !site_role_grants(app, one, AUTHENTICATED)
                .await
                .expect("the site's authenticated user role")
                .contains("run cron"),
            "the site's role holds run cron"
        );
    });
}

/// An account's own network role grants on every site, even one whose
/// `authenticated user` role no longer grants `access content`: a network
/// role granting it still lets the account read there.
#[test]
fn an_accounts_network_role_still_grants_on_a_site() {
    run_test(async {
        let app = host_app();
        NETWORK_ROLES.hold_shared().await;
        ensure_item_type(app).await;
        let owner = account(app, "owner").await;
        let reader = account(app, "reader").await;
        let (host_one, one, machine_one) = seed_site(app, "bg52b-netrole", owner.id).await;
        let item_one = item_on(app, one, "bg52b network role item", owner.id).await;
        take_from(app, &machine_one, AUTHENTICATED, &["access content"]).await;
        let marker = format!("bg52b network grant {}", Uuid::now_v7().simple());
        common::grant_via_role(app, reader.id, &["access content", marker.as_str()]).await;

        let held = permissions_on(app, one, &reader).await;
        assert!(
            held.contains(&marker),
            "the network role's grant on site one"
        );
        assert!(
            held.contains("access content"),
            "access content from the network role"
        );
        let cookies = login_as(app, &host_one, &reader.name).await;
        let (status, _) = get_on(app, &host_one, &format!("/item/{item_one}"), &cookies).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the network role's holder reads site one's item"
        );
    });
}

/// Put the routes fixture in the catalogue under `policy` for the length of
/// the calling test, and remove every row of it afterwards.
async fn catalogue(app: &TestApp, policy: SitePolicy) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM plugin_tenant WHERE plugin = $1",
            "DELETE FROM plugin_site_policy WHERE plugin = $1",
            "DELETE FROM plugin_status WHERE name = $1",
        ] {
            let _ = sqlx::query(sql).bind(ROUTES_PLUGIN).execute(&db).await;
        }
        let _ = site_plugins::reload(&db).await;
    });
    trovato_kernel::plugin::status::install_plugin(&app.db, ROUTES_PLUGIN, "1.0.0")
        .await
        .expect("put the fixture in the catalogue");
    site_plugins::set_policy(&app.db, ROUTES_PLUGIN, policy)
        .await
        .expect("set the fixture's policy");
}

/// Enable [`ROUTES_PLUGIN`] on the site `machine` (`default`: the network
/// host) as the operator does, through `trovato site plugin enable`'s and
/// the network admin screen's call.
async fn enable_on(app: &TestApp, machine: &str) -> anyhow::Result<bool> {
    let menus: Vec<_> = app.state.menu_registry().all().cloned().collect();
    site_plugins::enable_for_site(
        &app.db,
        machine,
        ROUTES_PLUGIN,
        &menus,
        &app.state.plugin_route_skips(),
    )
    .await
}

/// The status of the plugin's route, anonymously, on `host`.
async fn route_on(app: &TestApp, host: &str) -> StatusCode {
    get_on(app, host, PLUGIN_ROUTE, "").await.0
}

/// An operator assigned plugin runs on the site it is assigned to and
/// nowhere else, the network host included, until the operator enables it
/// for the network's own site; a required plugin runs everywhere.
#[test]
fn an_assigned_plugin_runs_on_its_site_and_on_the_network_host_only_when_enabled_there() {
    run_test(async {
        let app = host_app();
        PLUGIN_TURN.hold().await;
        let owner = account(app, "owner").await;
        let (host_one, _one, machine_one) = seed_site(app, "bg52b-pa", owner.id).await;
        let (host_two, _two, _machine_two) = seed_site(app, "bg52b-pb", owner.id).await;
        let default_machine: String =
            sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id = $1")
                .bind(DEFAULT_TENANT_ID)
                .fetch_one(&app.db)
                .await
                .expect("the network's own site");

        catalogue(app, SitePolicy::OperatorAssigned).await;
        enable_on(app, &machine_one)
            .await
            .expect("assign the plugin to site one");
        assert_eq!(
            route_on(app, &host_one).await,
            StatusCode::OK,
            "on site one"
        );
        assert_eq!(
            route_on(app, &host_two).await,
            StatusCode::NOT_FOUND,
            "on site two"
        );
        assert_eq!(
            route_on(app, NETWORK_HOST).await,
            StatusCode::NOT_FOUND,
            "on the network host, not enabled there"
        );
        let network = Scope {
            tenant: DEFAULT_TENANT_ID,
            network_host: true,
        };
        // What the host's routes, taps and admin menus ask.
        let on_network = || {
            tenant_scope::scope(network, async {
                (
                    site_plugins::active_here(ROUTES_PLUGIN),
                    app.state.is_plugin_enabled(ROUTES_PLUGIN),
                    app.state.enabled_plugins().contains(ROUTES_PLUGIN),
                )
            })
        };
        assert_eq!(
            on_network().await,
            (false, false, false),
            "active on the network host"
        );

        enable_on(app, &default_machine)
            .await
            .expect("enable the plugin for the network's own site");
        assert_eq!(
            route_on(app, NETWORK_HOST).await,
            StatusCode::OK,
            "on the network host once enabled there"
        );
        assert_eq!(
            on_network().await,
            (true, true, true),
            "active on the network host once enabled there"
        );
        assert_eq!(
            route_on(app, &host_two).await,
            StatusCode::NOT_FOUND,
            "still not on site two"
        );
        assert!(
            site_plugins::active_here(ROUTES_PLUGIN),
            "outside any scope (the CLI, a network wide job) it runs"
        );

        // Required: everywhere, with no row.
        sqlx::query("DELETE FROM plugin_tenant WHERE plugin = $1")
            .bind(ROUTES_PLUGIN)
            .execute(&app.db)
            .await
            .expect("drop the per site rows");
        site_plugins::set_policy(&app.db, ROUTES_PLUGIN, SitePolicy::Required)
            .await
            .expect("make the plugin required");
        for host in [host_one.as_str(), host_two.as_str(), NETWORK_HOST] {
            assert_eq!(
                route_on(app, host).await,
                StatusCode::OK,
                "required on {host}"
            );
        }
    });
}

/// A site choice plugin no site enabled does not run on the network host
/// either, until it is enabled for the network's own site; a network only
/// plugin runs on the network host.
#[test]
fn a_site_choice_plugin_runs_on_the_network_host_only_when_enabled_there() {
    run_test(async {
        let app = host_app();
        PLUGIN_TURN.hold().await;
        let default_machine: String =
            sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id = $1")
                .bind(DEFAULT_TENANT_ID)
                .fetch_one(&app.db)
                .await
                .expect("the network's own site");

        catalogue(app, SitePolicy::SiteChoice).await;
        assert_eq!(
            route_on(app, NETWORK_HOST).await,
            StatusCode::NOT_FOUND,
            "a site choice plugin on the network host, not enabled there"
        );
        enable_on(app, &default_machine)
            .await
            .expect("enable the plugin for the network's own site");
        assert_eq!(
            route_on(app, NETWORK_HOST).await,
            StatusCode::OK,
            "once enabled there"
        );

        sqlx::query("DELETE FROM plugin_tenant WHERE plugin = $1")
            .bind(ROUTES_PLUGIN)
            .execute(&app.db)
            .await
            .expect("drop the per site rows");
        site_plugins::set_policy(&app.db, ROUTES_PLUGIN, SitePolicy::NetworkOnly)
            .await
            .expect("make the plugin network only");
        assert_eq!(
            route_on(app, NETWORK_HOST).await,
            StatusCode::OK,
            "a network only plugin on the network host"
        );
    });
}

/// A single site (not `host` mode) runs every enabled plugin, whatever the
/// stored policy says.
#[test]
fn a_single_site_runs_every_enabled_plugin() {
    run_test(async {
        let app = host_app();
        let single_site = single_site_app();
        PLUGIN_TURN.hold().await;
        for policy in SitePolicy::ALL {
            catalogue(app, policy).await;
            assert_eq!(
                route_on(single_site, "localhost").await,
                StatusCode::OK,
                "the route on a single site, {policy}"
            );
        }
    });
}

/// Loading a user's permissions on a site costs the statements it always
/// cost: one for the anonymous visitor, four for a signed in account, with
/// the site's two roles read in them.
#[test]
fn loading_permissions_on_a_site_costs_no_extra_statement() {
    use std::sync::Arc;
    use trovato_kernel::telemetry::RequestProfile;
    use trovato_kernel::telemetry::profile;
    count_statements();
    run_test(async {
        let app = host_app();
        NETWORK_ROLES.hold_shared().await;
        let owner = account(app, "owner").await;
        let (_host, one, _machine) = seed_site(app, "bg52b-count", owner.id).await;
        let mut counts = Vec::new();
        for user in [None, Some(&owner)] {
            let profile = Arc::new(RequestProfile::new(None, false));
            let access = profile::scope(
                profile.clone(),
                tenant_scope::scope(scope_of(one), async {
                    match user {
                        None => app.state.permissions().anonymous_access_fresh().await,
                        Some(user) => app.state.permissions().user_access_fresh(user).await,
                    }
                }),
            )
            .await
            .expect("load the access");
            assert!(
                access.permissions.contains("access content"),
                "{:?}",
                access.permissions
            );
            counts.push(profile.snapshot().queries);
        }
        assert_eq!(counts, vec![1, 4], "statements: anonymous, signed in");
    });
}

/// Count statements with the query listener, as in production. The binary's
/// one global subscriber: a scoped one can miss the first statement of a
/// callsite whose interest was cached before it existed.
fn count_statements() {
    use tracing_subscriber::layer::SubscriberExt;
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
        )
        .expect("the only subscriber in this binary");
    });
}

/// A site's own role may hold every permission derived for a content type
/// (B597): the site role service stores them, and a network only name is
/// still refused.
#[test]
fn a_site_role_holds_the_derived_permissions_of_a_content_type() {
    run_test(async {
        let app = host_app();
        NETWORK_ROLES.hold_shared().await;
        let owner = account(app, "owner").await;
        let (_host, _tenant, machine) = seed_site(app, "b597-derived", owner.id).await;
        let derived = trovato_kernel::content::type_permissions::names_for_type("b597_news");
        let names: Vec<&str> = derived.iter().map(String::as_str).collect();
        let role = site_roles::add_role(&app.db, &machine, "b597_editors", &names)
            .await
            .expect("a site role holds the derived permissions");
        let held = Role::get_permissions(&app.db, role)
            .await
            .expect("read the role's permissions");
        for name in &derived {
            assert!(held.contains(name), "the site role lacks {name}");
        }
        assert!(
            site_roles::add_role(&app.db, &machine, "b597_editors", &["run cron"])
                .await
                .is_err(),
            "a network only permission was granted to a site role"
        );
    });
}

/// A site role is never given a site permission under the name it had
/// before a hosted site was called a site: the role command refuses it,
/// names the current name, and stores neither the role nor any grant.
#[test]
fn a_site_role_refuses_a_site_permission_by_its_old_name() {
    run_test(async {
        let app = host_app();
        let owner = account(app, "owner").await;
        let (_host, one, machine) = seed_site(app, "bg69-old-perm", owner.id).await;
        for current in trovato_kernel::models::role::RENAMED_SITE_PERMISSIONS {
            let old = current.replacen("site", "blog", 1);
            let err = site_roles::add_role(&app.db, &machine, "editor", &[old.as_str()])
                .await
                .expect_err("the old name was accepted");
            assert!(err.to_string().contains(current), "{err}");
            let err = site_roles::add_role(&app.db, &machine, ANONYMOUS, &[old.as_str()])
                .await
                .expect_err("the old name was accepted on an existing role");
            assert!(err.to_string().contains(current), "{err}");
            let stored: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM role_permissions rp JOIN roles r ON r.id = rp.role_id \
                 WHERE r.tenant_id = $1 AND rp.permission = $2",
            )
            .bind(one)
            .bind(&old)
            .fetch_one(&app.db)
            .await
            .expect("count the old name's grants");
            assert_eq!(stored, 0, "{old:?} was stored");
        }
        assert_eq!(
            site_role_grants(app, one, "editor").await,
            None,
            "the role was made"
        );
        assert!(
            site_roles::add_role(&app.db, &machine, "editor", &["administer site plugins"])
                .await
                .is_ok(),
            "the current name is accepted"
        );
    });
}

/// The permission rename of the BG69 migration, run on a role holding both
/// the old and the new name of a permission and on one holding only the old
/// name, leaves each role the new name once and no old name, where updating
/// each grant in place would break the role's primary key and stop the
/// upgrade. Run in a transaction that is rolled back.
#[test]
fn the_permission_rename_keeps_one_grant_where_a_role_held_both_names() {
    run_test(async {
        let app = host_app();
        let migration =
            std::fs::read_to_string(common::project_root().join(
                "crates/kernel/migrations/20261231003100_incompatible_site_replaces_blog.sql",
            ))
            .expect("read the BG69 migration");
        let start = migration
            .find("-- Permission names that named a site a blog.")
            .expect("the migration's permission rename");
        let rename = &migration[start..];

        let mut tx = app.db.begin().await.expect("begin");
        let (both, old_only) = (Uuid::now_v7(), Uuid::now_v7());
        for (id, label) in [(both, "both"), (old_only, "old")] {
            sqlx::query("INSERT INTO roles (id, name) VALUES ($1, $2)")
                .bind(id)
                .bind(format!("bg69-rename-{label}-{id}"))
                .execute(&mut *tx)
                .await
                .expect("insert a role");
        }
        for current in trovato_kernel::models::role::RENAMED_SITE_PERMISSIONS {
            let old = current.replacen("site", "blog", 1);
            for (role, permission) in [(both, old.as_str()), (both, current), (old_only, &old)] {
                sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
                    .bind(role)
                    .bind(permission)
                    .execute(&mut *tx)
                    .await
                    .expect("grant");
            }
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(rename.to_string()))
            .execute(&mut *tx)
            .await
            .expect("the rename runs where a role holds both names");
        let expected: BTreeSet<String> = trovato_kernel::models::role::RENAMED_SITE_PERMISSIONS
            .iter()
            .map(|p| (*p).to_string())
            .collect();
        for role in [both, old_only] {
            let held: Vec<String> = sqlx::query_scalar(
                "SELECT permission FROM role_permissions WHERE role_id = $1 ORDER BY permission",
            )
            .bind(role)
            .fetch_all(&mut *tx)
            .await
            .expect("read the grants");
            assert_eq!(
                held.len(),
                expected.len(),
                "one grant per permission: {held:?}"
            );
            assert_eq!(held.into_iter().collect::<BTreeSet<_>>(), expected);
        }
        tx.rollback().await.expect("roll back");
    });
}
