#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The six standard menus, drawn by `menu` tiles (BG100).
//!
//! A new site, and a site whose owner chooses a theme, is given a tile for
//! each of `main`, `footer`, `social`, `legal`, `utility` and `account`, once:
//! what the owner then does to them stays. A site from before keeps its page:
//! what its template draws it goes on drawing, and only the three menus no
//! template ever drew get a tile. Whatever the site and whatever the theme,
//! one from outside the repository included, each menu is drawn exactly once.
//!
//! Everything here runs on scratch databases of its own, dropped when the
//! process ends. Requires Postgres (a user allowed to create a database) and
//! Redis.

mod common;

use std::borrow::Cow;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_in, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateMenuLink, MenuLink, User};
use trovato_kernel::services::tenant_service;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::theme::choice::{self, Writer};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg100-tiles.invalid";
const BASE_DOMAIN: &str = "bg100-tiles.invalid";
const PASSWORD: &str = "test-password-123";

/// The end of the migration's file name; its number may change on a merge.
const MIGRATION: &str = "_standard_menu_tiles.sql";

/// Each standard menu's tile: its name, its region and how it shows the menu.
const PLACEMENTS: [(&str, &str, &str); 6] = [
    ("account_menu", "top_bar", "account_nav"),
    ("footer_menu", "footer", "footer_nav"),
    ("legal_menu", "footer_bottom", "legal_nav"),
    ("main_menu", "navigation", "main_nav"),
    ("social_menu", "footer", "social_nav"),
    ("utility_menu", "top_bar", "utility_nav"),
];

/// A link of each standard menu, found nowhere else on a page.
const LINKS: [(&str, &str); 6] = [
    ("main", "/in-main"),
    ("footer", "/in-footer"),
    ("social", "https://github.com/in-social"),
    ("legal", "/in-legal"),
    ("utility", "/in-utility"),
    ("account", "/in-account"),
];

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// A `host` mode app on a scratch database of its own.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app(TenantResolution::Host)))
            .join()
            .expect("host mode test app init thread panicked")
    })
}

async fn build_app(mode: TenantResolution) -> TestApp {
    let db = common::migrated_db::migrated_scratch_db("bg100t").await;
    let url = db.url();
    trovato_kernel::plugin::status::install_plugin(db.pool(), "trovato_blog", "1.0.0")
        .await
        .expect("enable the plugin");
    db.keep_until_exit().await;
    let root = common::project_root();
    let plugins = tempfile::tempdir().expect("a plugins directory");
    copy_plugin("trovato_blog", plugins.path());
    let dir = plugins.path().to_path_buf();
    let app = TestApp::with_config(move |config| {
        config.database_url = url;
        config.plugins_dirs = vec![dir];
        config.disabled_plugins = Vec::new();
        config.database_max_connections = 8;
        config.themes_dirs = vec![
            root.join("themes"),
            root.join("crates/kernel/tests/fixtures/bg100_themes"),
        ];
        config.runtime.tenant_resolution = mode;
        if mode == TenantResolution::Host {
            config.runtime.network_host = Some(NETWORK_HOST.to_string());
            config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
        }
    })
    .await;
    // Loaded at boot; nothing a test here requests reads it afterwards.
    plugins.close().expect("remove the plugins directory");
    app
}

fn copy_plugin(name: &str, into: &std::path::Path) {
    let from = common::project_root().join("plugins").join(name);
    let to = into.join(name);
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

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

// ---------------------------------------------------------------------------
// Sites
// ---------------------------------------------------------------------------

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
}

