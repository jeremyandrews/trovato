// A failing setup step in a test should panic with its message, and the test
// harness reports it; propagating errors would only obscure where it failed.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A route with a parameter is never a navigation link (BG78).
//!
//! `trovato_blog` registers `/blog` ("Blog") and `/blog/:slug` ("Post"). A site
//! without a `main` config menu draws the plugins' root entries as its main
//! navigation, and before BG78 that drew a "Post" link to the literal
//! `/blog/:slug` on every site: a route pattern, not a page anyone can open.
//!
//! These tests boot a single site and a `host` mode app whose only plugins are
//! `trovato_blog` and `trovato_media`, and read the stock `templates/page.html`
//! front page. On the single site the `site-nav` holds the real page (`/blog`),
//! not `/media` (no public page since the files moved into media), and no link
//! carries a `:` or `{`. On a hosted site `/blog` is in the site's own main
//! menu, which a tile draws, and on the network host and the hosted site no
//! navigation of any kind holds a pattern or, since BG79, a plugin entry.
//! A post aliased to `/blog/<slug>` still answers 200: leaving the pattern
//! out of navigation takes no page away. That the pattern still matches as a
//! route is the registry's own unit test (`menu::registry`).
//!
//! Requires Postgres + Redis and the plugins built
//! (`./scripts/ci-build-plugins.sh`).

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateUrlAlias, UrlAlias};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg78-route-pattern-test.invalid";
const BASE_DOMAIN: &str = "bg78-route-pattern-test.invalid";
const PASSWORD: &str = "test-password-123";
const PLUGINS: [&str; 2] = ["trovato_blog", "trovato_media"];

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static SINGLE_SITE: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app(TenantResolution::Host)))
            .join()
            .expect("route pattern test app init thread panicked")
    })
}

/// The same app on an install that hosts no sites.
fn single_site() -> &'static TestApp {
    SINGLE_SITE.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app(TenantResolution::Default)))
            .join()
            .expect("single site test app init thread panicked")
    })
}

/// A plugins directory holding the two plugins and nothing else, so no other
/// plugin a test elsewhere left enabled adds entries of its own.
fn plugins_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a plugins directory");
    for name in PLUGINS {
        let from = common::project_root().join("plugins").join(name);
        let to = dir.path().join(name);
        std::fs::create_dir_all(to.join("migrations")).unwrap();
        for file in [format!("{name}.wasm"), format!("{name}.info.toml")] {
            std::fs::copy(from.join(&file), to.join(&file))
                .unwrap_or_else(|e| panic!("copy {name}/{file} (build the plugins first): {e}"));
        }
        for migration in std::fs::read_dir(from.join("migrations")).unwrap() {
            let migration = migration.unwrap().path();
            std::fs::copy(
                &migration,
                to.join("migrations").join(migration.file_name().unwrap()),
            )
            .unwrap();
        }
    }
    dir
}

