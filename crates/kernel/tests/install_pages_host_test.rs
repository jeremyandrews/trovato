#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Install pages exist on the install only (BG102).
//!
//! A page whose data or setting belongs to the whole install (the system
//! log, the AI providers, the plugin list) is served on a single site and on
//! the network host, and answers the not found page on a Site's own host,
//! even to an administrator signed in there; it is absent from the Site's
//! sidebar, dashboard and admin search too. A page that belongs to the Site
//! (content) is served on all three.
//!
//! Requires Postgres + Redis. Builds its own `host` mode app, once for every
//! test in this file, and a single site app.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg102-install-test.invalid";
const BASE_DOMAIN: &str = "bg102-install-test.invalid";
const PASSWORD: &str = "test-password-123";

/// Three install pages: the system log, the AI providers, the plugin list.
const INSTALL_PAGES: [&str; 3] = [
    "/admin/reports/log",
    "/admin/system/ai-providers",
    "/admin/plugins",
];
/// A page that belongs to the Site it is opened on.
const SITE_PAGE: &str = "/admin/content";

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
    let name = format!("bg102_{tag}_{}", suffix());
    let mail = format!("{name}@bg102-install-test.invalid");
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

/// Remove the Site `machine_name` and every row it holds when the test ends.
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
        let _ = trovato_kernel::plugin::site_plugins::reload(&db).await;
    });
}

/// A Site made through the production service, owned by a fresh account:
/// its host.
async fn seed_site(app: &TestApp, label: &str) -> String {
    let owner = account(app, "owner", false).await;
    let machine = format!("{label}-{}", suffix());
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
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    host
}

/// The hrefs of the admin sidebar on `html`.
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

/// The sidebar links of every group that holds an install page: each group's
/// landing page draws the sidebar with its own group open.
async fn sidebar_every_group(app: &TestApp, host: &str, cookies: &str) -> Vec<String> {
    let mut links = Vec::new();
    for slug in ["extend", "config", "reports"] {
        let (_, html) = get(app, host, cookies, &format!("/admin/{slug}/overview")).await;
        if html.contains("id=\"admin-nav\"") {
            links.extend(sidebar_links(&html));
        }
    }
    links
}

/// An administrator signed in on a Site's host gets the not found page for
/// each install page, and the Site's content page; on the network host and
/// on a single site every one of them is served.
#[test]
fn install_pages_answer_not_found_on_a_site_and_serve_on_the_install() {
    run_test(async {
        let app = host_app();
        let site = seed_site(app, "bg102-a").await;
        let site_admin = account(app, "siteadmin", true).await;
        let on_site = login_as(app, &site, &site_admin.name).await;
        let network_admin = account(app, "netadmin", true).await;
        let on_network = login_as(app, NETWORK_HOST, &network_admin.name).await;
        let single = single_app();
        let single_admin = account(single, "single", true).await;
        let on_single = login_as(single, "localhost", &single_admin.name).await;

        for path in INSTALL_PAGES {
            assert_eq!(
                get(app, &site, &on_site, path).await.0,
                StatusCode::NOT_FOUND,
                "a Site's host: {path}"
            );
            assert_eq!(
                get(app, NETWORK_HOST, &on_network, path).await.0,
                StatusCode::OK,
                "the network host: {path}"
            );
            assert_eq!(
                get(single, "localhost", &on_single, path).await.0,
                StatusCode::OK,
                "a single site: {path}"
            );
        }
        assert_eq!(
            get(app, &site, &on_site, SITE_PAGE).await.0,
            StatusCode::OK,
            "a Site's host: {SITE_PAGE}"
        );
        assert_eq!(
            get(app, NETWORK_HOST, &on_network, SITE_PAGE).await.0,
            StatusCode::OK,
            "the network host: {SITE_PAGE}"
        );
        assert_eq!(
            get(single, "localhost", &on_single, SITE_PAGE).await.0,
            StatusCode::OK,
            "a single site: {SITE_PAGE}"
        );
    });
}