/// One at a time: of two reads of the domains at once, the older could be kept.
static MAKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A new site, its owner's account able to sign in.
async fn new_site(label: &str) -> Site {
    let _one = MAKING.lock().await;
    let app = app();
    let machine = format!("{label}-{}", suffix());
    let created = tenant_service::create_site_with_new_owner(
        &app.db,
        label,
        &machine,
        "owner",
        &format!("owner-{machine}@{BASE_DOMAIN}"),
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    app.state
        .tenant_domains()
        .reload_from_db(&app.db)
        .await
        .expect("route the new site");
    User::update_password(&app.db, created.owner_id, PASSWORD)
        .await
        .expect("set the owner's password");
    Site {
        host: created.primary_domain.expect("a primary domain"),
        tenant: created.tenant.id,
        machine,
    }
}

/// A site as the upgrade leaves one from before: its template draws the
/// footer menu and the account links, and tiles draw the rest.
async fn older_site(label: &str) -> Site {
    let site = new_site(label).await;
    for sql in [
        "DELETE FROM tile WHERE tenant_id = $1 AND machine_name IN ('footer_menu', 'account_menu')",
        "UPDATE site_config SET value = value - 'footer_menu' - 'account_menu' \
         WHERE tenant_id = $1 AND key = 'theme_tiles_placed'",
    ] {
        sqlx::query(sql)
            .bind(site.tenant)
            .execute(&app().db)
            .await
            .expect("a site from before");
    }
    site
}

impl Site {
    async fn put(&self, menu: &str, title: &str, path: &str) -> Uuid {
        put_link(app(), self.tenant, menu, title, path).await
    }

    /// A link in every standard menu.
    async fn fill(&self) {
        for (menu, path) in LINKS {
            self.put(menu, &format!("In {menu}"), path).await;
        }
    }

    async fn use_theme(&self, theme: &str) {
        for (key, value) in [
            ("themes_extra", json!([theme])),
            ("theme_default", json!(theme)),
        ] {
            if theme == "stock" && key == "themes_extra" {
                continue;
            }
            choose(app(), self.tenant, key, value).await;
        }
    }

    async fn tiles(&self) -> Vec<(String, String, String)> {
        tiles(&app().db, self.tenant).await
    }

    async fn front(&self) -> String {
        Browser::anonymous(app(), &self.host).page("/").await
    }

    /// A page with no menu in its content: some themes' front pages lead
    /// with links of the main menu besides.
    async fn inner(&self) -> String {
        Browser::anonymous(app(), &self.host).page("/search").await
    }

    async fn owner(&self) -> Browser {
        Browser::sign_in(app(), &self.host, "owner").await
    }
}

async fn choose(app: &TestApp, tenant: Uuid, key: &str, value: Value) {
    choice::write(
        &app.db,
        app.state.theme(),
        tenant,
        Writer::NetworkAdmin,
        key,
        value,
    )
    .await
    .unwrap_or_else(|e| panic!("{key}: {e:?}"));
}

async fn put_link(app: &TestApp, tenant: Uuid, menu: &str, title: &str, path: &str) -> Uuid {
    tenant_scope::scope(
        scope_of(tenant),
        MenuLink::create(
            &app.db,
            CreateMenuLink {
                menu_name: Some(menu.to_string()),
                path: path.to_string(),
                title: title.to_string(),
                parent_id: None,
                weight: Some(50),
                hidden: None,
                plugin: None,
                stage_id: Some(LIVE_STAGE_ID),
            },
        ),
    )
    .await
    .expect("put a link")
    .id
}

/// The machine name, region and display of every menu tile of `tenant`.
async fn tiles(db: &PgPool, tenant: Uuid) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT machine_name, region, COALESCE(config->>'display', '') FROM tile \
         WHERE tenant_id = $1 AND tile_type = 'menu' ORDER BY machine_name COLLATE \"C\"",
    )
    .bind(tenant)
    .fetch_all(db)
    .await
    .expect("read the tiles")
}

fn placements(without: &[&str]) -> Vec<(String, String, String)> {
    PLACEMENTS
        .iter()
        .filter(|(name, _, _)| !without.contains(name))
        .map(|(a, b, c)| ((*a).to_string(), (*b).to_string(), (*c).to_string()))
        .collect()
}

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

/// Somebody at a browser on one host.
struct Browser {
    app: &'static TestApp,
    host: String,
    cookies: String,
}

struct Answer {
    status: StatusCode,

    body: String,
}

impl Browser {
    fn anonymous(app: &'static TestApp, host: &str) -> Self {
        Self {
            app,
            host: host.to_string(),
            cookies: String::new(),
        }
    }