/// The app, on a scratch database of its own where both plugins stay enabled:
/// a new site's main menu holds `/blog` only while `trovato_blog` is, which on
/// the shared database is true for the moment of a boot. It boots from a
/// plugins directory that is removed again once the boot has loaded the
/// plugins: a static is never dropped, so a directory kept beside the app
/// would outlive the process. Nothing these tests request reads the directory
/// after the boot (only the plugin admin pages do).
async fn build_app(mode: TenantResolution) -> TestApp {
    let db = common::migrated_db::migrated_scratch_db("bg78").await;
    let url = db.url();
    for name in PLUGINS {
        trovato_kernel::plugin::status::install_plugin(db.pool(), name, "1.0.0")
            .await
            .expect("enable the plugin");
    }
    db.keep_until_exit().await;
    let dir = plugins_dir();
    let path = dir.path().to_path_buf();
    let app = TestApp::with_config(move |config| {
        config.database_url = url;
        config.plugins_dirs = vec![path];
        config.disabled_plugins = Vec::new();
        config.database_max_connections = 8;
        if mode == TenantResolution::Host {
            config.runtime.tenant_resolution = mode;
            config.runtime.network_host = Some(NETWORK_HOST.to_string());
            config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
        }
    })
    .await;
    dir.close().expect("remove the plugins directory");
    app
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    // Autoescape writes `/` as `&#x2F;`; read the page as a browser does.
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

/// A hosted site owned by `owner`, with its own domain, removed with every
/// row on it.
async fn hosted_site(app: &TestApp, owner: Uuid) -> (String, Uuid) {
    let tag = suffix();
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        "BG78 blog",
        &format!("bg78-{tag}"),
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
            "DELETE FROM config_stage_association WHERE target_revision_id IN \
             (SELECT id FROM config_revision WHERE tenant_id = $1)",
            "DELETE FROM config_revision WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM redirect WHERE tenant_id = $1",
            "DELETE FROM item WHERE kind = 7 AND tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    let hostname = created.primary_domain.expect("a primary domain");
    // Read the new domain into this app's directory now, rather than waiting
    // for the background reload.
    app.state
        .tenant_domains()
        .reload_from_db(&app.db)
        .await
        .expect("reload the domain directory");
    assert_eq!(
        app.state.tenant_domains().lookup(&hostname).map(|t| t.id),
        Some(tenant),
        "{hostname} routes to its site"
    );
    (hostname, tenant)
}

/// A site administrator, removed when the test ends: their id and name.
async fn admin(app: &TestApp) -> (Uuid, String) {
    let name = format!("bg78_admin_{}", suffix());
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
async fn login_on(app: &TestApp, host: &str, name: &str) -> String {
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

async fn get(app: &TestApp, host: &str, path: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

/// The main menu list of the page's `<nav class="site-nav">`: the links the
/// site draws as its navigation, the account area left out.
fn main_nav(html: &str) -> &str {
    let start = html
        .find("<nav class=\"site-nav\"")
        .unwrap_or_else(|| panic!("no site-nav on the page: {html}"));
    let nav = &html[start..];
    let list = nav
        .find("<ul class=\"site-nav__menu\"")
        .expect("the site-nav main menu list");
    let nav = &nav[list..];
    let end = nav.find("</ul>").expect("the end of the main menu list");
    &nav[..end]
}

/// Every `href` in `html`.
fn hrefs(html: &str) -> Vec<&str> {
    html.split("href=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect()
}

/// Every link of the page's navigation: the whole `site-nav` of a header that
/// has one, account area and all, and every menu tile.
fn all_nav_links(html: &str) -> Vec<&str> {
    let mut links = tile_links(html);
    if let Some(start) = html.find("<nav class=\"site-nav\"") {
        let end = html[start..].find("</nav>").expect("end of site-nav") + start;
        links.extend(hrefs(&html[start..end]));
    }
    links
}

/// The links every menu tile on the page draws, as a list or as one of the
/// standard menus.
fn tile_links(html: &str) -> Vec<&str> {
    html.split("<nav class=\"")
        .skip(1)
        .filter(|rest| {
            ["tile-menu\"", "main-nav\"", "menu-row "]
                .iter()
                .any(|class| rest.starts_with(class))
        })
        .flat_map(|rest| hrefs(&rest[..rest.find("</nav>").expect("the end of the tile")]))
        .collect()
}

/// `links`, the main navigation of the front page on `host`, hold the real
/// page when `posts`, never the media grid, and nothing the page draws as
/// navigation is a route pattern.
fn assert_nav_has_pages_and_no_patterns(host: &str, html: &str, links: &[&str], posts: bool) {
    assert!(
        links.contains(&"/blog") == posts && !links.contains(&"/media"),
        "the real page (expected: {posts}), and no media grid, is the navigation on {host}: {links:?}"
    );
    let patterns: Vec<&str> = all_nav_links(html)
        .into_iter()
        .filter(|href| href.contains(':') || href.contains('{'))
        .collect();
    assert!(
        patterns.is_empty(),
        "no navigation link on {host} is a route pattern: {patterns:?}"
    );
}

/// A single site without a `main` menu draws the plugins' entries: the page,
/// never the pattern.
#[test]
fn a_single_sites_front_page_draws_no_route_pattern() {
    run_test(async {
        let app = single_site();
        let (status, html) = get(app, "localhost", "/", "").await;
        assert_eq!(status, StatusCode::OK, "front page of a single site");
        assert_nav_has_pages_and_no_patterns("localhost", &html, &hrefs(main_nav(&html)), true);
    });
}

/// The network's own site has no main menu on this database, and no plugin
/// entry stands in for one.
#[test]
fn the_network_front_page_draws_no_route_pattern() {
    run_test(async {
        let app = app();
        let (_, name) = admin(app).await;
        let cookies = login_on(app, NETWORK_HOST, &name).await;
        let (status, html) = get(app, NETWORK_HOST, "/", &cookies).await;
        assert_eq!(status, StatusCode::OK, "front page on {NETWORK_HOST}");
        assert_nav_has_pages_and_no_patterns(NETWORK_HOST, &html, &hrefs(main_nav(&html)), false);
    });
}

#[test]
fn a_hosted_sites_front_page_draws_no_route_pattern_and_its_posts_still_open() {
    run_test(async {
        let app = app();
        let (owner, name) = admin(app).await;
        let (host, tenant) = hosted_site(app, owner).await;
        let cookies = login_on(app, &host, &name).await;

        let (status, html) = get(app, &host, "/", &cookies).await;
        assert_eq!(status, StatusCode::OK, "front page on {host}");
        assert!(
            !html.contains("class=\"site-nav__menu\""),
            "the tile draws the menu, so the header draws none"
        );
        assert_nav_has_pages_and_no_patterns(&host, &html, &tile_links(&html), true);

        // A real post on the site, aliased to `/blog/<slug>`: leaving the
        // pattern out of navigation takes no page away.
        let slug = format!("bg78-post-{}", suffix());
        let scope = Scope {
            tenant,
            network_host: false,
        };
        let administrator = UserContext::administrator(owner, vec!["administer site".to_string()]);
        let author = app.account_on(tenant, owner).await;
        let alias = format!("/blog/{slug}");
        let db = app.db.clone();
        let alias_for_scope = alias.clone();
        tenant_scope::scope(scope, async move {
            let id = app
                .state
                .items()
                .create(
                    CreateItem {
                        item_type: "blog".to_string(),
                        title: "A BG78 post".to_string(),
                        author_id: author,
                        status: Some(1),
                        promote: Some(1),
                        sticky: Some(0),
                        fields: Some(json!({ "field_body": { "value": "Post body." } })),
                        stage_id: Some(LIVE_STAGE_ID),
                        language: Some("en".to_string()),
                        log: Some("route pattern test".to_string()),
                    },
                    &administrator,
                )
                .await
                .expect("create a blog post")
                .id;
            UrlAlias::create(
                &db,
                CreateUrlAlias {
                    source: format!("/item/{id}"),
                    alias: alias_for_scope,
                    language: Some("en".to_string()),
                    stage_id: Some(LIVE_STAGE_ID),
                },
            )
            .await
            .expect("alias the post");
        })
        .await;

        let (status, body) = get(app, &host, &alias, &cookies).await;
        assert_eq!(status, StatusCode::OK, "GET {alias} on {host}");
        assert!(body.contains("A BG78 post"), "the post at {alias}: {body}");
    });
}
