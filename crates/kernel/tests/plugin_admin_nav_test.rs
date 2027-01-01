#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A plugin's own admin page gets the kernel's admin sidebar, and a plugin can
//! add its own link and card to it (BL-162).
//!
//! Before this existed, `routes::plugin_api::themed_response` rendered a
//! plugin's `/admin/...` page into `page--admin.html` without ever building
//! the `admin_nav` context `helpers::render_admin_template` builds for a
//! kernel admin page, so the sidebar was empty. And there was no way for a
//! plugin to add a link or a card to that sidebar at all: `routes::admin_nav`
//! `LINKS` and `CARDS` were fixed Rust arrays. `plugins/test_plugin_api`
//! declares one admin screen — `/admin/tpa/dashboard`, gated on `write test
//! notes` — through `tap_admin_nav`, the fixture this file drives.
//!
//! Requires Postgres + Redis and the fixture `.wasm` built into
//! `plugins/test_plugin_api/`, exactly like `plugin_api_test.rs`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::TestApp;

const PLUGIN: &str = "test_plugin_api";
const PERM_WRITE: &str = "write test notes";
const DASHBOARD_PATH: &str = "/admin/tpa/dashboard";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &[PLUGIN],
                build_app(),
            ))
        })
        .join()
        .expect("plugin admin nav fixture app init thread panicked")
    })
}

/// A second app on the same database with no `ENCRYPTION_KEY`, at an address
/// where passkeys do not work: nobody could set a second factor up there
/// (B676).
fn plain_app() -> &'static TestApp {
    static PLAIN: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    PLAIN.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &[PLUGIN],
                build_app_with(|config| {
                    config.encryption_key = None;
                    config.site_url = "http://intranet.example".to_string();
                    config.runtime.site_url = "http://intranet.example".to_string();
                }),
            ))
        })
        .join()
        .expect("plugin admin nav plain app init thread panicked")
    })
}

async fn build_app() -> TestApp {
    build_app_with(|_| {}).await
}

async fn build_app_with(
    customize: impl FnOnce(&mut trovato_kernel::config::Config) + Send + 'static,
) -> TestApp {
    trovato_test_utils::env::load_dotenv();

    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("failed to connect for fixture setup");
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
    pool.close().await;

    TestApp::with_config(|config| {
        config.site_url = "http://localhost:3000".to_string();
        config.smtp_host = None;
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
        customize(config);
    })
    .await
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
    )
}

/// The `href`s inside the admin sidebar, same extraction `admin_sidebar_test`
/// uses.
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

async fn disable_plugin(app: &TestApp) {
    common::plugin_turns::switch_plugins_off(&app.db, &[PLUGIN]).await;
}

/// **The finding, closed.** A plugin's own admin page, reached through
/// `themed_response`, renders inside the kernel's `page--admin.html` with the
/// real sidebar — not the empty one `themed_response` used to build — and the
/// plugin's own link in it, for an administrator.
#[test]
fn a_plugin_admin_page_renders_the_kernel_sidebar_with_the_plugins_own_link() {
    common::run_test(async {
        let app = app();
        let (_id, cookies) = common::user_holding(
            app,
            "b162admin",
            &[
                "access administration pages",
                "edit any content",
                PERM_WRITE,
            ],
        )
        .await;

        let (status, html) = get(app, &cookies, DASHBOARD_PATH).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains(
                r#"<nav class="admin-sidebar" id="admin-nav" aria-label="Administration">"#
            ),
            "the plugin's admin page must render inside the kernel admin shell: {html}"
        );
        let links = sidebar_links(&html);
        assert!(
            links.iter().any(|l| l == "/admin/content"),
            "the plugin's admin page must carry the kernel's own sidebar links: {links:?}"
        );
        assert!(
            links.iter().any(|l| l == DASHBOARD_PATH),
            "the plugin's own link must be in its own sidebar: {links:?}"
        );
        assert!(
            html.contains(&format!(
                r#"<a class="admin-nav__link" href="{DASHBOARD_PATH}" aria-current="page">"#
            )),
            "the plugin's link must be the highlighted one on its own page"
        );
        assert!(
            html.contains(r#"<h1 class="page-title">TPA Dashboard</h1>"#),
            "the plugin's admin page must carry the same heading a kernel admin page does"
        );
        assert!(
            html.contains("tpa-admin-content"),
            "the plugin's own content must still render: {html}"
        );

        disable_plugin(app).await;
    });
}

