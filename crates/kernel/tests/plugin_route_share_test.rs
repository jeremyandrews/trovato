#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Two plugins that declare one route shape (BG53).
//!
//! `test_route_share_a` declares `GET /probe/:id` and `test_route_share_b`
//! declares `GET /probe/:slug`: one shape, which axum refuses to register
//! twice. Before BG53 the second registration panicked inside the router
//! build, and a server with both plugins enabled did not start. Now each site
//! is served by the plugin it runs, under the parameter names that plugin
//! declared, and the operator cannot put both on one site.
//!
//! When a policy change puts both on one site anyway, the first by weight,
//! then name, serves there; two enables of the two on one site at once admit
//! one.
//!
//! `test_route_share_a` also declares `GET /user/login`, a kernel path: the
//! route is skipped, the server starts, the kernel's sign in form is served,
//! and `trovato plugin list` says the route was skipped and why.
//!
//! The last test drives `trovato site domain primary` and `remove`.
//!
//! Requires Postgres + Redis and the fixture plugins built
//! (`./scripts/ci-build-plugins.sh`). Builds its own `host` mode app, whose
//! only plugins are the two fixtures. The CLI tests run the `trovato` binary
//! with a clean environment, as `zz_operator_cli_test` does.

mod common;
#[path = "common/route_walk.rs"]
mod route_walk;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use tokio::process::Command;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg53-route-share-test.invalid";
const BASE_DOMAIN: &str = "bg53-route-share-test.invalid";
const PASSWORD: &str = "test-password-123";
const PLUGIN_A: &str = "test_route_share_a";
const PLUGIN_B: &str = "test_route_share_b";
const FIXTURES: [&str; 2] = [PLUGIN_A, PLUGIN_B];

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Taken by every test for its whole length, in every process on the
/// database: they share the fixtures' catalogue rows.
static PLUGIN_TURN: common::SiteLock = common::SiteLock::new("plugin:test_route_share_a");

/// A directory under the system temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("trovato-{label}-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A plugins directory holding the two fixtures and nothing else.
fn fixture_plugins(label: &str) -> TempDir {
    let dir = TempDir::new(label);
    for name in FIXTURES {
        let from = common::project_root().join("plugins").join(name);
        let to = dir.0.join(name);
        std::fs::create_dir_all(&to).unwrap();
        for file in [format!("{name}.wasm"), format!("{name}.info.toml")] {
            std::fs::copy(from.join(&file), to.join(&file))
                .unwrap_or_else(|e| panic!("copy {file} (build the plugins first): {e}"));
        }
    }
    dir
}

fn database_url() -> String {
    trovato_test_utils::env::load_dotenv();
    std::env::var("DATABASE_URL").expect("DATABASE_URL must be set")
}

/// The `host` mode app, its plugins the two fixtures, both enabled network
/// wide when it was built. The catalogue rows are removed once it is built,
/// or its build failed; each test adds them back with [`catalogue`].
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let plugins = fixture_plugins("bg53-app");
                let url = database_url();
                common::ensure_database_migrated(&url).await;
                // The rows below are the ones every test's turn owns: the
                // build takes the same turn, across processes, so another
                // process's build never removes them in the middle of a test.
                // Every test builds the app before it takes its own turn.
                let built = PLUGIN_TURN
                    .hold_while(async {
                        let pool = sqlx::PgPool::connect(&url).await.expect("connect");
                        for plugin in FIXTURES {
                            trovato_kernel::plugin::status::install_plugin(&pool, plugin, "1.0.0")
                                .await
                                .expect("enable the fixture");
                        }
                        let dir = plugins.0.clone();
                        // Built on its own task, so a build that panics is caught
                        // and the rows above are still removed.
                        let built = tokio::spawn(TestApp::with_config(move |config| {
                            config.plugins_dirs = vec![dir];
                            config.database_max_connections = 8;
                            config.runtime.tenant_resolution = TenantResolution::Host;
                            config.runtime.network_host = Some(NETWORK_HOST.to_string());
                            config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                        }))
                        .await;
                        sqlx::query("DELETE FROM plugin_status WHERE name = ANY($1)")
                            .bind(FIXTURES)
                            .execute(&pool)
                            .await
                            .expect("remove the fixture statuses");
                        pool.close().await;
                        built
                    })
                    .await;
                match built {
                    Ok(app) => app,
                    Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
                    Err(e) => panic!("the app build was cancelled: {e}"),
                }
            })
        })
        .join()
        .expect("route share test app init thread panicked")
    })
}

