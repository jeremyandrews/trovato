#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The network screens in the admin navigation, and the plugin screen of a
//! site (BG68).
//!
//! On the network host in `host` mode a network administrator finds a
//! Network group (sites, plugins per site) in the sidebar, on the dashboard
//! and in admin search; nobody else does, and nobody does on a site's own
//! host or on a single site, not even a site administrator. A site's owner
//! (`administer site plugins`) finds `/admin/config/plugins` under
//! Configuration on the site, lists the plugins the site is offered and
//! switches the optional ones on and off; the page does not exist on the
//! network host or on a single site, and a crafted post cannot switch what
//! the site is not offered.
//!
//! Requires Postgres + Redis. Builds its own `host` mode app, once for every
//! test in this file, and a single site app.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, form_fields, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
use trovato_kernel::services::site_roles;
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg68-screen-test.invalid";
const BASE_DOMAIN: &str = "bg68-screen-test.invalid";
const PASSWORD: &str = "test-password-123";

/// The page of a site's plugins.
const PAGE: &str = "/admin/config/plugins";
/// The form every switch button of the page belongs to.
const FORM: &str = "site_plugins_form";

/// The catalogue plugins this file alone names, one for each way of being
/// offered: a `plugin_status` row and an in-memory enabling, no code.
const CHOICE_A: &str = "bg68_choice_alpha";
const CHOICE_B: &str = "bg68_choice_beta";
const REQUIRED: &str = "bg68_required_core";
const NETWORK_ONLY: &str = "bg68_network_only";
const ASSIGNED: &str = "bg68_operator_assigned";
const CATALOGUE: [(&str, SitePolicy); 5] = [
    (CHOICE_A, SitePolicy::SiteChoice),
    (CHOICE_B, SitePolicy::SiteChoice),
    (REQUIRED, SitePolicy::Required),
    (NETWORK_ONLY, SitePolicy::NetworkOnly),
    (ASSIGNED, SitePolicy::OperatorAssigned),
];

/// Taken by every test that owns the catalogue rows above, in every process
/// on the database.
static CATALOGUE_TURN: common::SiteLock = common::SiteLock::new("plugin:bg68_catalogue");

static HOST_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static SINGLE_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn host_app() -> &'static TestApp {
    HOST_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                TestApp::with_config(|config| {
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.database_max_connections = 8;
                })
                .await
            })
        })
        .join()
        .expect("host-mode test app init thread panicked")
    })
}

fn single_app() -> &'static TestApp {
    SINGLE_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(TestApp::new()))
            .join()
            .expect("single site test app init thread panicked")
    })
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