/// On a Site's host an administrator's sidebar, dashboard and admin search
/// name no install page; on the network host and a single site they do.
#[test]
fn install_pages_are_listed_on_the_install_only() {
    run_test(async {
        let app = host_app();
        let site = seed_site(app, "bg102-b").await;
        let site_admin = account(app, "siteadmin", true).await;
        let on_site = login_as(app, &site, &site_admin.name).await;
        let network_admin = account(app, "netadmin", true).await;
        let on_network = login_as(app, NETWORK_HOST, &network_admin.name).await;
        let single = single_app();
        let single_admin = account(single, "single", true).await;
        let on_single = login_as(single, "localhost", &single_admin.name).await;

        let listed = |html: &str, path: &str| html.contains(&format!("href=\"{path}\""));
        let site_sidebar = sidebar_every_group(app, &site, &on_site).await;
        let (status, site_dashboard) = get(app, &site, &on_site, "/admin").await;
        assert_eq!(status, StatusCode::OK);
        for path in INSTALL_PAGES {
            assert!(
                !site_sidebar.iter().any(|l| l == path),
                "a Site's sidebar lists {path}"
            );
            assert!(
                !listed(&site_dashboard, path),
                "a Site's dashboard names {path}"
            );
        }
        for q in ["log", "providers", "plugins"] {
            let (_, found) = get(app, &site, &on_site, &format!("/admin/search?q={q}")).await;
            for path in INSTALL_PAGES {
                assert!(
                    !listed(&found, path),
                    "a Site's admin search for {q} finds {path}"
                );
            }
        }
        // Nor does the line under the dashboard's heading lead to the AI
        // switch, an install page, where it does not exist.
        assert!(
            !listed(&site_dashboard, "/admin/system/ai"),
            "a Site's dashboard leads to the AI switch"
        );
        let (_, network_dashboard) = get(app, NETWORK_HOST, &on_network, "/admin").await;
        assert!(
            listed(&network_dashboard, "/admin/system/ai"),
            "the network dashboard leads to the AI switch"
        );
        assert!(
            site_sidebar.iter().any(|l| l == SITE_PAGE)
                || sidebar_links(&site_dashboard)
                    .iter()
                    .any(|l| l == SITE_PAGE),
            "a Site's sidebar keeps {SITE_PAGE}"
        );

        for (app, host, cookies) in [
            (app, NETWORK_HOST, on_network.as_str()),
            (single, "localhost", on_single.as_str()),
        ] {
            let links = sidebar_every_group(app, host, cookies).await;
            for path in INSTALL_PAGES {
                assert!(links.iter().any(|l| l == path), "{host}: sidebar {path}");
            }
        }
    });
}

/// Every page the registry tags [`At::Install`] answers the not found page
/// on a Site's host, to an administrator signed in there, whether it is
/// asked for or posted to: the shared host check covers each router that
/// serves one.
#[test]
fn every_install_page_is_not_found_on_a_site() {
    use trovato_kernel::routes::admin_nav::{At, LINKS};
    run_test(async {
        let app = host_app();
        let site = seed_site(app, "bg102-c").await;
        let site_admin = account(app, "siteadmin", true).await;
        let on_site = login_as(app, &site, &site_admin.name).await;
        let install: Vec<&str> = LINKS
            .iter()
            .filter(|l| l.at == At::Install)
            .map(|l| l.href)
            .collect();
        assert!(install.len() >= INSTALL_PAGES.len());
        for path in install {
            assert_eq!(
                get(app, &site, &on_site, path).await.0,
                StatusCode::NOT_FOUND,
                "a Site's host: GET {path}"
            );
            let response = app
                .request_with_cookies(
                    Request::post(path)
                        .header(header::HOST, site.as_str())
                        .header("content-type", "application/x-www-form-urlencoded")
                        .header("accept", "text/html")
                        .body(Body::from("_token=none"))
                        .unwrap(),
                    &on_site,
                )
                .await;
            let status = response.status();
            assert!(
                status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED,
                "a Site's host: POST {path} answered {status}"
            );
        }
    });
}