/// Put both fixtures in the catalogue as `operator_assigned` for the length
/// of the calling test, and remove every row of theirs afterwards.
async fn catalogue(app: &TestApp) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM plugin_tenant WHERE plugin = ANY($1)",
            "DELETE FROM plugin_site_policy WHERE plugin = ANY($1)",
            "DELETE FROM plugin_status WHERE name = ANY($1)",
        ] {
            let _ = sqlx::query(sql).bind(FIXTURES).execute(&db).await;
        }
        let _ = site_plugins::reload(&db).await;
    });
    for plugin in FIXTURES {
        trovato_kernel::plugin::status::install_plugin(&app.db, plugin, "1.0.0")
            .await
            .expect("put the fixture in the catalogue");
        site_plugins::set_policy(&app.db, plugin, SitePolicy::OperatorAssigned)
            .await
            .expect("set the fixture's policy");
    }
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// An account, removed when the test ends.
async fn account(app: &TestApp, tag: &str, admin: bool) -> trovato_kernel::models::User {
    let name = format!("bg53_{tag}_{}", suffix());
    let mail = format!("{name}@bg53-route-share-test.invalid");
    if admin {
        app.create_test_admin(&name, PASSWORD, &mail).await;
    } else {
        app.create_test_user(&name, PASSWORD, &mail).await;
    }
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

/// A site made through the production service, removed with every row it
/// holds when the test ends: its machine name, id and primary address.
async fn seed_site(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid, String) {
    let machine = format!("{label}-{}", suffix());
    {
        let (db, machine) = (app.db.clone(), machine.clone());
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
                "DELETE FROM plugin_tenant WHERE tenant_id = $1",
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
            let _ = site_plugins::reload(&db).await;
        });
    }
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
    let host = created.primary_domain.expect("a primary domain");
    wait_for_route(app, &host, Some(created.tenant.id)).await;
    (machine, created.tenant.id, host)
}

/// Wait until `hostname` routes to `tenant` (`None`: to nothing).
async fn wait_for_route(app: &TestApp, hostname: &str, tenant: Option<Uuid>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(hostname).map(|t| t.id) != tenant {
        assert!(
            std::time::Instant::now() < deadline,
            "{hostname} never routed to {tenant:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// GET `path` on `host`: status and body.
async fn get_on(app: &TestApp, host: &str, cookies: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header(header::HOST, host)
                .header("accept", "text/html")
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

/// A response body without its `request_id`, which every response has its
/// own of.
fn without_request_id(body: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(mut value) => {
            if let Some(object) = value.as_object_mut() {
                object.remove("request_id");
            }
            value.to_string()
        }
        Err(_) => body.to_string(),
    }
}

/// Which fixture served `GET /probe/x` on `host`, and the parameters it was
/// handed.
async fn probe(app: &TestApp, host: &str) -> (String, serde_json::Value) {
    let (status, body) = get_on(app, host, "", "/probe/x").await;
    assert_eq!(status, StatusCode::OK, "/probe/x on {host}: {body}");
    let answer: serde_json::Value =
        serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
    (
        answer["plugin"].as_str().unwrap_or_default().to_string(),
        answer["params"].clone(),
    )
}

/// What a finished `trovato` command said.
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn all(&self) -> String {
        format!(
            "exit {:?}\n--- stdout\n{}--- stderr\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

/// Run `trovato <args>` to completion with a clean environment, the two
/// fixtures its only plugins.
async fn trovato(args: &[&str]) -> Ran {
    let work = TempDir::new("bg53-cli");
    let plugins = fixture_plugins("bg53-cli-plugins");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(&work.0)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.0.join("uploads"))
        .env("THEMES_DIR", work.0.join("themes"))
        .env("PLUGINS_DIR", &plugins.0)
        .env("COOKIE_SECURE", "never")
        .env("TENANT_RESOLUTION_METHOD", "host")
        .env("NETWORK_HOST", NETWORK_HOST)
        .env("BASE_DOMAIN", BASE_DOMAIN)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    Ran {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

/// Whether `plugin` has a row enabling it on `tenant`.
async fn enabled_row(app: &TestApp, plugin: &str, tenant: Uuid) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM plugin_tenant WHERE plugin = $1 AND tenant_id = $2)",
    )
    .bind(plugin)
    .bind(tenant)
    .fetch_one(&app.db)
    .await
    .expect("read plugin_tenant")
}

/// Whether `plugin` is enabled on `tenant` now (disabling keeps the row,
/// with `enabled` false).
async fn enabled_now(app: &TestApp, plugin: &str, tenant: Uuid) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM plugin_tenant \
         WHERE plugin = $1 AND tenant_id = $2 AND enabled)",
    )
    .bind(plugin)
    .bind(tenant)
    .fetch_one(&app.db)
    .await
    .expect("read plugin_tenant")
}