/// A viewer without the plugin link's permission does not see it — on the
/// plugin's own admin page, and on a kernel one.
/// A plugin's admin page, reached at a public address, carries the site
/// problems banner for a holder of `administer site`, as a kernel admin page
/// does (B497).
#[test]
fn a_plugin_admin_page_carries_the_site_problems_banner_for_an_administrator() {
    common::run_test(async {
        let app = app();
        let (_id, cookies) = common::user_holding(
            app,
            "b497plugin",
            &["access administration pages", PERM_WRITE, "administer site"],
        )
        .await;
        let response = app
            .request_with_cookies(
                Request::get(DASHBOARD_PATH)
                    .header(axum::http::header::HOST, "example.com")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&bytes);
        assert!(
            html.contains("This site&#x27;s address is not set"),
            "{html}"
        );
        assert!(html.contains("This site cannot send email: no mail transport"));
    });
}

/// A plugin's admin page carries the warning that the second factor a role
/// requires by default is not asked for, on a server where nobody could set
/// one up, as a kernel admin page does (B676).
#[test]
fn a_plugin_admin_page_carries_the_second_factor_warning() {
    common::run_test(async {
        let app = plain_app();
        // A role made now requires a factor by default.
        let role = app
            .state
            .roles()
            .create_with(&common::owned_name("b676plugin"), false)
            .await
            .unwrap();
        common::track_test_role(&app.db, role.id);
        let (_id, cookies) = common::user_holding(
            app,
            "b676plugin",
            &["access administration pages", PERM_WRITE, "administer site"],
        )
        .await;
        let (status, html) = get(app, &cookies, DASHBOARD_PATH).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("tpa-admin-content"), "{html}");
        assert!(html.contains("is not asked for"), "no warning: {html}");
    });
}

/// A plugin's admin page tells a holder of `use stages` where they work and
/// carries the switch form, as every kernel admin page does (B431).
#[test]
fn a_plugin_admin_page_carries_the_stage_indicator() {
    common::run_test(async {
        let app = app();
        let (id, cookies) = common::user_holding(
            app,
            "b431plugin",
            &["access administration pages", PERM_WRITE, "use stages"],
        )
        .await;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await
                .ok();
        });
        let (status, html) = get(app, &cookies, DASHBOARD_PATH).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("Editing Live"), "{html}");
        let form = common::form_in(&html, "stage_switch_form")
            .unwrap_or_else(|| panic!("the switch form must be on the page: {html}"));
        assert!(form.contains("action=\"/admin/stage/select\""), "{form}");
        assert!(
            form.contains(&format!("value=\"{DASHBOARD_PATH}\"")),
            "the switch returns to the plugin's page: {form}"
        );
    });
}

#[test]
fn a_viewer_without_the_permission_does_not_see_the_plugin_link() {
    common::run_test(async {
        let app = app();
        let (_id, cookies) =
            common::user_holding(app, "b162nolink", &["access administration pages"]).await;

        // The route's own check refuses the page itself, and the themed 403
        // a browser gets back draws the admin sidebar for this viewer, without
        // the link to the page it just refused.
        let response = app
            .request_with_cookies(
                Request::get(DASHBOARD_PATH)
                    .header("accept", "text/html")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let refused = String::from_utf8_lossy(
            &axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
                .await
                .unwrap(),
        )
        .replace("&#x2F;", "/");
        assert_eq!(status, StatusCode::FORBIDDEN);
        let links = sidebar_links(&refused);
        assert!(
            links.iter().any(|l| l == "/admin"),
            "the 403 page carries the admin sidebar: {links:?}"
        );
        assert!(
            !links.iter().any(|l| l == DASHBOARD_PATH),
            "the 403 page's sidebar must not offer the refused link: {links:?}"
        );

        // And the link is absent from a kernel admin page's sidebar too — the
        // sidebar is filtered the same way everywhere, not only on the
        // plugin's own page.
        let (status, html) = get(app, &cookies, "/admin").await;
        assert_eq!(status, StatusCode::OK);
        let links = sidebar_links(&html);
        assert!(
            !links.iter().any(|l| l == DASHBOARD_PATH),
            "a viewer without {PERM_WRITE:?} must not see the plugin's link: {links:?}"
        );
    });
}

/// A plugin-declared card appears on `/admin` only for a viewer holding its
/// permission, and the kernel's own cards are unaffected either way.
#[test]
fn the_dashboard_card_is_gated_on_the_plugins_permission_and_kernel_cards_are_unchanged() {
    common::run_test(async {
        let app = app();
        let (_id, holder_cookies) = common::user_holding(
            app,
            "b162card",
            &[
                "access administration pages",
                "edit any content",
                PERM_WRITE,
            ],
        )
        .await;
        let (_id2, other_cookies) = common::user_holding(
            app,
            "b162nocard",
            &["access administration pages", "edit any content"],
        )
        .await;

        let (status, with_card) = get(app, &holder_cookies, "/admin").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            with_card.contains("Notes written through the test plugin API."),
            "the holder must see the plugin's card"
        );

        let (status, without_card) = get(app, &other_cookies, "/admin").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            !without_card.contains("Notes written through the test plugin API."),
            "a viewer without the permission must not see the plugin's card"
        );

        // Neither response's sidebar or dashboard dropped a kernel entry both
        // viewers hold the permission for.
        for html in [&with_card, &without_card] {
            assert!(
                sidebar_links(html).iter().any(|l| l == "/admin/content"),
                "a kernel link must still be offered: {html}"
            );
            assert!(
                dashboard_card_titles(html).iter().any(|t| t == "Content"),
                "the kernel's Content card must still be offered: {:?}",
                dashboard_card_titles(html)
            );
        }

        disable_plugin(app).await;
    });
}