    async fn sign_in(app: &'static TestApp, host: &str, name: &str) -> Self {
        let response = app
            .request(
                Request::post("/user/login/json")
                    .header(header::HOST, host)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "username": name, "password": PASSWORD }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "sign {name} in on {host}"
        );
        Self {
            app,
            host: host.to_string(),
            cookies: extract_cookies(&response),
        }
    }

    async fn send(&self, request: axum::http::request::Builder, body: String) -> Answer {
        let response = self
            .app
            .request_with_cookies(
                request
                    .header(header::HOST, &self.host)
                    .header("accept", "text/html")
                    .body(Body::from(body))
                    .unwrap(),
                &self.cookies,
            )
            .await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .expect("read body");
        Answer {
            status,
            // Autoescape writes `/` as `&#x2F;`; read it as a browser does.
            body: String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
        }
    }

    async fn get(&self, path: &str) -> Answer {
        self.send(Request::get(path), String::new()).await
    }

    async fn page(&self, path: &str) -> String {
        let answer = self.get(path).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        answer.body
    }

    async fn post(&self, path: &str, fields: &[(String, String)]) -> Answer {
        let body = fields
            .iter()
            .map(|(name, value)| {
                format!(
                    "{}={}",
                    urlencoding::encode(name),
                    urlencoding::encode(value)
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        self.send(
            Request::post(path).header("content-type", "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }
}

/// How often a page links to `path`.
fn count(html: &str, path: &str) -> usize {
    html.matches(&format!("href=\"{path}\"")).count()
}

fn each_once(html: &str, what: &str) {
    for (menu, path) in LINKS {
        assert_eq!(count(html, path), 1, "{what}, {menu}: {html}");
    }
    assert_eq!(count(html, "/user/login"), 1, "{what}: {html}");
}

/// The page's `<nav>` holding a link to `path`, and the opening tag of the
/// link.
fn nav_of<'a>(html: &'a str, path: &str) -> (&'a str, &'a str) {
    let at = html
        .find(&format!("href=\"{path}\""))
        .unwrap_or_else(|| panic!("no link to {path}: {html}"));
    let start = html[..at].rfind("<nav").expect("a nav around the link");
    let end = at + html[at..].find("</nav>").expect("the end of the nav");
    let link = html[..at].rfind("<a ").expect("the link's tag");
    (
        &html[start..end],
        &html[link..at + html[at..].find('>').unwrap()],
    )
}

/// The built in themes, the stock one first.
fn built_in_themes() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(common::project_root().join("themes"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|dir| dir.join("theme.toml").exists())
        .map(|dir| dir.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.insert(0, "stock".to_string());
    names
}

// ---------------------------------------------------------------------------
// A new site
// ---------------------------------------------------------------------------

/// A new site has a tile for every standard menu. One with no link is on no
/// page, and each appears, once, with its first link.
#[test]
fn a_new_site_shows_each_standard_menu_from_its_first_link() {
    run_test(async {
        let site = new_site("bg100new").await;
        assert_eq!(site.tiles().await, placements(&[]));
        let page = site.front().await;
        for part in ["footer-nav", "social-nav", "legal-nav", "utility-nav"] {
            assert!(!page.contains(part), "{part}: {page}");
        }
        // The main bar, its title for screen readers only.
        let (bar, _) = nav_of(&page, "/");
        assert!(page.contains("class=\"main-nav"), "{page}");
        assert!(!page.contains("tile__title\">Main menu"), "{page}");
        assert!(bar.contains("aria-label=\"Main menu\""), "{bar}");
        assert_eq!(count(&page, "/user/login"), 1, "{page}");
        // The header has nothing left to fold, so it has no second button.
        assert!(!page.contains("class=\"site-nav__toggle\""), "{page}");
        assert!(!page.contains("id=\"site-nav\""), "{page}");

        for (at, (menu, path)) in LINKS.iter().enumerate() {
            site.put(menu, &format!("In {menu}"), path).await;
            let page = site.front().await;
            for (later, (menu, path)) in LINKS.iter().enumerate() {
                assert_eq!(
                    count(&page, path),
                    usize::from(later <= at),
                    "{menu}: {page}"
                );
            }
        }
        let page = site.front().await;
        for (menu, path) in LINKS {
            let (nav, _) = nav_of(&page, path);
            let tag = &nav[..nav.find('>').unwrap()];
            assert!(tag.contains("aria-label=\""), "{menu} has no name: {tag}");
        }
    });
}

/// Every link of the social menu says it is the site's own profile, and one
/// to a site the kernel knows is drawn as its mark, named for a screen reader.
#[test]
fn social_links_have_an_icon_or_their_words() {
    run_test(async {
        let site = new_site("bg100soc").await;
        for (title, path) in [
            ("Code", "https://www.github.com/me"),
            ("Toots", "https://fosstodon.org/@me"),
            ("Write", "mailto:me@example.com"),
            ("Elsewhere", "https://notgithub.com/me"),
        ] {
            site.put("social", title, path).await;
        }
        let page = site.front().await;
        for (path, title, icon) in [
            ("https://www.github.com/me", "Code", true),
            ("https://fosstodon.org/@me", "Toots", true),
            ("mailto:me@example.com", "Write", true),
            ("https://notgithub.com/me", "Elsewhere", false),
        ] {
            let (nav, link) = nav_of(&page, path);
            assert!(link.contains("rel=\"me\""), "{path}: {link}");
            let after = &nav[nav.find(&format!("href=\"{path}\"")).unwrap()..];
            let inside = &after[..after.find("</a>").unwrap()];
            assert_eq!(inside.contains("<svg"), icon, "{path}: {inside}");
            if icon {
                assert!(inside.contains("aria-hidden=\"true\""), "{path}: {inside}");
                assert!(
                    inside.contains(&format!("<span class=\"visually-hidden\">{title}</span>")),
                    "{path}: {inside}"
                );
            } else {
                assert!(inside.ends_with(title), "{path}: {inside}");
            }
        }
    });
}

/// The account menu: the kernel's links for who is looking, the owner's own
/// after them, and a Logout button that posts its form.
#[test]
fn the_account_menu_logs_out_with_a_form() {
    run_test(async {
        let site = new_site("bg100acc").await;
        site.fill().await;
        let owner = site.owner().await;
        let page = owner.page("/").await;
        let (nav, _) = nav_of(&page, "/in-account");
        for path in ["/admin", "/user/profile"] {
            assert_eq!(count(nav, path), 1, "{path}: {nav}");
        }
        assert_eq!(count(&page, "/user/login"), 0, "{page}");
        let button = "<button type=\"submit\" form=\"site_logout_form\"";
        assert_eq!(page.matches(button).count(), 1, "{page}");
        assert!(nav.contains(button), "{nav}");
        let form = form_in(&page, "site_logout_form").expect("the log out form");
        let fields: Vec<(String, String)> = ["_token", "_form_build_id"]
            .iter()
            .filter_map(|name| {
                Some((
                    (*name).to_string(),
                    common::input_value_in(form, name)?.to_string(),
                ))
            })
            .collect();
        let answer = owner.post("/user/logout", &fields).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
        let page = owner.page("/").await;
        assert_eq!(count(&page, "/user/login"), 1, "{page}");
    });
}

/// A page under a menu's link is marked in words a screen reader has, in every
/// standard menu.
#[test]
fn the_current_page_is_marked_in_every_menu() {
    run_test(async {
        let site = new_site("bg100cur").await;
        for (menu, _) in LINKS {
            if menu != "social" {
                site.put(menu, "Here", &format!("/user/login?from={menu}"))
                    .await;
            }
        }
        let page = Browser::anonymous(app(), &site.host)
            .page("/user/login")
            .await;
        for (menu, _) in LINKS {
            if menu != "social" {
                let (_, link) = nav_of(&page, &format!("/user/login?from={menu}"));
                assert!(link.contains("aria-current=\"page\""), "{menu}: {link}");
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Themes
// ---------------------------------------------------------------------------

/// Every built in theme, a child of one, and a theme from outside with its own
/// page template draw every standard menu once: on a new site, on one from
/// before the menus were tiles, and on that one once it chooses the theme.
#[test]
fn every_theme_draws_every_menu_once_on_every_site() {
    run_test(async {
        let (new, older) = (new_site("bg100th").await, older_site("bg100ol").await);
        new.fill().await;
        older.fill().await;
        each_once(&older.inner().await, "the older site, before any choice");
        let mut themes = built_in_themes();
        themes.extend(["inside".to_string(), "outside".to_string()]);
        for theme in &themes {
            new.use_theme(theme).await;
            each_once(&new.inner().await, &format!("{theme}, a new site"));

            // As the upgrade finds a site on this theme: chosen long ago.
            let before = older_site("bg100be").await;
            before.fill().await;
            sqlx::query(
                "INSERT INTO site_config (tenant_id, key, value, updated) \
                 VALUES ($1, 'theme_default', to_jsonb($2::text), NOW()), \
                        ($1, 'themes_extra', jsonb_build_array($2::text), NOW())",
            )
            .bind(before.tenant)
            .bind(theme)
            .execute(&app().db)
            .await
            .unwrap();
            trovato_kernel::theme::registry::load_active(&app().db, app().state.theme()).await;
            let page = before.inner().await;
            each_once(&page, &format!("{theme}, a site from before"));
            // Saving the choice it already has moves nothing.
            before.use_theme(theme).await;
            assert_eq!(
                before.tiles().await.len(),
                4 + 3 * usize::from(["manuale", "trovato_rs"].contains(&theme.as_str())),
                "{theme}"
            );
            each_once(&before.inner().await, &format!("{theme}, chosen again"));

            older.use_theme(theme).await;
            each_once(
                &older.inner().await,
                &format!("{theme}, chosen by an older site"),
            );
        }
    });
}

/// Choosing a theme gives a site its placements once. What the owner moved,
/// changed or removed is never put back, whatever is chosen next.
#[test]
fn a_theme_places_the_menus_once_and_leaves_the_owners_changes() {
    run_test(async {
        let site = older_site("bg100own").await;
        assert_eq!(
            site.tiles().await,
            placements(&["footer_menu", "account_menu"])
        );
        site.use_theme("foglio").await;
        assert_eq!(site.tiles().await, placements(&[]));
        for sql in [
            "UPDATE tile SET region = 'sidebar' WHERE tenant_id = $1 AND machine_name = 'footer_menu'",
            "UPDATE tile SET config = config - 'display' WHERE tenant_id = $1 AND machine_name = 'legal_menu'",
            "DELETE FROM tile WHERE tenant_id = $1 AND machine_name = 'social_menu'",
        ] {
            sqlx::query(sql)
                .bind(site.tenant)
                .execute(&app().db)
                .await
                .unwrap();
        }
        let theirs = site.tiles().await;
        assert_eq!(theirs.len(), 5);
        for theme in ["pietra", "stock", "inside", "foglio"] {
            site.use_theme(theme).await;
            let now: Vec<_> = site
                .tiles()
                .await
                .into_iter()
                .filter(|(name, _, _)| !name.starts_with("docs_"))
                .collect();
            assert_eq!(now, theirs, "{theme}");
        }
        site.fill().await;
        let page = site.front().await;
        assert_eq!(count(&page, "/in-footer"), 1, "{page}");
        assert_eq!(count(&page, "https://github.com/in-social"), 0, "{page}");
    });
}

/// A site that already draws a menu itself is not given a second tile for it.
#[test]
fn a_menu_the_site_already_places_gets_no_second_tile() {
    run_test(async {
        let site = older_site("bg100dbl").await;
        sqlx::query(
            "UPDATE tile SET machine_name = 'ours', id = gen_random_uuid(), region = 'sidebar' \
             WHERE tenant_id = $1 AND machine_name = 'social_menu'",
        )
        .bind(site.tenant)
        .execute(&app().db)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE site_config SET value = value - 'social_menu' \
             WHERE tenant_id = $1 AND key = 'theme_tiles_placed'",
        )
        .bind(site.tenant)
        .execute(&app().db)
        .await
        .unwrap();
        site.use_theme("rivista").await;
        site.fill().await;
        each_once(&site.front().await, "with a tile of their own");
    });
}

/// On a site whose template draws the footer menu and the account links, a
/// tile showing one of them as its standard kind takes it over.
#[test]
fn a_tile_takes_a_menu_over_from_the_template() {
    run_test(async {
        let site = older_site("bg100tak").await;
        site.fill().await;
        for (menu, display) in [("footer", "footer_nav"), ("account", "account_nav")] {
            sqlx::query(
                "INSERT INTO tile (id, machine_name, label, region, tile_type, config, created, \
                 changed, tenant_id) VALUES (gen_random_uuid(), $2, 'Moved', 'sidebar', 'menu', \
                 jsonb_build_object('menu_name', $3::text, 'display', $4::text), 0, 0, $1)",
            )
            .bind(site.tenant)
            .bind(format!("own_{menu}"))
            .bind(menu)
            .bind(display)
            .execute(&app().db)
            .await
            .unwrap();
        }
        each_once(&site.front().await, "taken over");
    });
}

impl Site {
    /// Run `sql`, whose `$1` is the site.
    async fn sql(&self, sql: &'static str) {
        sqlx::query(sql)
            .bind(self.tenant)
            .execute(&app().db)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

/// A tile that shows a menu the template can draw takes it over only on the
/// pages, and for the visitors, it is there for.
#[test]
fn a_restricted_tile_leaves_the_menu_in_the_template_elsewhere() {
    run_test(async {
        let site = older_site("bg100res").await;
        site.fill().await;
        site.sql(
            "INSERT INTO tile (id, machine_name, label, region, tile_type, config, visibility, \
             created, changed, tenant_id) VALUES \
             (gen_random_uuid(), 'bg100_searching', 'Ours', 'sidebar', 'menu', \
              '{\"menu_name\": \"footer\", \"display\": \"footer_nav\"}', '{\"paths\": [\"/search\"]}', 0, 0, $1), \
             (gen_random_uuid(), 'bg100_insiders', 'Members', 'sidebar', 'menu', \
              '{\"menu_name\": \"account\", \"display\": \"account_nav\"}', \
              '{\"audience\": \"authenticated\"}', 0, 0, $1)",
        )
        .await;
        each_once(&site.front().await, "where the tiles are hidden");
        each_once(&site.inner().await, "where one is shown");
        // A region the theme does not have draws nothing.
        site.sql(
            "UPDATE tile SET region = 'nowhere', visibility = '{}' \
             WHERE tenant_id = $1 AND machine_name = 'bg100_searching'",
        )
        .await;
        each_once(&site.front().await, "in no region");
        // A theme chosen then places none for a menu a tile of theirs has.
        site.use_theme("foglio").await;
        each_once(&site.front().await, "with a theme chosen");
    });
}

/// A switched off tile of the owner's shows nothing, so a theme chosen then
/// places its own, under an id of its own where another row has the usual one.
#[test]
fn a_tile_that_shows_nothing_takes_no_menu_away() {
    run_test(async {
        let site = older_site("bg100off").await;
        site.fill().await;
        site.sql(
            "INSERT INTO tile (id, machine_name, label, region, tile_type, config, status, created, \
             changed, tenant_id) VALUES (md5($1::text || ':footer_menu')::uuid, 'bg100_off', 'Off', \
             'footer', 'menu', '{\"menu_name\": \"footer\", \"display\": \"footer_nav\"}', 0, 0, 0, $1)",
        )
        .await;
        each_once(&site.front().await, "as it was");
        site.use_theme("rivista").await;
        each_once(&site.front().await, "with a theme chosen");
        assert!(
            site.tiles()
                .await
                .iter()
                .any(|(name, _, _)| name == "footer_menu"),
            "the theme's own tile"
        );
    });
}

/// Links in one of the new menus that no tile ever showed are not published by
/// choosing a theme.
#[test]
fn a_theme_does_not_publish_links_no_tile_showed() {
    run_test(async {
        let site = older_site("bg100pub").await;
        site.sql("DELETE FROM tile WHERE tenant_id = $1 AND machine_name = 'legal_menu'")
            .await;
        site.sql(
            "UPDATE site_config SET value = value - 'legal_menu' \
             WHERE tenant_id = $1 AND key = 'theme_tiles_placed'",
        )
        .await;
        site.put("legal", "Draft", "/in-legal").await;
        for theme in ["foglio", "pietra"] {
            site.use_theme(theme).await;
            assert_eq!(count(&site.front().await, "/in-legal"), 0, "{theme}");
        }
    });
}

// ---------------------------------------------------------------------------
// A single site
// ---------------------------------------------------------------------------

/// A single site keeps the page its template draws, the plugins' entries where
/// it has no main menu, and keeps those entries once a theme places a tile.
#[test]
fn a_single_site_draws_each_menu_once() {
    run_test(async {
        let app: &'static TestApp = Box::leak(Box::new(build_app(TenantResolution::Default).await));
        let visitor = Browser::anonymous(app, "localhost");
        assert_eq!(
            tiles(&app.db, DEFAULT_TENANT_ID).await,
            placements(&["main_menu", "footer_menu", "account_menu"])
        );
        let page = visitor.page("/").await;
        assert_eq!(count(&page, "/blog"), 1, "{page}");
        assert!(page.contains("site-nav__menu"), "{page}");
        for (menu, path) in LINKS {
            if menu != "main" {
                put_link(app, DEFAULT_TENANT_ID, menu, menu, path).await;
            }
        }
        let rest = |page: &str, what: &str| {
            for (menu, path) in LINKS {
                assert_eq!(
                    count(page, path),
                    usize::from(menu != "main"),
                    "{what}, {menu}: {page}"
                );
            }
            assert_eq!(count(page, "/user/login"), 1, "{what}: {page}");
        };
        rest(&visitor.page("/").await, "as upgraded");
        for theme in ["foglio", "outside", "locanda"] {
            choose(app, DEFAULT_TENANT_ID, "themes_extra", json!([theme])).await;
            choose(app, DEFAULT_TENANT_ID, "theme_default", json!(theme)).await;
            let page = visitor.page("/").await;
            rest(&page, theme);
            assert_eq!(
                count(&page, "/blog"),
                1,
                "{theme}, the plugins' entry: {page}"
            );
        }
        // Its own main menu takes their place, in the tile and in a template
        // from outside.
        put_link(app, DEFAULT_TENANT_ID, "main", "Main", "/in-main").await;
        for theme in ["locanda", "outside"] {
            choose(app, DEFAULT_TENANT_ID, "themes_extra", json!([theme])).await;
            choose(app, DEFAULT_TENANT_ID, "theme_default", json!(theme)).await;
            let page = visitor.page("/").await;
            each_once(&page, theme);
            assert_eq!(count(&page, "/blog"), 0, "{theme}: {page}");
        }
    });
}

// ---------------------------------------------------------------------------
// The upgrade
// ---------------------------------------------------------------------------

fn migration_ending(end: &str) -> std::path::PathBuf {
    std::fs::read_dir(common::project_root().join("crates/kernel/migrations"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with(end))
        .unwrap_or_else(|| panic!("no migration named *{end}"))
}

fn version_of(path: &std::path::Path) -> i64 {
    let name = path.file_name().unwrap().to_string_lossy();
    name.split_once('_').unwrap().0.parse().unwrap()
}

async fn migrate(pool: &PgPool, limit: Option<i64>) {
    let dir = common::project_root().join("crates/kernel/migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await.unwrap();
    if let Some(limit) = limit {
        migrator.migrations = Cow::Owned(
            migrator
                .migrations
                .iter()
                .filter(|m| m.version < limit)
                .cloned()
                .collect(),
        );
    }
    migrator.run(pool).await.expect("migrate");
}

/// The upgrade gives every site a tile for the three menus no template drew,
/// but not for one it already had; the seeded main menu becomes a bar unless
/// its owner moved it; and the `user` menu becomes `account`, with its links,
/// its tiles and its label, unless the site already has one.
#[test]
fn the_upgrade_keeps_what_sites_have() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("bg100t_up").await;
        let pool = db.pool();
        let file = migration_ending(MIGRATION);
        migrate(pool, Some(version_of(&file))).await;
        let sites: Vec<Uuid> = (0..5).map(|_| Uuid::now_v7()).collect();
        for (at, id) in sites.iter().enumerate() {
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(id)
                .bind(format!("site-{at}"))
                .execute(pool)
                .await
                .unwrap();
            sqlx::query("SELECT seed_site_main_menu($1)")
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }
        let [plain, moved, own, both, apart] = sites[..] else {
            unreachable!()
        };
        sqlx::query("UPDATE tile SET region = 'sidebar' WHERE tenant_id = $1")
            .bind(moved)
            .execute(pool)
            .await
            .unwrap();
        for (site, menu, path) in [
            (plain, "user", "/theirs"),
            (own, "social", "/profile"),
            (both, "user", "/old"),
            (both, "account", "/new"),
            (apart, "account", "/ours"),
        ] {
            sqlx::query(
                "INSERT INTO menu_link (id, menu_name, path, title, created, changed, tenant_id) \
                 VALUES (gen_random_uuid(), $2, $3, 'Theirs', 0, 0, $1)",
            )
            .bind(site)
            .bind(menu)
            .bind(path)
            .execute(pool)
            .await
            .unwrap();
        }
        sqlx::query("UPDATE menu SET label = 'Members', description = 'Ours' WHERE name = 'user'")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO tile (id, machine_name, label, region, tile_type, config, created, \
             changed, tenant_id) VALUES (gen_random_uuid(), 'members', 'Members', 'sidebar', \
             'menu', '{\"menu_name\": \"user\"}', 0, 0, $1)",
        )
        .bind(plain)
        .execute(pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings) \
             VALUES ('bg100t', 'Offers', 'core', '{\"menus\": [\"main\", \"user\"]}')",
        )
        .execute(pool)
        .await
        .unwrap();
        for site in [plain, both] {
            sqlx::query(
                "INSERT INTO site_item_type (tenant_id, type, label, settings) \
                 VALUES ($1, $2, 'Offers', '{\"menus\": [\"main\", \"user\"]}')",
            )
            .bind(site)
            .bind(if site == plain { "bg100p" } else { "bg100b" })
            .execute(pool)
            .await
            .unwrap();
        }

        migrate(pool, None).await;

        // A menu of the site's own named `account` is not the account links.
        let set_apart: Vec<Uuid> = sqlx::query_scalar(
            "SELECT tenant_id FROM site_config WHERE key = 'account_menu_apart' \
             AND value = 'true' ORDER BY tenant_id",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(set_apart, [both, apart]);
        // A type offers the menu under the names the sites it serves have.
        for (kind, menus) in [
            ("bg100t", json!(["main", "user", "account"])),
            ("bg100p", json!(["main", "account"])),
            ("bg100b", json!(["main", "user"])),
        ] {
            let offered: Value = sqlx::query_scalar(
                "SELECT settings->'menus' FROM item_type WHERE type = $1 \
                 UNION ALL SELECT settings->'menus' FROM site_item_type WHERE type = $1",
            )
            .bind(kind)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(offered, menus, "{kind}");
        }

        let given = placements(&["footer_menu", "account_menu"]);
        let mut with_members = given.clone();
        with_members.insert(2, ("members".into(), "sidebar".into(), String::new()));
        with_members.sort();
        assert_eq!(tiles(pool, plain).await, with_members);
        let mut stayed = given.clone();
        for tile in &mut stayed {
            if tile.0 == "main_menu" {
                *tile = ("main_menu".into(), "sidebar".into(), String::new());
            }
        }
        assert_eq!(tiles(pool, moved).await, stayed);
        assert_eq!(
            tiles(pool, own).await,
            placements(&["footer_menu", "account_menu", "social_menu"])
        );
        assert_eq!(tiles(pool, both).await, given);
        // A main site or a single site: SQL cannot tell, so no main menu tile.
        assert_eq!(
            tiles(pool, DEFAULT_TENANT_ID).await,
            placements(&["main_menu", "footer_menu", "account_menu"])
        );

        let menus = |site: Uuid| async move {
            sqlx::query_as::<_, (String, String)>(
                "SELECT menu_name, path FROM menu_link WHERE tenant_id = $1 \
                 AND menu_name <> 'main' ORDER BY path",
            )
            .bind(site)
            .fetch_all(pool)
            .await
            .unwrap()
        };
        let pair = |menu: &str, path: &str| (menu.to_string(), path.to_string());
        assert_eq!(menus(plain).await, [pair("account", "/theirs")]);
        assert_eq!(
            menus(both).await,
            [pair("account", "/new"), pair("user", "/old")]
        );
        let named: (String, String) = sqlx::query_as(
            "SELECT label, description FROM menu WHERE tenant_id = $1 AND name = 'account'",
        )
        .bind(plain)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(named, pair("Members", "Ours"));
        let left: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM menu WHERE tenant_id = $1 AND name = 'user'")
                .bind(plain)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(left, 0);
        let names: String = sqlx::query_scalar(
            "SELECT config->>'menu_name' FROM tile WHERE tenant_id = $1 AND machine_name = 'members'",
        )
        .bind(plain)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(names, "account");
    });
}

/// A site that had an `account` menu of its own before the upgrade, with a
/// `user` menu or without, shows each where it was: `user` with the account
/// links, and `account` nowhere it was not, a theme chosen since or not.
#[test]
fn a_site_with_both_account_menus_keeps_its_header() {
    run_test(async {
        let site = older_site("bg100two").await;
        sqlx::query(
            "INSERT INTO site_config (tenant_id, key, value) VALUES ($1, 'account_menu_apart', 'true')",
        )
        .bind(site.tenant)
        .execute(&app().db)
        .await
        .unwrap();
        site.put("account", "New", "/in-account").await;
        assert_eq!(count(&site.front().await, "/in-account"), 0, "alone");
        site.put("user", "Old", "/in-user").await;
        let page = site.front().await;
        assert_eq!(count(&page, "/in-user"), 1, "{page}");
        assert_eq!(count(&page, "/in-account"), 0, "{page}");
        site.use_theme("foglio").await;
        let page = site.front().await;
        assert_eq!(count(&page, "/in-user"), 1, "{page}");
        assert_eq!(count(&page, "/in-account"), 0, "{page}");
        assert_eq!(count(&page, "/user/login"), 1, "{page}");
    });
}

// ---------------------------------------------------------------------------
// Export and import
// ---------------------------------------------------------------------------

async fn import_into(machine: &str, dir: &std::path::Path) -> usize {
    let app = app();
    let scope = tenant_scope::of_site(&app.db, machine)
        .await
        .expect("the site's scope");
    let storage = DirectConfigStorage::new(app.db.clone());
    tenant_scope::scope(
        scope,
        config_yaml::import_config(&storage, &app.db, dir, false),
    )
    .await
    .expect("import")
    .total()
}

/// The standard tiles come out in files as they are and go into a clean site,
/// which was given its own, unchanged; a second import changes nothing.
#[test]
fn the_standard_tiles_move_to_a_clean_site_unchanged() {
    run_test(async {
        let (a, b) = (new_site("bg100out").await, new_site("bg100in").await);
        a.fill().await;
        sqlx::query(
            "UPDATE tile SET region = 'sidebar', label = 'Find us', weight = 7 \
             WHERE tenant_id = $1 AND machine_name = 'social_menu'",
        )
        .bind(a.tenant)
        .execute(&app().db)
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let storage = DirectConfigStorage::new(app().db.clone());
        tenant_scope::scope(
            scope_of(a.tenant),
            config_yaml::export_config(&storage, &app().db, dir.path(), false),
        )
        .await
        .expect("export the site");
        assert_eq!(import_into(&a.machine, dir.path()).await, 0);
        import_into(&b.machine, dir.path()).await;
        assert_eq!(b.tiles().await, a.tiles().await);
        let whole = |tenant: Uuid| async move {
            sqlx::query_scalar::<_, Value>(
                "SELECT to_jsonb(t) - 'id' - 'tenant_id' - 'created' - 'changed' FROM tile t \
                 WHERE tenant_id = $1 ORDER BY machine_name",
            )
            .bind(tenant)
            .fetch_all(&app().db)
            .await
            .unwrap()
        };
        assert_eq!(whole(b.tenant).await, whole(a.tenant).await);
        each_once(&b.front().await, "the clean site");
        assert_eq!(import_into(&b.machine, dir.path()).await, 0);
    });
}

/// An export from before the rename names the `user` menu: its links and its
/// tiles come in as the `account` menu's, and the main menu's own tile as the
/// bar it now is.
#[test]
fn an_old_export_comes_in_under_the_new_names() {
    run_test(async {
        let site = older_site("bg100imp").await;
        let members = format!("members_{}", suffix());
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::now_v7();
        std::fs::write(
            dir.path().join(format!("menu_link.{id}.yml")),
            json!({
                "id": id, "menu_name": "user", "path": "/in-user", "title": "Imported",
                "parent_id": null, "weight": 1, "hidden": false, "plugin": "core",
                "stage_id": LIVE_STAGE_ID, "created": 0, "changed": 0,
            })
            .to_string(),
        )
        .unwrap();
        for (name, region, menu) in [
            ("main_menu", "navigation", "main"),
            (members.as_str(), "sidebar", "user"),
        ] {
            let id = Uuid::now_v7();
            std::fs::write(
                dir.path().join(format!("tile.{id}.yml")),
                json!({
                    "id": id, "machine_name": name, "label": name, "region": region,
                    "tile_type": "menu", "config": { "menu_name": menu }, "visibility": {},
                    "weight": 0, "status": 1, "plugin": "core", "stage_id": LIVE_STAGE_ID,
                    "created": 0, "changed": 0,
                })
                .to_string(),
            )
            .unwrap();
        }
        let kind = format!("t{}", suffix().replace('-', ""));
        std::fs::write(
            dir.path().join(format!("item_type.{kind}.yml")),
            json!({
                "type": kind, "label": "Offers", "description": null, "has_title": true,
                "title_label": "Title", "plugin": "core",
                "settings": { "menus": ["main", "user"] },
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(import_into(&site.machine, dir.path()).await, 4);
        let offered: Value =
            sqlx::query_scalar("SELECT settings->'menus' FROM site_item_type WHERE type = $1")
                .bind(&kind)
                .fetch_one(&app().db)
                .await
                .unwrap();
        assert_eq!(offered, json!(["main", "account"]));
        assert_eq!(import_into(&site.machine, dir.path()).await, 0);
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT menu_name FROM menu_link WHERE tenant_id = $1 AND path = '/in-user'",
        )
        .bind(site.tenant)
        .fetch_all(&app().db)
        .await
        .unwrap();
        assert_eq!(names, ["account"]);
        let shown = site.tiles().await;
        assert!(
            shown.contains(&("main_menu".into(), "navigation".into(), "main_nav".into())),
            "{shown:?}"
        );
        // Once with the account links, once in their own tile, as before.
        let page = site.front().await;
        assert_eq!(count(&page, "/in-user"), 2, "{page}");
    });
}

/// A tile brought under a standard tile's name that shows something else takes
/// the name, and the page template draws the menu: nobody loses Log in.
#[test]
fn an_import_that_reuses_a_standard_tiles_name_loses_no_menu() {
    run_test(async {
        let site = new_site("bg100nam").await;
        site.fill().await;
        let dir = tempfile::tempdir().unwrap();
        for (name, kind, config) in [
            ("account_menu", "menu", json!({ "menu_name": "user" })),
            (
                "footer_menu",
                "custom_html",
                json!({ "html": "<p>Ours</p>" }),
            ),
        ] {
            let id = Uuid::now_v7();
            std::fs::write(
                dir.path().join(format!("tile.{id}.yml")),
                json!({
                    "id": id, "machine_name": name, "label": name, "region": "sidebar",
                    "tile_type": kind, "config": config, "visibility": {},
                    "weight": 0, "status": 1, "plugin": "core", "stage_id": LIVE_STAGE_ID,
                    "created": 0, "changed": 0,
                })
                .to_string(),
            )
            .unwrap();
        }
        assert_eq!(import_into(&site.machine, dir.path()).await, 2);
        let page = site.front().await;
        assert_eq!(count(&page, "/user/login"), 1, "{page}");
        assert_eq!(count(&page, "/in-footer"), 1, "{page}");
        // With the account links, and in the site's own tile, as where it came
        // from.
        assert_eq!(count(&page, "/in-account"), 2, "{page}");
        assert_eq!(import_into(&site.machine, dir.path()).await, 0);
    });
}