/// Each site's `/probe/x` is served by the one fixture it runs, handed the
/// parameter under the name that fixture declared; a site running neither
/// answers as a path nothing serves. The network host runs an operator
/// assigned plugin only once it is enabled for the network's own site
/// (BG52b); running both there, the first by weight, then name, serves.
#[test]
fn each_site_is_served_by_the_plugin_it_runs() {
    run_test(async {
        let app = app();
        PLUGIN_TURN.hold().await;
        catalogue(app).await;
        let owner = account(app, "owner", false).await;
        let (one, _, host_one) = seed_site(app, "bg53-one", owner.id).await;
        let (two, _, host_two) = seed_site(app, "bg53-two", owner.id).await;
        let (_, _, host_none) = seed_site(app, "bg53-none", owner.id).await;
        site_plugins::set_for_site(&app.db, &one, PLUGIN_A, true)
            .await
            .expect("A on site one");
        site_plugins::set_for_site(&app.db, &two, PLUGIN_B, true)
            .await
            .expect("B on site two");

        assert_eq!(
            probe(app, &host_one).await,
            (PLUGIN_A.to_string(), json!({ "id": "x" })),
            "site one runs A"
        );
        assert_eq!(
            probe(app, &host_two).await,
            (PLUGIN_B.to_string(), json!({ "slug": "x" })),
            "site two runs B"
        );
        let (status, _) = get_on(app, NETWORK_HOST, "", "/probe/x").await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "the network host runs neither until enabled there"
        );
        for plugin in [PLUGIN_A, PLUGIN_B] {
            site_plugins::set_for_site(&app.db, "default", plugin, true)
                .await
                .expect("enable the fixture for the network's own site");
        }
        assert_eq!(
            probe(app, NETWORK_HOST).await,
            (PLUGIN_A.to_string(), json!({ "id": "x" })),
            "running both, the first by weight then name"
        );

        let (status, body) = get_on(app, &host_none, "", "/probe/x").await;
        let absent = get_on(app, &host_none, "", "/bg53-never-routed/x").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "a site running neither");
        assert_eq!(
            without_request_id(&body),
            without_request_id(&absent.1),
            "a site running neither answers as a path nothing serves"
        );
    });
}