/// The titles of the dashboard's cards, read from the dashboard grid alone so
/// a sidebar link with the same address cannot stand in for a missing card.
fn dashboard_card_titles(html: &str) -> Vec<String> {
    let start = html
        .find(r#"<div class="dashboard-grid">"#)
        .expect("the dashboard has its card grid");
    html[start..]
        .split(r#"<section class="admin-card dashboard-card""#)
        .skip(1)
        .filter_map(|card| {
            let open = card.find("<h3")?;
            let from = open + card[open..].find('>')? + 1;
            let to = card[from..].find("</h3>")? + from;
            // The heading's text: its icon chip and link tags removed.
            let mut text = String::new();
            let mut in_tag = false;
            for c in card[from..to].chars() {
                match c {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    _ if !in_tag => text.push(c),
                    _ => {}
                }
            }
            Some(text.trim().to_string())
        })
        .collect()
}

/// The page a plugin declares is found by admin search under Plugins, for a
/// viewer holding its permission, and not for one who does not; the
/// palette's suggestions agree.
#[test]
fn admin_search_finds_a_plugins_declared_page_only_for_a_holder() {
    common::run_test(async {
        let app = app();
        let (_id, holder) =
            common::user_holding(app, "b199tpa", &["access administration pages", PERM_WRITE])
                .await;
        let (_id, other) =
            common::user_holding(app, "b199tpa-no", &["access administration pages"]).await;

        let (status, html) = get(app, &holder, "/admin/search?q=tpa+dashboard").await;
        assert_eq!(status, StatusCode::OK);
        let start = html
            .find(r#"aria-labelledby="search-results-plugins""#)
            .expect("a Plugins group");
        let group = &html[start..start + html[start..].find("</section>").unwrap()];
        assert!(
            group.contains(&format!(r#"href="{DASHBOARD_PATH}""#)),
            "{group}"
        );
        let (_, json) = get(app, &holder, "/admin/search/suggest?q=tpa+dashboard").await;
        assert!(json.contains(DASHBOARD_PATH), "{json}");

        let (status, html) = get(app, &other, "/admin/search?q=tpa+dashboard").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!html.contains(&format!(r#"href="{DASHBOARD_PATH}""#)));
        let (_, json) = get(app, &other, "/admin/search/suggest?q=tpa+dashboard").await;
        assert!(!json.contains(DASHBOARD_PATH), "{json}");

        disable_plugin(app).await;
    });
}

/// The page a plugin declares is found by admin search under Plugins by a
/// keyword it declared through `AdminNavDefinition::with_keywords`, a word
/// that appears in neither its label, its section nor its card description,
/// for a viewer holding its permission, and not for one who does not.
#[test]
fn admin_search_finds_a_plugins_page_by_its_declared_keyword() {
    common::run_test(async {
        let app = app();
        let (_id, holder) =
            common::user_holding(app, "b250tpa", &["access administration pages", PERM_WRITE])
                .await;
        let (_id, other) =
            common::user_holding(app, "b250tpa-no", &["access administration pages"]).await;

        let (status, html) = get(app, &holder, "/admin/search?q=scratchpad").await;
        assert_eq!(status, StatusCode::OK);
        let start = html
            .find(r#"aria-labelledby="search-results-plugins""#)
            .expect("a Plugins group");
        let group = &html[start..start + html[start..].find("</section>").unwrap()];
        assert!(
            group.contains(&format!(r#"href="{DASHBOARD_PATH}""#)),
            "{group}"
        );
        let (status, json) = get(app, &holder, "/admin/search/suggest?q=scratchpad").await;
        assert_eq!(status, StatusCode::OK, "{json}");
        assert!(json.contains(DASHBOARD_PATH), "{json}");

        let (status, html) = get(app, &other, "/admin/search?q=scratchpad").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!html.contains(&format!(r#"href="{DASHBOARD_PATH}""#)));
        let (status, json) = get(app, &other, "/admin/search/suggest?q=scratchpad").await;
        assert_eq!(status, StatusCode::OK, "{json}");
        assert!(!json.contains(DASHBOARD_PATH), "{json}");

        disable_plugin(app).await;
    });
}