/// An account, removed when the test ends.
async fn account(app: &TestApp, tag: &str, admin: bool) -> trovato_kernel::models::User {
    let name = format!("bg68_{tag}_{}", suffix());
    let mail = format!("{name}@bg68-screen-test.invalid");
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

/// The session cookies of `name` signed in on `host`.
async fn login_as(app: &TestApp, host: &str, name: &str) -> String {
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

async fn get(app: &TestApp, host: &str, cookies: &str, path: &str) -> (StatusCode, String) {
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

async fn post(
    app: &TestApp,
    host: &str,
    cookies: &str,
    path: &str,
    body: String,
) -> (StatusCode, Option<String>) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header(header::HOST, host)
                .header("content-type", "application/x-www-form-urlencoded")
                .header("accept", "text/html")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (status, location)
}

/// The value of the hidden input `name` on `html`: what a browser posts back.
fn hidden(html: &str, name: &str) -> String {
    let marker = format!("name=\"{name}\" value=\"");
    let from = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no hidden input {name}"))
        + marker.len();
    html[from..from + html[from..].find('"').unwrap()].to_string()
}

/// Open [`PAGE`] on `host` and press a button of its form: post `fields` to
/// `action` with the page's token.
async fn press(
    app: &TestApp,
    host: &str,
    cookies: &str,
    action: &str,
    fields: &str,
) -> (StatusCode, Option<String>) {
    let (status, html) = get(app, host, cookies, PAGE).await;
    assert_eq!(status, StatusCode::OK, "{PAGE}: {html}");
    // What the browser posts: the token, the build id and the form's hidden
    // inputs, then the pressed button.
    let body = format!(
        "{}&_confirm={}&_confirm_label={}&{fields}",
        form_fields(&html, FORM),
        urlencoding::encode(&hidden(&html, "_confirm")),
        urlencoding::encode(&hidden(&html, "_confirm_label")),
    );
    post(app, host, cookies, action, body).await
}

/// The hrefs inside the admin sidebar.
fn sidebar_links(html: &str) -> Vec<String> {
    let start = html
        .find(r#"<nav class="admin-sidebar" id="admin-nav" aria-label="Administration">"#)
        .expect("the admin layout has its sidebar");
    let end = start + html[start..].find("</nav>").unwrap();
    html[start..end]
        .match_indices("href=\"")
        .map(|(at, _)| {
            let from = start + at + 6;
            html[from..from + html[from..].find('"').unwrap()].to_string()
        })
        .collect()
}

/// `html` without its sidebar, so an assertion about search results or a
/// landing page cannot be satisfied by the sidebar's own links.
fn without_sidebar(html: &str) -> String {
    let marker = r#"<nav class="admin-sidebar" id="admin-nav" aria-label="Administration">"#;
    let start = html.find(marker).expect("the admin layout has its sidebar");
    let end = start + html[start..].find("</nav>").expect("sidebar closes");
    format!("{}{}", &html[..start], &html[end..])
}

/// The text of each error notice on `html`.
fn errors_of(html: &str) -> Vec<String> {
    html.split("notice notice--error")
        .skip(1)
        .filter_map(|part| part.split("</div>").next())
        .map(|part| {
            part.rsplit("</strong>")
                .next()
                .unwrap_or(part)
                .trim()
                .to_string()
        })
        .collect()
}

/// Remove the site `machine_name` and every row it holds when the test ends.
fn own_site(app: &TestApp, machine_name: &str) {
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

/// A site made through the production service, owned by `owner`: its
/// machine name, its id and its host.
async fn seed_site(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid, String) {
    let machine = format!("{label}-{}", suffix());
    own_site(app, &machine);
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
    let host = format!("{machine}.{BASE_DOMAIN}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    (machine, created.tenant.id, host)
}

/// Put [`CATALOGUE`] in the catalogue with its policies, enabled network
/// wide, until the test ends. Held under [`CATALOGUE_TURN`].
async fn catalogue(app: &'static TestApp) {
    CATALOGUE_TURN.hold().await;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for (plugin, _) in CATALOGUE {
            for sql in [
                "DELETE FROM plugin_tenant WHERE plugin = $1",
                "DELETE FROM plugin_site_policy WHERE plugin = $1",
                "DELETE FROM plugin_status WHERE name = $1",
            ] {
                let _ = sqlx::query(sql).bind(plugin).execute(&db).await;
            }
            host_app().state.set_plugin_enabled(plugin, false);
        }
        let _ = site_plugins::reload(&db).await;
    });
    for (plugin, policy) in CATALOGUE {
        trovato_kernel::plugin::status::install_plugin(&app.db, plugin, "1.0.0")
            .await
            .expect("put the probe in the catalogue");
        app.state.set_plugin_enabled(plugin, true);
        site_plugins::set_policy(&app.db, plugin, policy)
            .await
            .expect("set the probe's policy");
    }
}

/// A site with its owner signed in on its host: the catalogue is in place.
struct Site {
    machine: String,
    id: Uuid,
    host: String,
    cookies: String,
}

async fn site_with_owner(app: &'static TestApp, label: &str) -> Site {
    catalogue(app).await;
    let owner = account(app, "owner", false).await;
    let (machine, id, host) = seed_site(app, label, owner.id).await;
    let cookies = login_as(app, &host, &owner.name).await;
    Site {
        machine,
        id,
        host,
        cookies,
    }
}

/// (a) On the network host a network administrator sees the Network group in
/// the sidebar, on the dashboard and in admin search; an administrator
/// without `administer site` sees none of it.
#[test]
fn the_network_administrator_finds_the_network_screens_in_the_navigation() {
    run_test(async {
        let app = host_app();
        // A site and the catalogue, so every count has something to count.
        catalogue(app).await;
        let owner = account(app, "owner", false).await;
        let _site = seed_site(app, "counted", owner.id).await;
        let admin = account(app, "admin", true).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        // One account that may open the admin but not administer the site.
        let helper = account(app, "helper", false).await;
        common::grant_via_role(app, helper.id, &["access administration pages"]).await;
        let helper_cookies = login_as(app, NETWORK_HOST, &helper.name).await;

        let (status, dashboard) = get(app, NETWORK_HOST, &cookies, "/admin").await;
        assert_eq!(status, StatusCode::OK);
        let links = sidebar_links(&dashboard);
        for wanted in [
            "/admin/network/overview",
            "/admin/network/sites",
            "/admin/network/plugins",
        ] {
            assert!(
                links.iter().any(|l| l == wanted),
                "sidebar lacks {wanted}: {links:?}"
            );
        }
        assert!(
            dashboard.contains("class=\"admin-card dashboard-card\"")
                && dashboard.contains("href=\"/admin/network/overview\""),
            "the dashboard has a Network card"
        );
        let card = dashboard
            .split("<section class=\"admin-card dashboard-card\"")
            .skip(1)
            .find(|section| section.contains("href=\"/admin/network/overview\""))
            .and_then(|section| section.split("</section>").next())
            .expect("the Network card");
        for count in ["site", "disabled", "domain", "plugin"] {
            assert!(card.contains(count), "the card counts {count}s: {card}");
        }
        // Whole status lines, so "0 sites disabled" (right) is not mistaken for "0 sites".
        for zero in [">0 sites<", ">0 domains<", ">0 plugins offered to sites<"] {
            assert!(
                !card.contains(zero),
                "the card counts what exists, not {zero}: {card}"
            );
        }
        let (status, landing) = get(app, NETWORK_HOST, &cookies, "/admin/network/overview").await;
        assert_eq!(status, StatusCode::OK);
        let landing = without_sidebar(&landing);
        assert!(
            landing.contains("/admin/network/sites") && landing.contains("/admin/network/plugins")
        );
        let (_, found) = get(app, NETWORK_HOST, &cookies, "/admin/search?q=sites").await;
        let found = without_sidebar(&found);
        assert!(
            found.contains("href=\"/admin/network/sites\""),
            "search finds Sites"
        );
        let (_, found) = get(
            app,
            NETWORK_HOST,
            &cookies,
            "/admin/search?q=plugins+per+site",
        )
        .await;
        let found = without_sidebar(&found);
        assert!(
            found.contains("href=\"/admin/network/plugins\""),
            "search finds the plugin policies"
        );

        let (status, dashboard) = get(app, NETWORK_HOST, &helper_cookies, "/admin").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            !sidebar_links(&dashboard)
                .iter()
                .any(|l| l.starts_with("/admin/network")),
            "no Network link for someone without `administer site`"
        );
        assert!(!dashboard.contains("/admin/network"));
        assert_eq!(
            get(
                app,
                NETWORK_HOST,
                &helper_cookies,
                "/admin/network/overview"
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let (_, found) = get(app, NETWORK_HOST, &helper_cookies, "/admin/search?q=sites").await;
        assert!(!found.contains("/admin/network/"));
    });
}

/// (b) and (h) On a site's host and on a single site nothing names the
/// network screens, not even for a site administrator, and "who can" lists
/// each page where it exists.
#[test]
fn nobody_sees_the_network_screens_on_a_site_or_a_single_site() {
    run_test(async {
        let app = host_app();
        let site = site_with_owner(app, "bg68-b").await;
        let admin = account(app, "admin", true).await;
        // The administrator who signs in on the site is a site account of its
        // own: the network administrator stays on the network.
        let site_admin = account(app, "badmin", true).await;
        let on_site = login_as(app, &site.host, &site_admin.name).await;
        let single = single_app();
        let single_admin = account(single, "single", true).await;
        let single_cookies = login_as(single, "localhost", &single_admin.name).await;

        for (app, host, cookies) in [
            (app, site.host.as_str(), on_site.as_str()),
            (single, "localhost", single_cookies.as_str()),
        ] {
            let (status, dashboard) = get(app, host, cookies, "/admin").await;
            assert_eq!(status, StatusCode::OK, "{host}");
            assert!(
                !dashboard.contains("/admin/network"),
                "{host}: the dashboard"
            );
            let (_, config) = get(app, host, cookies, "/admin/config/overview").await;
            assert!(!config.contains("/admin/network"), "{host}: the sidebar");
            for path in [
                "/admin/network/overview",
                "/admin/network/sites",
                "/admin/network/plugins",
            ] {
                assert_eq!(
                    get(app, host, cookies, path).await.0,
                    StatusCode::NOT_FOUND,
                    "{host} {path}"
                );
            }
            let (_, found) = get(app, host, cookies, "/admin/search?q=sites").await;
            assert!(!found.contains("/admin/network/"), "{host}: search");
            let (_, who) = get(app, host, cookies, "/admin/people/who-can").await;
            assert!(
                !who.contains("/admin/network/"),
                "{host}: who can lists no network page"
            );
            let (_, who) = get(
                app,
                host,
                cookies,
                "/admin/people/who-can?path=/admin/network/sites",
            )
            .await;
            assert!(
                !who.contains("Who can open Sites"),
                "{host}: who can knows no such page"
            );
        }

        // "Who can" lists the site's plugin page on a site, and only there.
        let (_, who) = get(app, &site.host, &on_site, "/admin/people/who-can").await;
        assert!(
            who.contains(PAGE),
            "who can lists the plugin page on a site"
        );
        let (_, who) = get(
            app,
            &site.host,
            &on_site,
            &format!("/admin/people/who-can?path={PAGE}"),
        )
        .await;
        assert!(
            who.contains("Who can open Site plugins") && who.contains("administer site plugins")
        );
        let (_, who) = get(
            single,
            "localhost",
            &single_cookies,
            "/admin/people/who-can",
        )
        .await;
        assert!(
            !who.contains(PAGE),
            "who can lists no plugin page on a single site"
        );
        // On the network host it lists the network pages.
        let network_admin = login_as(app, NETWORK_HOST, &admin.name).await;
        let (_, who) = get(app, NETWORK_HOST, &network_admin, "/admin/people/who-can").await;
        assert!(who.contains("/admin/network/sites") && !who.contains(PAGE));
    });
}

/// (c) A site's owner finds the plugin page in the navigation, is offered the
/// choice and required plugins only, and switches a choice plugin on and off
/// with the change in effect on the next request.
#[test]
fn a_site_owner_switches_an_optional_plugin_on_and_off() {
    run_test(async {
        let app = host_app();
        let site = site_with_owner(app, "bg68-c").await;

        let (_, dashboard) = get(app, &site.host, &site.cookies, "/admin").await;
        assert!(
            sidebar_links(&dashboard).iter().any(|l| l == PAGE),
            "the sidebar links the page"
        );
        let (_, config) = get(app, &site.host, &site.cookies, "/admin/config/overview").await;
        assert!(
            config.contains(&format!("href=\"{PAGE}\"")),
            "Configuration lists the page"
        );

        let (status, page) = get(app, &site.host, &site.cookies, PAGE).await;
        assert_eq!(status, StatusCode::OK);
        for shown in [CHOICE_A, CHOICE_B, REQUIRED] {
            assert!(
                page.contains(&format!("id=\"row-plugin-{shown}\"")),
                "{shown} is listed"
            );
        }
        for hidden in [NETWORK_ONLY, ASSIGNED] {
            assert!(!page.contains(hidden), "{hidden} is not named to a site");
        }
        assert!(
            page.contains(&format!("id=\"act-on-{CHOICE_A}\"")),
            "a switch to turn it on"
        );
        assert!(!page.contains(&format!("id=\"act-on-{REQUIRED}\"")));
        assert!(
            !page.contains(&format!("id=\"act-off-{REQUIRED}\"")),
            "required is locked"
        );
        assert!(!site_plugins::active_on(site.id, CHOICE_A));

        // On.
        let (status, location) = press(
            app,
            &site.host,
            &site.cookies,
            &format!("{PAGE}/on"),
            &format!("plugin={CHOICE_A}"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location.as_deref(), Some(PAGE));
        assert!(site_plugins::active_on(site.id, CHOICE_A), "on at once");
        assert!(
            !site_plugins::active_on(site.id, CHOICE_B),
            "the other is untouched"
        );
        let (_, page) = get(app, &site.host, &site.cookies, PAGE).await;
        assert!(
            page.contains(&format!("id=\"act-off-{CHOICE_A}\"")),
            "the next request shows it on"
        );

        // Off asks first, and says what the site loses.
        let (status, location) = press(
            app,
            &site.host,
            &site.cookies,
            &format!("{PAGE}/off?confirm"),
            &format!("plugin={CHOICE_A}"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location.as_deref(), Some("/admin/confirm"));
        assert!(
            site_plugins::active_on(site.id, CHOICE_A),
            "nothing changed before the answer"
        );
        let (status, ask) = get(app, &site.host, &site.cookies, "/admin/confirm").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            ask.contains("stop working") && ask.contains("data stays"),
            "{ask}"
        );
        let body = format!("{}&plugin={CHOICE_A}", form_fields(&ask, FORM));
        let (status, _) = post(app, &site.host, &site.cookies, &format!("{PAGE}/off"), body).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(!site_plugins::active_on(site.id, CHOICE_A), "off at once");
        let (_, page) = get(app, &site.host, &site.cookies, PAGE).await;
        assert!(page.contains(&format!("id=\"act-on-{CHOICE_A}\"")));
    });
}

/// A plugin the server refused (B366) is not offered to a site that has it
/// off, and a site that has it on is told and can still turn it off.
#[test]
fn a_plugin_that_did_not_load_can_only_be_turned_off() {
    run_test(async {
        let root = tempfile::tempdir().expect("a plugins directory");
        let (on, off) = (
            format!("b366on_{}", suffix()),
            format!("b366off_{}", suffix()),
        );
        let dirs = [root.path().join("a"), root.path().join("b")];
        for name in [&on, &off] {
            for dir in &dirs {
                let dir = dir.join(name);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(
                    dir.join(format!("{name}.info.toml")),
                    format!("name = \"{name}\"\ndescription = \"d\"\nversion = \"1.0.0\"\n"),
                )
                .unwrap();
            }
        }
        let db = &host_app().db;
        let (pool, names) = (db.clone(), [on.clone(), off.clone()]);
        defer_cleanup(move || async move {
            for name in names {
                for sql in [
                    "DELETE FROM plugin_tenant WHERE plugin = $1",
                    "DELETE FROM plugin_site_policy WHERE plugin = $1",
                    "DELETE FROM plugin_status WHERE name = $1",
                ] {
                    let _ = sqlx::query(sql).bind(&name).execute(&pool).await;
                }
            }
            let _ = site_plugins::reload(&pool).await;
        });
        for name in [&on, &off] {
            trovato_kernel::plugin::status::install_plugin(db, name, "1.0.0")
                .await
                .unwrap();
        }
        let app = TestApp::with_config(|config| {
            config.runtime.tenant_resolution = TenantResolution::Host;
            config.runtime.network_host = Some(NETWORK_HOST.to_string());
            config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
            config.database_max_connections = 8;
            config.plugins_dirs = dirs.to_vec();
        })
        .await;
        for name in [&on, &off] {
            site_plugins::set_policy(db, name, SitePolicy::SiteChoice)
                .await
                .unwrap();
        }
        let owner = account(&app, "owner", false).await;
        let (machine, id, host) = seed_site(&app, "b366-site", owner.id).await;
        site_plugins::set_for_site(db, &machine, &on, true)
            .await
            .unwrap();
        let cookies = login_as(&app, &host, &owner.name).await;

        let (status, page) = get(&app, &host, &cookies, PAGE).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains(&format!("id=\"act-off-{on}\"")), "{page}");
        assert!(page.contains("it did not load on this server"));
        assert!(!page.contains(&off), "nothing to turn on");
        let server_path = root.path().display().to_string();
        assert!(!page.contains(&server_path), "no path of the server's");

        press(
            &app,
            &host,
            &cookies,
            &format!("{PAGE}/on"),
            &format!("plugin={off}"),
        )
        .await;
        assert!(!site_plugins::active_on(id, &off));
        press(
            &app,
            &host,
            &cookies,
            &format!("{PAGE}/off"),
            &format!("plugin={on}"),
        )
        .await;
        assert!(!site_plugins::active_on(id, &on), "turned off");
    });
}

/// (d) A member of the site without `administer site plugins` is refused the
/// page and the posts.
#[test]
fn a_member_without_the_permission_is_refused() {
    run_test(async {
        let app = host_app();
        let site = site_with_owner(app, "bg68-d").await;
        let author = account(app, "author", false).await;
        site_roles::add_member(&app.db, &site.machine, &author.name, &[site_roles::AUTHOR])
            .await
            .expect("add the author");
        let cookies = login_as(app, &site.host, &author.name).await;
        let (status, _) = get(app, &site.host, &cookies, PAGE).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = post(
            app,
            &site.host,
            &cookies,
            &format!("{PAGE}/on"),
            format!("plugin={CHOICE_A}"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!site_plugins::active_on(site.id, CHOICE_A));
        let (_, dashboard) = get(app, &site.host, &cookies, "/admin").await;
        assert!(!dashboard.contains(PAGE), "the page is not offered either");
    });
}

/// (e) A required plugin cannot be switched off, and a network only,
/// operator assigned or unknown plugin cannot be switched by a crafted post:
/// the last three are refused with the same words.
#[test]
fn a_crafted_post_cannot_switch_what_the_site_is_not_offered() {
    run_test(async {
        let app = host_app();
        let site = site_with_owner(app, "bg68-e").await;

        let mut answers = Vec::new();
        for (plugin, action) in [
            (REQUIRED, "off"),
            (NETWORK_ONLY, "on"),
            (ASSIGNED, "on"),
            ("bg68_no_such_plugin", "on"),
        ] {
            let (status, _) = press(
                app,
                &site.host,
                &site.cookies,
                &format!("{PAGE}/{action}"),
                &format!("plugin={plugin}"),
            )
            .await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{plugin}");
            let (_, page) = get(app, &site.host, &site.cookies, PAGE).await;
            let errors = errors_of(&page);
            assert_eq!(errors.len(), 1, "{plugin}: {errors:?}");
            assert!(
                !errors[0].contains(plugin),
                "{plugin}: the message names no plugin"
            );
            answers.push(errors[0].clone());
        }
        assert_ne!(answers[0], answers[1], "required says it is required");
        assert_eq!(answers[1], answers[2]);
        assert_eq!(answers[2], answers[3]);
        assert!(!site_plugins::active_on(site.id, NETWORK_ONLY));
        assert!(!site_plugins::active_on(site.id, ASSIGNED));
        assert!(
            site_plugins::offered_to(site.id, &app.state.network_enabled_plugins())
                .iter()
                .any(|o| o.plugin == REQUIRED && o.enabled)
        );
    });
}

/// (f) A policy the operator changes between the page and the save refuses
/// that plugin with a message, and nothing is switched.
#[test]
fn a_policy_changed_between_the_page_and_the_save_refuses_the_row() {
    run_test(async {
        let app = host_app();
        let site = site_with_owner(app, "bg68-f").await;

        let (_, page) = get(app, &site.host, &site.cookies, PAGE).await;
        let body = format!("{}&plugin={CHOICE_A}", form_fields(&page, FORM));
        // The operator withdraws the plugin after the page was drawn.
        site_plugins::set_policy(&app.db, CHOICE_A, SitePolicy::OperatorAssigned)
            .await
            .expect("change the policy");
        let (status, _) = post(app, &site.host, &site.cookies, &format!("{PAGE}/on"), body).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(!site_plugins::active_on(site.id, CHOICE_A));
        let (_, page) = get(app, &site.host, &site.cookies, PAGE).await;
        assert_eq!(errors_of(&page).len(), 1, "the refusal is said");
        assert!(!page.contains(CHOICE_A), "the plugin is no longer offered");
        // The other row was never in doubt.
        assert!(page.contains(&format!("id=\"act-on-{CHOICE_B}\"")));
    });
}

/// (g) The page does not exist on the network host or on a single site, for
/// anyone.
#[test]
fn the_plugin_page_is_absent_on_the_network_host_and_a_single_site() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let single = single_app();
        let single_admin = account(single, "single", true).await;
        let single_cookies = login_as(single, "localhost", &single_admin.name).await;
        for (app, host, cookies) in [
            (app, NETWORK_HOST, cookies.as_str()),
            (single, "localhost", single_cookies.as_str()),
        ] {
            assert_eq!(
                get(app, host, cookies, PAGE).await.0,
                StatusCode::NOT_FOUND,
                "{host} GET {PAGE}"
            );
            for path in [format!("{PAGE}/on"), format!("{PAGE}/off")] {
                let (status, _) =
                    post(app, host, cookies, &path, format!("plugin={CHOICE_A}")).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{host} POST {path}");
            }
            let (_, dashboard) = get(app, host, cookies, "/admin").await;
            assert!(
                !sidebar_links(&dashboard).iter().any(|l| l == PAGE),
                "{host}: the sidebar"
            );
            let (_, found) = get(app, host, cookies, "/admin/search?q=plugins").await;
            assert!(
                !found.contains(&format!("href=\"{PAGE}\"")),
                "{host}: search"
            );
        }
    });
}