/// Two plugins of one shape that both run on a site (one assigned to it,
/// the other made `required` afterwards): the first by weight, then name,
/// serves every request there, and a site running only the other is served
/// by it.
#[test]
fn both_plugins_on_one_site_the_first_serves() {
    run_test(async {
        let app = app();
        PLUGIN_TURN.hold().await;
        catalogue(app).await;
        let owner = account(app, "owner", false).await;
        let (both, _, host_both) = seed_site(app, "bg53-both", owner.id).await;
        let (_, _, host_b) = seed_site(app, "bg53-only-b", owner.id).await;
        site_plugins::set_for_site(&app.db, &both, PLUGIN_A, true)
            .await
            .expect("A on the site");
        site_plugins::set_policy(&app.db, PLUGIN_B, SitePolicy::Required)
            .await
            .expect("B required");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while probe(app, &host_b).await.0 != PLUGIN_B {
            assert!(
                std::time::Instant::now() < deadline,
                "B never served the site it alone runs on"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        for _ in 0..3 {
            assert_eq!(
                probe(app, &host_both).await,
                (PLUGIN_A.to_string(), json!({ "id": "x" })),
                "both run: the first by weight, then name"
            );
        }
    });
}

/// Two plugins of one shape enabled on one site at the same moment: one is
/// enabled and the other refused, never both.
#[test]
fn concurrent_enables_of_one_shape_admit_one() {
    run_test(async {
        let app = app();
        PLUGIN_TURN.hold().await;
        catalogue(app).await;
        let owner = account(app, "owner", false).await;
        let (site, tenant, _) = seed_site(app, "bg53-race", owner.id).await;
        let menus: Vec<_> = app.state.menu_registry().all().cloned().collect();
        let skips = app.state.plugin_route_skips();
        for round in 0..5 {
            let (a, b) = tokio::join!(
                site_plugins::enable_for_site(&app.db, &site, PLUGIN_A, &menus, &skips),
                site_plugins::enable_for_site(&app.db, &site, PLUGIN_B, &menus, &skips),
            );
            let refused = [&a, &b]
                .iter()
                .filter(|r| {
                    r.as_ref().err().is_some_and(|e| {
                        e.downcast_ref::<site_plugins::RouteShapeTaken>().is_some()
                    })
                })
                .count();
            assert!(
                a.is_ok() != b.is_ok() && refused == 1,
                "round {round}: one enabled, one refused: {a:?} {b:?}"
            );
            assert_eq!(
                enabled_now(app, PLUGIN_A, tenant).await,
                a.is_ok(),
                "round {round}: A's row"
            );
            assert_eq!(
                enabled_now(app, PLUGIN_B, tenant).await,
                b.is_ok(),
                "round {round}: B's row"
            );
            for plugin in FIXTURES {
                site_plugins::set_for_site(&app.db, &site, plugin, false)
                    .await
                    .expect("disable again");
            }
        }
    });
}

/// `trovato site plugin enable` refuses a second plugin of one shape on a
/// site, naming the plugin there and the path, and writes nothing; the
/// network admin screen's assign refuses it the same way.
#[test]
fn a_second_plugin_of_one_shape_on_a_site_is_refused() {
    run_test(async {
        let app = app();
        PLUGIN_TURN.hold().await;
        catalogue(app).await;
        let owner = account(app, "owner", false).await;
        let (one, tenant, _) = seed_site(app, "bg53-refuse", owner.id).await;
        site_plugins::set_for_site(&app.db, &one, PLUGIN_A, true)
            .await
            .expect("A on the site");

        let ran = trovato(&["site", "plugin", "enable", &one, PLUGIN_B]).await;
        assert_ne!(
            ran.code,
            Some(0),
            "enabling B was not refused: {}",
            ran.all()
        );
        let said = format!("{}{}", ran.stdout, ran.stderr);
        assert!(
            said.contains(PLUGIN_A) && said.contains("/probe/") && said.contains("already serves"),
            "the refusal names A and the path: {}",
            ran.all()
        );
        assert!(
            !enabled_row(app, PLUGIN_B, tenant).await,
            "the refused enable wrote a row"
        );

        // The network admin screen's assign: the same refusal, no write.
        let admin = account(app, "admin", true).await;
        let cookies = {
            app.state.lockout().clear_all(&admin.name).await.ok();
            let ip = common::test_ip_for(&admin.name);
            app.state.rate_limiter().reset("login", &ip).await.ok();
            let response = app
                .request(
                    Request::post("/user/login/json")
                        .header(header::HOST, NETWORK_HOST)
                        .header("content-type", "application/json")
                        .header("x-forwarded-for", &ip)
                        .body(Body::from(
                            json!({ "username": admin.name, "password": PASSWORD }).to_string(),
                        ))
                        .unwrap(),
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK, "admin login");
            extract_cookies(&response)
        };
        let site_page = format!("/admin/network/sites/{one}");
        let (status, html) = get_on(app, NETWORK_HOST, &cookies, &site_page).await;
        assert_eq!(status, StatusCode::OK, "{site_page}: {html}");
        let mut body = common::form_fields(&html, "network_site_actions_form");
        body.push_str(&format!("&plugin={PLUGIN_B}"));
        let response = app
            .request_with_cookies(
                Request::post(format!("{site_page}/plugins/assign"))
                    .header(header::HOST, NETWORK_HOST)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header("accept", "text/html")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let cookies = {
            let fresh = extract_cookies(&response);
            if fresh.is_empty() { cookies } else { fresh }
        };
        assert_eq!(status, StatusCode::SEE_OTHER, "back to the site page");
        let (_, page) = get_on(app, NETWORK_HOST, &cookies, &site_page).await;
        // The notices' text, with the `/` the templates escape put back.
        let notices: Vec<String> = page
            .split("class=\"notice")
            .skip(1)
            .filter_map(|part| part.split("</div>").next())
            .map(|notice| notice.replace("&#x2F;", "/"))
            .collect();
        assert!(
            notices
                .iter()
                .any(|n| n.contains("already serves") && n.contains("/probe/")),
            "the screen shows the refusal: {notices:?}"
        );
        assert!(
            !enabled_row(app, PLUGIN_B, tenant).await,
            "the screen's refused assign wrote a row"
        );
    });
}

/// A plugin route on a kernel path is skipped: the server started (this
/// app was built), the kernel's sign in form is served, and
/// `trovato plugin list` lists the route as skipped with the reason.
#[test]
fn a_plugin_route_on_a_kernel_path_is_skipped() {
    run_test(async {
        let app = app();
        PLUGIN_TURN.hold().await;
        catalogue(app).await;

        let (status, body) = get_on(app, NETWORK_HOST, "", "/user/login").await;
        assert_eq!(status, StatusCode::OK, "the sign in form");
        assert!(
            !body.contains(PLUGIN_A),
            "the plugin served a kernel path: {body}"
        );
        assert!(body.contains("<form"), "the kernel's sign in form");

        let ran = trovato(&["plugin", "list"]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        assert!(
            ran.stdout.lines().any(|line| line.contains(PLUGIN_A)
                && line.contains("GET /user/login")
                && line.contains("skipped")),
            "plugin list names the skipped route: {}",
            ran.all()
        );
    });
}

/// B364: a plugin route at a kernel path under a method the kernel does not
/// serve there, and one at a free path under a kernel reserved prefix that
/// does not name the plugin, are skipped too, each with its reason, and the
/// server starts.
#[test]
fn a_plugin_route_at_a_kernel_path_or_prefix_is_skipped_whatever_its_method() {
    run_test(async {
        let app = app();
        PLUGIN_TURN.hold().await;
        catalogue(app).await;

        let skipped = app.state.plugin_route_skips().shared.clone();
        let reason = |method: &str, path: &str| {
            skipped
                .iter()
                .find(|s| s.plugin == PLUGIN_A && s.method == method && s.path == path)
                .map(|s| s.reason.clone())
        };
        assert_eq!(
            reason("DELETE", "/user/login").as_deref(),
            Some("the kernel serves this path"),
            "{skipped:?}"
        );
        assert!(
            reason("GET", "/admin/b364-probe").is_some(),
            "a free admin path not naming the plugin: {skipped:?}"
        );

        let delete = app
            .request(
                Request::delete("/user/login")
                    .header(header::HOST, NETWORK_HOST)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        let status = delete.status();
        let body = String::from_utf8_lossy(&to_bytes(delete.into_body(), 1 << 20).await.unwrap())
            .into_owned();
        assert!(
            !body.contains(PLUGIN_A),
            "the plugin answered DELETE /user/login ({status}): {body}"
        );
        let (_, body) = get_on(app, NETWORK_HOST, "", "/admin/b364-probe").await;
        assert!(
            !body.contains(PLUGIN_A),
            "the plugin served an admin path: {body}"
        );

        // The plugin admin page lists each, with the plugin and the reason.
        let admin = account(app, "b364_admin", true).await;
        let cookies = {
            app.state.lockout().clear_all(&admin.name).await.ok();
            let ip = common::test_ip_for(&admin.name);
            app.state.rate_limiter().reset("login", &ip).await.ok();
            let response = app
                .request(
                    Request::post("/user/login/json")
                        .header(header::HOST, NETWORK_HOST)
                        .header("content-type", "application/json")
                        .header("x-forwarded-for", &ip)
                        .body(Body::from(
                            json!({ "username": admin.name, "password": PASSWORD }).to_string(),
                        ))
                        .unwrap(),
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK, "admin login");
            extract_cookies(&response)
        };
        let (status, page) = get_on(app, NETWORK_HOST, &cookies, "/admin/plugins").await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let page = page.replace("&#x2F;", "/");
        for (route, why) in [
            ("route DELETE /user/login", "the kernel serves this path"),
            (
                "route GET /admin/b364-probe",
                "the path is under a kernel reserved prefix",
            ),
        ] {
            let row = page
                .split("<tr")
                .find(|row| row.contains(route))
                .unwrap_or_else(|| panic!("the plugin page lists {route}: {page}"));
            assert!(row.contains(PLUGIN_A), "{route}: {row}");
            assert!(row.contains(why), "{route}: {row}");
        }

        let ran = trovato(&["plugin", "list"]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        for route in ["DELETE /user/login", "GET /admin/b364-probe"] {
            assert!(
                ran.stdout.lines().any(|line| line.contains(PLUGIN_A)
                    && line.contains(route)
                    && line.contains("skipped")),
                "plugin list names {route}: {}",
                ran.all()
            );
        }
    });
}

/// `trovato site domain primary` switches the primary, which the site's
/// absolute links then name, and says whether anything changed;
/// `trovato site domain remove` refuses the primary with the screen's
/// message and removes another domain.
#[test]
fn site_domains_switch_and_go_from_the_cli() {
    run_test(async {
        let app = app();
        let owner = account(app, "owner", false).await;
        let (machine, tenant, address) = seed_site(app, "bg53-domains", owner.id).await;
        let custom = format!("{machine}.bg53-custom.invalid");
        trovato_kernel::services::tenant_service::add_domain(
            &app.db,
            &machine,
            &custom,
            Some(BASE_DOMAIN),
            Some(NETWORK_HOST),
        )
        .await
        .expect("add a domain");
        wait_for_route(app, &custom, Some(tenant)).await;

        let primary = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT hostname FROM tenant_domain WHERE tenant_id = $1 AND is_primary",
            )
            .bind(tenant)
            .fetch_all(&app.db)
            .await
            .unwrap()
        };

        let ran = trovato(&["site", "domain", "primary", &machine, &custom]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        assert!(
            ran.stdout.contains(&custom) && ran.stdout.contains("primary"),
            "says the change: {}",
            ran.all()
        );
        assert_eq!(primary().await, vec![custom.clone()]);
        // The site's absolute links name it, once the directory reloaded
        // (with `SITE_URL`'s port, when it has one).
        let wanted = format!("://{custom}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let (status, robots) = get_on(app, &address, "", "/robots.txt").await;
            if status == StatusCode::OK
                && robots
                    .lines()
                    .any(|line| line.starts_with("Sitemap:") && line.contains(&wanted))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "robots.txt never named the new primary: {robots}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }

        let again = trovato(&["site", "domain", "primary", &machine, &custom]).await;
        assert_eq!(again.code, Some(0), "{}", again.all());
        assert!(
            again.stdout.contains("already"),
            "says nothing changed: {}",
            again.all()
        );

        let refused = trovato(&["site", "domain", "remove", &machine, &custom]).await;
        assert_ne!(refused.code, Some(0), "{}", refused.all());
        assert!(
            refused.stderr.contains(
                "The primary domain cannot be removed. Make another domain primary first."
            ),
            "the screen's refusal: {}",
            refused.all()
        );
        assert_eq!(primary().await, vec![custom.clone()], "kept");

        let removed = trovato(&["site", "domain", "remove", &machine, &address]).await;
        assert_eq!(removed.code, Some(0), "{}", removed.all());
        assert!(
            removed.stdout.contains(&address) && removed.stdout.contains("removed"),
            "says the change: {}",
            removed.all()
        );
        let left: Vec<String> =
            sqlx::query_scalar("SELECT hostname FROM tenant_domain WHERE tenant_id = $1")
                .bind(tenant)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(left, vec![custom.clone()]);

        let gone = trovato(&["site", "domain", "remove", &machine, &address]).await;
        assert_ne!(gone.code, Some(0), "{}", gone.all());
        assert!(
            gone.stderr
                .contains("That domain is not one of this site's domains."),
            "nothing to remove: {}",
            gone.all()
        );
    });
}

/// Paths the source registers with `.route(` that the kernel does not serve:
/// the throwaway routers of unit tests inside `crates/kernel/src`. A plugin
/// may hold them, as no kernel route is there.
const NOT_KERNEL_ROUTES: &[&str] = &[
    // The mock identity provider of `external_identity/tests.rs`.
    "/.well-known/openid-configuration",
    "/keys",
    "/token",
    // The scripted AI provider of `services/ai_tools.rs` (a test helper).
    "/chat/completions",
    "/messages",
    // Unit test routers in `routes/helpers.rs` and `routes/plugin_api.rs`.
    "/page/{id}",
    "/trips",
    "/trips/{year}",
];

/// B364: every kernel route is covered. A plugin route at the path of any
/// route the kernel's source registers, under any method, is skipped, by the
/// kernel probe or by the reserved prefixes (`services::reserved_path`).
#[test]
fn a_plugin_route_at_any_kernel_route_is_skipped() {
    run_test(async {
        let app = app();
        let kernel =
            trovato_kernel::routes::kernel_router(&app.state).with_state(app.state.clone());
        let probe = trovato_kernel::routes::plugin_api::KernelProbe::new(&kernel);
        let mut paths: Vec<String> = route_walk::registered_routes()
            .into_iter()
            .map(|route| route.path)
            .collect();
        paths.sort();
        paths.dedup();
        assert!(paths.len() > 100, "the walk found the kernel's routes");
        let menus: Vec<trovato_kernel::menu::MenuDefinition> = paths
            .iter()
            .flat_map(|path| {
                ["GET", "POST", "PUT", "DELETE"].map(|method| {
                    serde_json::from_value(json!({
                        "path": path,
                        "title": "walk",
                        "plugin": "b364_walker",
                        "callback": "walk",
                        "method": method,
                        "handler_type": "route",
                    }))
                    .expect("a menu entry")
                })
            })
            .collect();
        let built = trovato_kernel::routes::plugin_api::build_plugin_routes(
            &menus,
            1024,
            &trovato_kernel::routes::plugin_api::RouteChecks {
                kernel: Some(&probe),
                beside: None,
            },
        );
        let mut served: Vec<&str> = paths
            .iter()
            .map(String::as_str)
            .filter(|path| {
                ["GET", "POST", "PUT", "DELETE"].iter().any(|method| {
                    !built
                        .skipped
                        .iter()
                        .any(|s| s.path == *path && s.method == *method)
                })
            })
            .collect();
        served.retain(|path| !NOT_KERNEL_ROUTES.contains(path));
        assert!(
            served.is_empty(),
            "a plugin could serve a kernel route: {served:#?}"
        );
    });
}
