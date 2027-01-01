#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every site has its own main menu (BG79).
//!
//! A hosted site is made with a `main` menu of its own, Home and, where the
//! site runs `trovato_blog`, Blog, drawn once on its pages by a `menu` tile in
//! the `navigation` region. Its owner edits it at `/admin/structure/menus` on
//! the site's own host with `administer site menus`. The entries plugins
//! register are never a hosted site's main navigation; a single site without a
//! `main` menu still draws them.
//!
//! Everything here runs on scratch databases of its own, dropped when the
//! process ends, so no other test sees these sites and no plugin another test
//! enabled is seen here. Requires Postgres (a user allowed to create a
//! database), Redis, and the plugins built (`./scripts/ci-build-plugins.sh`).

mod common;

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::process::Stdio;
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_in, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::io::AsyncBufReadExt;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::{self as config_yaml, ConfigOpResult};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateMenuLink, CreateUser, MenuLink, User};
use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg79-main-menu.invalid";
const BASE_DOMAIN: &str = "bg79-main-menu.invalid";
const PASSWORD: &str = "test-password-123";
const PERMISSION: &str = "administer site menus";
const PLUGINS: [&str; 2] = ["trovato_blog", "trovato_media"];

const MENUS: &str = "/admin/structure/menus";
const LINK_FORM: &str = "menu_link_form";
const DELETE_FORM: &str = "menu_link_delete_form";

/// The ends of the migrations' file names; their numbers may change on a merge.
const TILES_MOVE_MIGRATION: &str = "_incompatible_tiles_into_items.sql";
const SEED_MIGRATION: &str = "_site_main_menu.sql";
const GRANT_MIGRATION: &str = "_site_owner_menus.sql";

/// How many statements a visitor's warm front page of a hosted site runs, as
/// counted on `main` before BG79.
const WARM_FRONT_PAGE_STATEMENTS: usize = 4;

/// Whether every new site runs `trovato_blog`: read by the tests that make a
/// site, changed by the one that makes a site without it.
static POSTS_POLICY: common::SiteLock = common::SiteLock::new("bg79:trovato_blog policy");

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app(TenantResolution::Host)))
            .join()
            .expect("host mode test app init thread panicked")
    })
}

/// An app in `mode` on a scratch database of its own, whose only plugins are
/// [`PLUGINS`], both on.
async fn build_app(mode: TenantResolution) -> TestApp {
    let db = common::migrated_db::migrated_scratch_db("bg79").await;
    let url = db.url();
    for name in PLUGINS {
        trovato_kernel::plugin::status::install_plugin(db.pool(), name, "1.0.0")
            .await
            .expect("enable the plugin");
    }
    db.keep_until_exit().await;
    let plugins = tempfile::tempdir().expect("a plugins directory");
    for name in PLUGINS {
        copy_plugin(name, plugins.path());
    }
    let dir = plugins.path().to_path_buf();
    let app = TestApp::with_config(move |config| {
        config.database_url = url;
        config.plugins_dirs = vec![dir];
        config.disabled_plugins = Vec::new();
        config.themes_dirs = vec![common::project_root().join("themes")];
        config.database_max_connections = 8;
        if mode == TenantResolution::Host {
            config.runtime.tenant_resolution = mode;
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
// Sites, accounts and links
// ---------------------------------------------------------------------------

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
}

/// A site whose account `owner` has [`PASSWORD`], made while every site runs
/// `trovato_blog`.
async fn seed_site(label: &str) -> Site {
    POSTS_POLICY.hold_shared().await;
    make_site(label).await
}

async fn make_site(label: &str) -> Site {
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

impl Site {
    async fn person(&self, name: &str, role: &str) {
        tenant_scope::scope(
            scope_of(self.tenant),
            User::create(
                &app().db,
                CreateUser {
                    name: name.to_string(),
                    password: PASSWORD.to_string(),
                    mail: format!("{name}-{}@{BASE_DOMAIN}", self.machine),
                    display_name: String::new(),
                },
            ),
        )
        .await
        .expect("create the account");
        site_roles::add_member(&app().db, &self.machine, name, &[role])
            .await
            .expect("give the role");
    }

    async fn main(&self) -> Vec<(String, String, i32)> {
        main_menu(&app().db, self.tenant).await
    }

    async fn link_id(&self, path: &str) -> Uuid {
        sqlx::query_scalar(common::menu_links::sql(
            "SELECT id FROM {links} l WHERE tenant_id = $1 AND menu_name = 'main' AND path = $2",
        ))
        .bind(self.tenant)
        .bind(path)
        .fetch_optional(&app().db)
        .await
        .expect("read the link")
        .unwrap_or_else(|| panic!("the site has no main menu link to {path}"))
    }
}

/// A tenant's live `main` menu: title, path and weight, in order.
async fn main_menu(db: &PgPool, tenant: Uuid) -> Vec<(String, String, i32)> {
    sqlx::query_as(common::menu_links::sql(
        "SELECT title, path, weight FROM {links} l \
         WHERE tenant_id = $1 AND menu_name = 'main' AND stage_id = $2 ORDER BY weight, title",
    ))
    .bind(tenant)
    .bind(LIVE_STAGE_ID)
    .fetch_all(db)
    .await
    .expect("read the main menu")
}

/// A tenant's live tiles showing the `main` menu: machine name and region.
async fn main_tiles(db: &PgPool, tenant: Uuid) -> Vec<(String, String)> {
    common::tiles::of_site(db, tenant)
        .await
        .into_iter()
        .filter(|t| t.tile_type == "menu" && t.config["menu_name"] == "main")
        .map(|t| (t.machine_name, t.region))
        .collect()
}

fn home() -> (String, String, i32) {
    ("Home".to_string(), "/".to_string(), 0)
}

fn posts() -> (String, String, i32) {
    ("Blog".to_string(), "/blog".to_string(), 10)
}

/// A link put on `tenant` straight through the model.
async fn put_link(tenant: Uuid, menu: &str, path: &str) -> Uuid {
    tenant_scope::scope(
        scope_of(tenant),
        MenuLink::create(
            &app().db,
            CreateMenuLink {
                menu_name: Some(menu.to_string()),
                path: path.to_string(),
                title: format!("Link to {path}"),
                parent_id: None,
                weight: Some(50),
                hidden: None,
                plugin: None,
                stage_id: None,
            },
        ),
    )
    .await
    .expect("put a link")
    .id
}

/// Every stored link, to show that a refused change stored nothing.
async fn all_links(tenant: Uuid) -> Vec<(Uuid, String, String, Option<Uuid>, i32)> {
    sqlx::query_as(common::menu_links::sql(
        "SELECT id, title, path, parent_id, weight FROM {links} l WHERE tenant_id = $1 ORDER BY id",
    ))
    .bind(tenant)
    .fetch_all(&app().db)
    .await
    .expect("read the links")
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Somebody at a browser on one host.
struct Browser<'a> {
    app: &'a TestApp,
    host: String,
    cookies: String,
}

struct Answer {
    status: StatusCode,
    body: String,
}

impl<'a> Browser<'a> {
    fn anonymous(app: &'a TestApp, host: &str) -> Self {
        Self {
            app,
            host: host.to_string(),
            cookies: String::new(),
        }
    }

    async fn sign_in(app: &'a TestApp, host: &str, name: &str) -> Self {
        let mut browser = Self::anonymous(app, host);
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
        browser.cookies = extract_cookies(&response);
        browser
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

    async fn post(&self, path: &str, body: String) -> Answer {
        self.send(
            Request::post(path).header("content-type", "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }

    /// Open the link form at `path` and send it with these values.
    async fn save(&self, path: &str, link: &Link<'_>) -> Answer {
        let html = self.page(path).await;
        self.post(path, link.body(&html)).await
    }

    /// Delete what the confirmation page at `path` asks about.
    async fn delete(&self, path: &str, form: &str) -> Answer {
        let html = self.page(path).await;
        self.post(path, encoded(&hidden(&html, form))).await
    }

    /// Where the main navigation of the page at `path` leads.
    async fn nav(&self, path: &str) -> Vec<String> {
        main_nav(&self.page(path).await)
    }
}

/// What a person types into the link form.
struct Link<'a> {
    title: &'a str,
    path: &'a str,
    parent: Option<Uuid>,
    weight: &'a str,
}

impl Link<'_> {
    fn body(&self, form_page: &str) -> String {
        let mut fields = hidden(form_page, LINK_FORM);
        for (name, value) in [
            ("title", self.title.to_string()),
            ("path", self.path.to_string()),
            (
                "parent_id",
                self.parent.map(|p| p.to_string()).unwrap_or_default(),
            ),
            ("weight", self.weight.to_string()),
        ] {
            fields.push((name.to_string(), value));
        }
        encoded(&fields)
    }
}

/// The token and build id a form's page carries.
fn hidden(html: &str, form_id: &str) -> Vec<(String, String)> {
    let form = form_in(html, form_id).unwrap_or_else(|| panic!("no form {form_id}: {html}"));
    vec![
        (
            "_token".to_string(),
            common::input_value_in(form, "_token").expect("a CSRF token"),
        ),
        (
            "_form_build_id".to_string(),
            common::form_build_id(html, form_id),
        ),
    ]
}

fn encoded(fields: &[(String, String)]) -> String {
    fields
        .iter()
        .map(|(name, value)| {
            format!(
                "{}={}",
                urlencoding::encode(name),
                urlencoding::encode(value)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Every link the page draws as main navigation, in order: the header's own
/// list (without the account area), then every navigation bar's and `menu` tile's.
fn main_nav(html: &str) -> Vec<String> {
    let header = html
        .find("<ul class=\"site-nav__menu\"")
        .map(|start| {
            let list = &html[start..];
            &list[..list.find("</ul>").expect("the end of the header's list")]
        })
        .unwrap_or_default();
    let anchor = |part: &str, class: &str| -> Vec<String> {
        part.split("<a href=\"")
            .skip(1)
            .filter(|rest| rest[..rest.find('>').unwrap()].contains(class))
            .filter_map(|rest| rest.split('"').next().map(str::to_string))
            .collect()
    };
    let mut links = anchor(header, "site-nav__link");
    links.extend(anchor(html, "main-nav__link"));
    links.extend(anchor(html, "tile-menu__link"));
    links
}

fn saved(answer: &Answer) {
    assert_eq!(
        answer.status,
        StatusCode::SEE_OTHER,
        "not saved: {}",
        answer.body
    );
}

// ---------------------------------------------------------------------------
// A new site
// ---------------------------------------------------------------------------

/// A site made while it runs `trovato_blog` starts with Home and Blog, in a
/// tile in the navigation region, and a visitor sees them once and nothing
/// else.
#[test]
fn a_new_site_starts_with_home_and_its_posts() {
    run_test(async {
        let a = seed_site("bg79new").await;
        assert_eq!(a.main().await, [home(), posts()]);
        assert_eq!(
            main_tiles(&app().db, a.tenant).await,
            [("main_menu".to_string(), "navigation".to_string())]
        );
        let visitor = Browser::anonymous(app(), &a.host);
        let page = visitor.page("/").await;
        assert_eq!(main_nav(&page), ["/", "/blog"], "{page}");
        assert!(!page.contains("href=\"/media\""), "{page}");
        assert!(
            page.contains("region--navigation"),
            "the tile is in the navigation region: {page}"
        );
    });
}

/// A site that does not run `trovato_blog` when it is made starts with Home
/// alone: a link to a page that does not answer is no use.
#[test]
fn a_new_site_without_posts_starts_with_home_alone() {
    run_test(async {
        POSTS_POLICY.hold().await;
        let db = app().db.clone();
        site_plugins::set_policy(&db, "trovato_blog", SitePolicy::SiteChoice)
            .await
            .expect("offer the plugin");
        common::defer_cleanup(move || async move {
            site_plugins::set_policy(&db, "trovato_blog", SitePolicy::Required)
                .await
                .expect("put the policy back");
        });
        let a = make_site("bg79bare").await;
        assert_eq!(a.main().await, [home()]);
        assert_eq!(
            Browser::anonymous(app(), &a.host).nav("/").await,
            ["/"],
            "the front page"
        );
    });
}

/// A site whose owner emptied its main menu has none: the entries plugins
/// register never take its place.
#[test]
fn an_emptied_menu_is_not_filled_with_plugin_entries() {
    run_test(async {
        let a = seed_site("bg79empty").await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        for path in ["/", "/blog"] {
            let id = a.link_id(path).await;
            saved(
                &owner
                    .delete(&format!("{MENUS}/main/{id}/delete"), DELETE_FORM)
                    .await,
            );
        }
        for who in [&Browser::anonymous(app(), &a.host), &owner] {
            assert!(who.nav("/").await.is_empty());
        }
    });
}

/// The seeded tile is the owner's: hidden, the menu is on no page, moved, it
/// is where they put it, and deleted, it is neither put back nor replaced by
/// the header's own list.
#[test]
fn the_owner_decides_where_the_menu_is_drawn() {
    run_test(async {
        let a = seed_site("bg79tile").await;
        let visitor = Browser::anonymous(app(), &a.host);
        let db = &app().db;
        common::tiles::change(db, a.tenant, "main_menu", |tile| {
            tile.region = "sidebar".to_string();
        })
        .await;
        let page = visitor.page("/").await;
        assert_eq!(main_nav(&page), ["/", "/blog"], "moved");
        assert!(!page.contains("region--navigation"), "moved: {page}");
        let id = common::tiles::change(db, a.tenant, "main_menu", |tile| tile.status = 0)
            .await
            .id;
        assert!(visitor.nav("/").await.is_empty(), "hidden");
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        saved(
            &owner
                .delete(
                    &format!("/admin/structure/tiles/{id}/delete"),
                    "tile_delete_form",
                )
                .await,
        );
        assert!(visitor.nav("/").await.is_empty(), "deleted");
        assert!(main_tiles(&app().db, a.tenant).await.is_empty());
    });
}

/// A site with a `main` menu of its own and no tile for it, as every site
/// that imported one before BG79 has, keeps the header's own list.
#[test]
fn a_menu_without_a_tile_stays_in_the_header() {
    run_test(async {
        let a = seed_site("bg79older").await;
        for sql in [
            common::tiles::REMOVE_OF_SITE,
            "DELETE FROM site_config WHERE tenant_id = $1 AND key = 'theme_tiles_placed'",
        ] {
            sqlx::query(sql)
                .bind(a.tenant)
                .execute(&app().db)
                .await
                .expect("a site from before");
        }
        put_link(a.tenant, "main", "/older").await;
        let page = Browser::anonymous(app(), &a.host).page("/").await;
        assert_eq!(main_nav(&page), ["/", "/blog", "/older"]);
        assert!(
            !page.contains("main-nav__link") && !page.contains("tile-menu__link"),
            "{page}"
        );
    });
}

/// Every theme that draws the header itself leaves the menu to the tile, and
/// the sticky bar's panel, a second way to the same links, still lists them.
#[test]
fn every_theme_draws_the_menu_once() {
    use trovato_kernel::theme::choice::{self, Writer};
    run_test(async {
        let a = seed_site("bg79theme").await;
        put_link(a.tenant, "main", "/only-in-the-menu").await;
        let visitor = Browser::anonymous(app(), &a.host);
        let link = "href=\"/only-in-the-menu\"";
        let themes = common::project_root().join("themes");
        let mut names = vec!["stock".to_string()];
        for entry in std::fs::read_dir(themes).unwrap() {
            let dir = entry.unwrap().path();
            if dir.join("templates/page.html").exists() {
                names.push(dir.file_name().unwrap().to_string_lossy().into_owned());
            }
        }
        assert!(names.len() > 1, "{names:?}");
        choice::write(
            &app().db,
            app().state.theme(),
            a.tenant,
            Writer::NetworkAdmin,
            "themes_extra",
            json!(names[1..]),
        )
        .await
        .unwrap_or_else(|e| panic!("offer the themes: {e}"));
        for name in &names {
            for sticky in [false, true] {
                for (key, value) in [
                    (
                        format!("theme_settings.{name}"),
                        json!({ "sticky_bar": sticky }),
                    ),
                    ("theme_default".to_string(), json!(name)),
                ] {
                    choice::write(
                        &app().db,
                        app().state.theme(),
                        a.tenant,
                        Writer::NetworkAdmin,
                        &key,
                        value,
                    )
                    .await
                    .unwrap_or_else(|e| panic!("{key} for {name}: {e}"));
                }
                let page = visitor.page("/").await;
                // Locanda's own header has no sticky bar.
                let panels = page.matches("id=\"sticky-bar-menu\"").count();
                assert_eq!(panels, usize::from(sticky && name != "locanda"), "{name}");
                assert_eq!(
                    page.matches(link).count(),
                    1 + panels,
                    "{name}, sticky bar {sticky}: {page}"
                );
                assert_eq!(page.matches("main-nav__list").count(), 1, "{name}");
            }
        }
    });
}

// ---------------------------------------------------------------------------
// The owner's screens
// ---------------------------------------------------------------------------

/// The owner adds, reorders and removes a link on the site's own host; the
/// front page shows each change, and another site's menu stays as it was.
#[test]
fn an_owner_edits_the_main_menu_and_only_that_site_shows_it() {
    run_test(async {
        let (a, b) = (seed_site("bg79a").await, seed_site("bg79b").await);
        let before = all_links(b.tenant).await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        let visitor = Browser::anonymous(app(), &a.host);
        assert!(
            owner
                .page("/admin")
                .await
                .contains(&format!("href=\"{MENUS}\"")),
            "the admin leads the owner there"
        );
        let index = owner.page(MENUS).await;
        assert!(index.contains(&format!("{MENUS}/main")), "{index}");

        let about = |weight| Link {
            title: "About us",
            path: "/about",
            parent: None,
            weight,
        };
        saved(&owner.save(&format!("{MENUS}/main/add"), &about("5")).await);
        assert_eq!(visitor.nav("/").await, ["/", "/about", "/blog"]);
        assert!(
            owner
                .page(&format!("{MENUS}/main"))
                .await
                .contains("About us")
        );

        let id = a.link_id("/about").await;
        saved(
            &owner
                .save(&format!("{MENUS}/main/{id}/edit"), &about("20"))
                .await,
        );
        assert_eq!(visitor.nav("/").await, ["/", "/blog", "/about"]);

        let gone = a.link_id("/blog").await;
        saved(
            &owner
                .delete(&format!("{MENUS}/main/{gone}/delete"), DELETE_FORM)
                .await,
        );
        assert_eq!(visitor.nav("/").await, ["/", "/about"]);

        assert_eq!(all_links(b.tenant).await, before);
        assert_eq!(
            Browser::anonymous(app(), &b.host).nav("/").await,
            ["/", "/blog"]
        );
    });
}

/// A link of another site or of the network, named by id, answers as one that
/// does not exist, as a parent it is refused, and a menu only another site has
/// is not there.
#[test]
fn an_owner_reaches_no_other_sites_links() {
    run_test(async {
        let (a, b) = (seed_site("bg79mine").await, seed_site("bg79theirs").await);
        let theirs = put_link(b.tenant, "main", "/theirs").await;
        let menu = format!("only_{}", suffix());
        put_link(b.tenant, &menu, "/in-their-menu").await;
        // In a menu no test's page draws: every test here shares the network.
        let networks = put_link(
            DEFAULT_TENANT_ID,
            &format!("net_{}", suffix()),
            &format!("/net-{}", suffix()),
        )
        .await;
        let mut before = Vec::new();
        for tenant in [a.tenant, b.tenant] {
            before.push(all_links(tenant).await);
        }
        let network_row = |id: Uuid| async move {
            sqlx::query_as::<_, (String, Option<Uuid>)>(common::menu_links::sql(
                "SELECT title, parent_id FROM {links} l WHERE id = $1",
            ))
            .bind(id)
            .fetch_one(&app().db)
            .await
            .expect("the network's link is still there")
        };
        let network_before = network_row(networks).await;

        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        let own_form = owner.page(&format!("{MENUS}/main/add")).await;
        let own = a.link_id("/").await;
        let own_delete = owner.page(&format!("{MENUS}/main/{own}/delete")).await;
        for id in [theirs, networks] {
            let hijack = Link {
                title: "Taken",
                path: "/taken",
                parent: None,
                weight: "0",
            };
            for (verb, body) in [
                ("edit", hijack.body(&own_form)),
                ("delete", encoded(&hidden(&own_delete, DELETE_FORM))),
            ] {
                let path = format!("{MENUS}/main/{id}/{verb}");
                assert_eq!(owner.get(&path).await.status, StatusCode::NOT_FOUND);
                assert_eq!(owner.post(&path, body).await.status, StatusCode::NOT_FOUND);
            }
            for path in [
                format!("{MENUS}/main/add"),
                format!("{MENUS}/main/{own}/edit"),
            ] {
                let answer = owner
                    .save(
                        &path,
                        &Link {
                            title: "Under theirs",
                            path: "/under-theirs",
                            parent: Some(id),
                            weight: "0",
                        },
                    )
                    .await;
                assert_eq!(answer.status, StatusCode::OK, "{path}");
                assert!(answer.body.contains("parent_id-error"), "{}", answer.body);
            }
        }
        for path in [format!("{MENUS}/{menu}"), format!("{MENUS}/{menu}/add")] {
            assert_eq!(
                owner.get(&path).await.status,
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        let body = Link {
            title: "Squatter",
            path: "/squatter",
            parent: None,
            weight: "0",
        }
        .body(&own_form);
        assert_eq!(
            owner
                .post(&format!("{MENUS}/{menu}/add"), body)
                .await
                .status,
            StatusCode::NOT_FOUND
        );
        assert!(!owner.page(MENUS).await.contains(&menu));

        for (tenant, before) in [a.tenant, b.tenant].into_iter().zip(before) {
            assert_eq!(all_links(tenant).await, before);
        }
        assert_eq!(network_row(networks).await, network_before);
    });
}

/// The site's author, its moderator, a visitor and the owner of another site
/// open no menu page and change no link.
#[test]
fn nobody_without_the_permission_reaches_the_menus() {
    run_test(async {
        let (a, b) = (seed_site("bg79deny").await, seed_site("bg79other").await);
        a.person("author", site_roles::AUTHOR).await;
        a.person("moderator", site_roles::MODERATOR).await;
        let before = all_links(a.tenant).await;
        let id = a.link_id("/").await;
        let mut people = vec![Browser::anonymous(app(), &a.host)];
        for name in ["author", "moderator"] {
            people.push(Browser::sign_in(app(), &a.host, name).await);
        }
        // B's owner, carrying B's session to A's host.
        let mut stranger = Browser::sign_in(app(), &b.host, "owner").await;
        stranger.host = a.host.clone();
        people.push(stranger);
        for person in &people {
            for path in [
                MENUS.to_string(),
                format!("{MENUS}/main"),
                format!("{MENUS}/main/add"),
                format!("{MENUS}/main/{id}/edit"),
                format!("{MENUS}/main/{id}/delete"),
            ] {
                assert_refused(&person.get(&path).await, &path);
            }
            for path in [
                format!("{MENUS}/main/add"),
                format!("{MENUS}/main/{id}/edit"),
                format!("{MENUS}/main/{id}/delete"),
            ] {
                let body = "title=Taken&path=/taken&parent_id=&weight=0".to_string();
                assert_refused(&person.post(&path, body).await, &path);
            }
        }
        assert_eq!(all_links(a.tenant).await, before);
    });
}

fn assert_refused(answer: &Answer, path: &str) {
    assert!(
        answer.status == StatusCode::FORBIDDEN || answer.status.is_redirection(),
        "{path}: {} {}",
        answer.status,
        answer.body
    );
}

/// On the network host the permission opens nothing: the network's menus stay
/// `administer site`'s.
#[test]
fn the_permission_opens_nothing_on_the_network_host() {
    run_test(async {
        let app = app();
        let name = common::username("bg79net");
        app.create_test_user(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
            .await;
        let id = common::user_id_of(app, &name).await;
        common::grant_via_role(app, id, &[PERMISSION, "access administration pages"]).await;
        let holder = Browser::sign_in(app, NETWORK_HOST, &name).await;
        for path in [
            MENUS.to_string(),
            format!("{MENUS}/main"),
            format!("{MENUS}/main/add"),
        ] {
            assert_eq!(
                holder.get(&path).await.status,
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
    });
}

/// The item form offers its menu settings to whoever may edit the menus: the
/// site's owner on the site's own host, and not its author.
#[test]
fn the_item_form_offers_the_owner_a_menu_link() {
    run_test(async {
        let a = seed_site("bg79item").await;
        a.person("author", site_roles::AUTHOR).await;
        // Writing posts at all is a grant of the site's own, which its author
        // has from the start where the blog's type was there first.
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT id, 'create blog content' FROM roles \
             WHERE tenant_id = $1 AND local_name IN ('owner', 'author') \
             ON CONFLICT DO NOTHING",
        )
        .bind(a.tenant)
        .execute(&app().db)
        .await
        .expect("let both write posts");
        for (name, offered) in [("owner", true), ("author", false)] {
            let page = Browser::sign_in(app(), &a.host, name)
                .await
                .page("/item/add/blog")
                .await;
            assert_eq!(page.contains("name=\"menu_enabled\""), offered, "{name}");
        }
        // The owner's own link is taken, and one under another site's is not.
        let b = seed_site("bg79itemb").await;
        let theirs = b.link_id("/").await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        for (title, parent, taken) in [
            ("Under theirs", format!("main:{theirs}"), false),
            ("In our menu", "main:".to_string(), true),
        ] {
            let html = owner.page("/item/add/blog").await;
            let form = form_in(&html, "item_add_blog").expect("the item form");
            let mut fields = Vec::new();
            for name in ["_token", "_form_build_id", "_menu_rendered"] {
                fields.push((
                    name.to_string(),
                    common::input_value_in(form, name).unwrap_or_else(|| panic!("no {name}")),
                ));
            }
            for (name, value) in [
                ("title", title),
                ("field_body", "A post."),
                ("field_body_format", "filtered_html"),
                ("menu_enabled", "1"),
                ("menu_title", title),
                ("menu_parent", parent.as_str()),
                ("menu_weight", "3"),
                ("_menu_link", ""),
            ] {
                fields.push((name.to_string(), value.to_string()));
            }
            saved(&owner.post("/item/add/blog", encoded(&fields)).await);
            assert_eq!(
                a.main().await.iter().any(|link| link.0 == title),
                taken,
                "{title}"
            );
        }
        assert_eq!(b.main().await, [home(), posts()]);
    });
}

// ---------------------------------------------------------------------------
// Config import
// ---------------------------------------------------------------------------

/// `trovato config import <dir> --site <machine_name>`.
async fn import_into(machine: &str, dir: &std::path::Path) -> ConfigOpResult {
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
    .unwrap_or_else(|e| panic!("import into {machine}: {e:#}"))
}

fn write_link(dir: &std::path::Path, path: &str, title: &str, weight: i32) -> Uuid {
    let id = Uuid::now_v7();
    let link = json!({
        "id": id, "menu_name": "main", "path": path, "title": title, "parent_id": null,
        "weight": weight, "hidden": false, "plugin": "core", "stage_id": LIVE_STAGE_ID,
        "created": 0, "changed": 0,
    });
    std::fs::write(dir.join(format!("menu_link.{id}.yml")), link.to_string()).unwrap();
    id
}

/// A site's own `main` menu, imported, takes the place of the links it was
/// made with, and a second import changes nothing.
#[test]
fn an_imported_main_menu_replaces_the_seeded_links() {
    run_test(async {
        let (a, b) = (
            seed_site("bg79import").await,
            seed_site("bg79bystander").await,
        );
        let dir = tempfile::tempdir().unwrap();
        write_link(dir.path(), "/", "Start", 0);
        write_link(dir.path(), "/writing", "Writing", 1);
        write_link(dir.path(), "/about", "About", 2);
        let wanted: Vec<(String, String, i32)> = [
            ("Start", "/", 0),
            ("Writing", "/writing", 1),
            ("About", "/about", 2),
        ]
        .map(|(t, p, w)| (t.to_string(), p.to_string(), w))
        .into();

        let first = import_into(&a.machine, dir.path()).await;
        assert_eq!(first.total(), 3);
        assert_eq!(a.main().await, wanted);
        assert_eq!(
            Browser::anonymous(app(), &a.host).nav("/").await,
            ["/", "/writing", "/about"]
        );
        let again = import_into(&a.machine, dir.path()).await;
        assert_eq!((again.total(), again.unchanged), (0, 3));
        assert_eq!(a.main().await, wanted);
        assert_eq!(b.main().await, [home(), posts()]);

        // With no tile of its own the menu is in the header, as an imported
        // one always was, and the seeded tile is gone.
        let page = Browser::anonymous(app(), &a.host).page("/").await;
        assert!(
            !page.contains("main-nav__link") && !page.contains("tile-menu__link"),
            "{page}"
        );
        assert!(main_tiles(&app().db, a.tenant).await.is_empty());
        assert_eq!(main_tiles(&app().db, b.tenant).await.len(), 1);
    });
}

/// A seeded tile the owner has moved was put there on purpose: an imported
/// menu is drawn where they put it, once.
#[test]
fn an_imported_main_menu_is_drawn_where_the_owner_put_the_tile() {
    run_test(async {
        let a = seed_site("bg79moved").await;
        common::tiles::change(&app().db, a.tenant, "main_menu", |tile| {
            tile.region = "sidebar".to_string();
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        write_link(dir.path(), "/writing", "Writing", 1);
        import_into(&a.machine, dir.path()).await;
        assert_eq!(
            main_tiles(&app().db, a.tenant).await,
            [("main_menu".to_string(), "sidebar".to_string())]
        );
        let page = Browser::anonymous(app(), &a.host).page("/").await;
        assert_eq!(main_nav(&page), ["/writing"], "{page}");
        assert_eq!(page.matches("main-nav__list").count(), 1, "{page}");
    });
}

/// An imported tile that shows the `main` menu takes the seeded tile's place,
/// so the menu is still drawn once.
#[test]
fn an_imported_menu_tile_replaces_the_seeded_one() {
    run_test(async {
        let a = seed_site("bg79tiles").await;
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::now_v7();
        let name = format!("own_nav_{}", suffix());
        std::fs::write(
            dir.path().join(format!("tile.{id}.yml")),
            json!({
                "id": id, "machine_name": name, "label": "Ours", "region": "header",
                "tile_type": "menu", "config": { "menu_name": "main" }, "visibility": {},
                "weight": 0, "status": 1, "plugin": "core", "stage_id": LIVE_STAGE_ID,
                "created": 0, "changed": 0,
            })
            .to_string(),
        )
        .unwrap();
        import_into(&a.machine, dir.path()).await;
        assert_eq!(
            main_tiles(&app().db, a.tenant).await,
            [(name, "header".to_string())]
        );
        assert_eq!(
            Browser::anonymous(app(), &a.host).nav("/").await,
            ["/", "/blog"]
        );
    });
}

/// A site takes a tile called `main_menu` back after deleting it, though every
/// other site has one of that name.
#[test]
fn a_site_restores_its_exported_menu() {
    run_test(async {
        let a = seed_site("bg79back").await;
        let dir = tempfile::tempdir().unwrap();
        let scope = scope_of(a.tenant);
        let storage = DirectConfigStorage::new(app().db.clone());
        let exported = tenant_scope::scope(
            scope,
            config_yaml::export_config(&storage, &app().db, dir.path(), false),
        )
        .await
        .expect("export the site");
        assert!(
            !exported
                .warnings
                .iter()
                .any(|w| w.contains("theme_tiles_placed")),
            "{:?}",
            exported.warnings
        );
        for sql in [
            common::tiles::REMOVE_OF_SITE,
            "DELETE FROM item WHERE kind = 7 AND tenant_id = $1",
        ] {
            sqlx::query(sql)
                .bind(a.tenant)
                .execute(&app().db)
                .await
                .unwrap();
        }
        import_into(&a.machine, dir.path()).await;
        assert_eq!(a.main().await, [home(), posts()]);
        assert_eq!(main_tiles(&app().db, a.tenant).await.len(), 1);
        let again = import_into(&a.machine, dir.path()).await;
        assert_eq!(again.total(), 0);
    });
}

/// The network's own export holds no other site's menu, seeded or not: it is the
/// main site's. Loading a set with another site's links takes nothing from the main
/// site for them.
#[test]
fn a_network_export_leaves_out_the_sites_seeded_menus() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg79_export").await;
        let pool = db.pool();
        let site = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'one', 'one')")
            .bind(site)
            .execute(pool)
            .await
            .unwrap();
        for tenant in [site, DEFAULT_TENANT_ID] {
            sqlx::query("SELECT seed_site_main_menu($1)")
                .bind(tenant)
                .execute(pool)
                .await
                .unwrap();
        }
        insert_link(pool, site, "main", "/made-by-hand").await;
        let storage = DirectConfigStorage::new(pool.clone());
        let dir = tempfile::tempdir().unwrap();
        config_yaml::export_config(&storage, pool, dir.path(), false)
            .await
            .expect("export the network");
        let count = |kind: &str| {
            std::fs::read_dir(dir.path())
                .unwrap()
                .filter(|f| {
                    let name = f.as_ref().unwrap().file_name();
                    name.to_string_lossy().starts_with(kind)
                })
                .count()
        };
        // The main site's seeded link, and not the one the other site's owner made; the
        // main site's own tiles, the main menu's and those of the menus every site has
        // a tile for.
        assert_eq!((count("menu_link."), count("tile.")), (1, 4));

        // A set with that site's link alone replaces nothing of the main site's.
        let own = tempfile::tempdir().unwrap();
        tenant_scope::scope(
            scope_of(site),
            config_yaml::export_config(&storage, pool, own.path(), false),
        )
        .await
        .expect("export the site");
        let only = tempfile::tempdir().unwrap();
        for file in std::fs::read_dir(own.path()).unwrap() {
            let file = file.unwrap().path();
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if text.contains("/made-by-hand") {
                std::fs::copy(&file, only.path().join(file.file_name().unwrap())).unwrap();
            }
        }
        assert_eq!(std::fs::read_dir(only.path()).unwrap().count(), 1);
        config_yaml::import_config(&storage, pool, only.path(), false)
            .await
            .expect("import it back");
        assert_eq!(main_menu(pool, DEFAULT_TENANT_ID).await, [home()]);
    });
}

/// An import that carries no `main` menu leaves the seeded one, and one
/// carrying links the owner added beside it leaves those.
#[test]
fn an_import_replaces_only_the_seeded_links() {
    run_test(async {
        let a = seed_site("bg79keep").await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("variable.site_slogan.yml"),
            json!({ "key": "site_slogan", "value": "Kept" }).to_string(),
        )
        .unwrap();
        import_into(&a.machine, dir.path()).await;
        assert_eq!(a.main().await, [home(), posts()]);

        put_link(a.tenant, "main", "/added-by-the-owner").await;
        write_link(dir.path(), "/", "Start", 0);
        import_into(&a.machine, dir.path()).await;
        let paths: Vec<String> = a.main().await.into_iter().map(|l| l.1).collect();
        assert_eq!(paths, ["/", "/added-by-the-owner"]);
    });
}

// ---------------------------------------------------------------------------
// Sites there already are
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

/// The migrations, up to and without `limit` when one is given.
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

/// A link of a site made before menu links were items.
async fn insert_old_link(pool: &PgPool, tenant: Uuid, menu: &str, path: &str, hidden: bool) {
    sqlx::query(
        "INSERT INTO menu_link (id, menu_name, path, title, hidden, created, changed, tenant_id) \
         VALUES (gen_random_uuid(), $2, $3, 'Theirs', $4, 0, 0, $1)",
    )
    .bind(tenant)
    .bind(menu)
    .bind(path)
    .bind(hidden)
    .execute(pool)
    .await
    .expect("a link from before");
}

async fn insert_link(pool: &PgPool, tenant: Uuid, menu: &str, path: &str) {
    common::menu_links::put(
        pool,
        &[common::menu_links::Link::new(tenant, menu, path, "Theirs")],
    )
    .await;
}

type Rows = Vec<Vec<Value>>;

const PLACED_NAMES: &str = "SELECT to_jsonb(c) FROM site_config c \
     WHERE key = 'theme_tiles_placed' ORDER BY tenant_id";

/// Every menu link, tile, place of one and remembered tile name there is.
async fn everything(pool: &PgPool) -> Rows {
    all_of(
        pool,
        &[
            "SELECT to_jsonb(i) FROM item i WHERE kind IN (6, 7) ORDER BY id",
            "SELECT to_jsonb(p) FROM tile_placement p ORDER BY id",
            PLACED_NAMES,
        ],
    )
    .await
}

/// [`everything`] in a database where a tile and a link were rows of `tile` and
/// `menu_link`.
async fn everything_before_the_move(pool: &PgPool) -> Rows {
    let links = "SELECT to_jsonb(m) FROM menu_link m ORDER BY id";
    let tiles = "SELECT to_jsonb(t) FROM tile t ORDER BY id";
    all_of(pool, &[links, tiles, PLACED_NAMES]).await
}

async fn all_of(pool: &PgPool, reads: &[&'static str]) -> Rows {
    let mut all = Vec::new();
    for sql in reads {
        all.push(sqlx::query_scalar(*sql).fetch_all(pool).await.unwrap());
    }
    all
}

/// The migrations give a site without a `main` menu the links and the tile a
/// new site has, leave one that has a `main` menu alone, whether or not it
/// shows a link, never touch the default tenant, and give the permission to
/// each site's owner role alone. Run again, they change nothing.
#[test]
fn existing_sites_are_given_a_main_menu_once() {
    run_test(async {
        let seed = migration_ending(SEED_MIGRATION);
        let grant = migration_ending(GRANT_MIGRATION);
        let first = version_of(&seed).min(version_of(&grant));
        let db = trovato_test_utils::ScratchDb::create("bg79_mig").await;
        let pool = db.pool();
        migrate(pool, Some(first)).await;

        let [bare, posting, owned, hidden_only, footer_only] =
            std::array::from_fn(|_| Uuid::now_v7());
        for (id, name) in [
            (bare, "bare"),
            (posting, "posting"),
            (owned, "owned"),
            (hidden_only, "hidden"),
            (footer_only, "footer"),
        ] {
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(id)
                .bind(name)
                .execute(pool)
                .await
                .expect("a site made before the upgrade");
        }
        // Offered to every site, and `posting` alone switched it on.
        for sql in [
            "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
             VALUES ('trovato_blog', 1, '1.0.0', 0, 0)",
            "INSERT INTO plugin_site_policy (plugin, policy, updated_at) \
             VALUES ('trovato_blog', 'site_choice', 0)",
        ] {
            sqlx::query(sql).execute(pool).await.expect("the plugin");
        }
        sqlx::query(
            "INSERT INTO plugin_tenant (plugin, tenant_id, enabled, set_by, updated_at) \
             VALUES ('trovato_blog', $1, TRUE, 'site', 0)",
        )
        .bind(posting)
        .execute(pool)
        .await
        .expect("the site's choice");
        insert_old_link(pool, owned, "main", "/theirs", false).await;
        insert_old_link(pool, hidden_only, "main", "/hidden", true).await;
        insert_old_link(pool, footer_only, "footer", "/imprint", false).await;
        let mut owners = BTreeSet::new();
        for (tenant, local) in [
            (bare, "owner"),
            (bare, "author"),
            (bare, "moderator"),
            (bare, "co_owner"),
            (owned, "owner"),
            (DEFAULT_TENANT_ID, "owner"),
        ] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO roles (id, name, tenant_id, local_name) VALUES ($1, $2, $3, $4)",
            )
            .bind(id)
            .bind(format!("bg79-{local}-{}", id.simple()))
            .bind(tenant)
            .bind(local)
            .execute(pool)
            .await
            .expect("a role");
            if tenant != DEFAULT_TENANT_ID && local == "owner" {
                owners.insert(id);
            }
        }
        let network_before: Vec<(String, String, i32)> = sqlx::query_as(
            "SELECT title, path, weight FROM menu_link \
             WHERE tenant_id = $1 AND menu_name = 'main' ORDER BY weight, title",
        )
        .bind(DEFAULT_TENANT_ID)
        .fetch_all(pool)
        .await
        .unwrap();
        let tiles_before: i64 = sqlx::query_scalar("SELECT count(*) FROM tile")
            .fetch_one(pool)
            .await
            .unwrap();

        // As far as the release the seed was written for: a later one makes the
        // tiles items, and runs neither file again.
        let moved = version_of(&migration_ending(TILES_MOVE_MIGRATION));
        migrate(pool, Some(moved)).await;
        let after = everything_before_the_move(pool).await;
        for file in [&seed, &grant] {
            let sql = std::fs::read_to_string(file).unwrap();
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(pool)
                .await
                .expect("run the migration again");
        }
        assert_eq!(everything_before_the_move(pool).await, after);

        migrate(pool, None).await;

        let tile = vec![("main_menu".to_string(), "navigation".to_string())];
        assert_eq!(main_menu(pool, bare).await, [home()]);
        assert_eq!(main_menu(pool, posting).await, [home(), posts()]);
        assert_eq!(main_menu(pool, footer_only).await, [home()]);
        for site in [bare, posting, footer_only] {
            assert_eq!(main_tiles(pool, site).await, tile);
        }
        for (site, path) in [(owned, "/theirs"), (hidden_only, "/hidden")] {
            assert_eq!(
                main_menu(pool, site).await,
                [("Theirs".to_string(), path.to_string(), 0)]
            );
            assert!(main_tiles(pool, site).await.is_empty());
        }
        assert_eq!((network_before, tiles_before), (Vec::new(), 0));
        assert_eq!(
            (
                main_menu(pool, DEFAULT_TENANT_ID).await,
                main_tiles(pool, DEFAULT_TENANT_ID).await
            ),
            (Vec::new(), Vec::new()),
            "SQL cannot tell the main site from a single site, so it adds nothing"
        );
        let held: Vec<Uuid> =
            sqlx::query_scalar("SELECT role_id FROM role_permissions WHERE permission = $1")
                .bind(PERMISSION)
                .fetch_all(pool)
                .await
                .unwrap();
        assert_eq!(held.into_iter().collect::<BTreeSet<_>>(), owners);
    });
}

// ---------------------------------------------------------------------------
// The main site and a single site, as a server starts them
// ---------------------------------------------------------------------------

/// Start `trovato serve` on `db`, with `env`, read `/` from `host` once it
/// answers, and stop it.
async fn front_page_of_a_server(
    db: &trovato_test_utils::ScratchDb,
    env: &[(&str, &str)],
    host: &str,
) -> String {
    let work = tempfile::tempdir().unwrap();
    let root = common::project_root();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"));
    command
        .arg("serve")
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", db.url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn,trovato=info")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("PLUGINS_DIR", work.path().join("plugins"))
        .env("COOKIE_SECURE", "never")
        .env("PORT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn trovato serve");
    // The server names the port it bound in `bound=<address>`, in colour.
    let colour = regex::Regex::new("\u{1b}\\[[0-9;]*m").unwrap();
    let bound = regex::Regex::new(r"bound=\S+:(\d+)").unwrap();
    let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut log = String::new();
    let port = loop {
        let line = tokio::time::timeout(Duration::from_secs(300), lines.next_line())
            .await
            .expect("the server says which port it bound")
            .expect("read the server's log")
            .unwrap_or_else(|| panic!("the server stopped: {log}"));
        let line = colour.replace_all(&line, "").into_owned();
        if let Some(found) = bound.captures(&line) {
            break found[1].to_string();
        }
        log.push_str(&line);
        log.push('\n');
    };
    // Read on, so the server never waits on a full pipe.
    let reader = tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    let deadline = Instant::now() + Duration::from_secs(300);
    let body = loop {
        let answer = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/"))
            .header("host", host)
            .send()
            .await;
        if let Ok(answer) = answer
            && answer.status().is_success()
        {
            break answer.text().await.expect("read the front page");
        }
        assert!(Instant::now() < deadline, "the front page never answered");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    child.kill().await.expect("stop the server");
    reader.await.expect("the log reader");
    body.replace("&#x2F;", "/")
}

/// A database a site was installed on.
async fn installed_db(label: &str) -> trovato_test_utils::ScratchDb {
    let db = common::migrated_db::migrated_scratch_db(label).await;
    trovato_kernel::models::SiteConfig::mark_installed(db.pool())
        .await
        .expect("mark it installed");
    db
}

/// The main site of a `host` mode install is given its menu by the first
/// server that starts, and once: an owner who empties it does not get it back.
#[test]
fn the_main_site_is_given_a_menu_once() {
    run_test(async {
        let db = installed_db("bg79_net").await;
        let host = [
            ("TENANT_RESOLUTION_METHOD", "host"),
            ("NETWORK_HOST", NETWORK_HOST),
            ("BASE_DOMAIN", BASE_DOMAIN),
        ];
        let page = front_page_of_a_server(&db, &host, NETWORK_HOST).await;
        assert_eq!(main_nav(&page), ["/"], "{page}");
        assert_eq!(main_menu(db.pool(), DEFAULT_TENANT_ID).await, [home()]);
        for sql in [
            "DELETE FROM item WHERE kind = 7 AND menu_name = 'main'",
            "DELETE FROM item WHERE id IN \
             (SELECT tile_id FROM tile_placement WHERE machine_name = 'main_menu')",
        ] {
            let done = sqlx::query(sql).execute(db.pool()).await.unwrap();
            assert_eq!(done.rows_affected(), 1, "{sql}");
        }
        let page = front_page_of_a_server(&db, &host, NETWORK_HOST).await;
        assert!(main_nav(&page).is_empty(), "{page}");
        assert!(main_menu(db.pool(), DEFAULT_TENANT_ID).await.is_empty());
        assert!(main_tiles(db.pool(), DEFAULT_TENANT_ID).await.is_empty());
    });
}

/// A main site that has a `main` menu keeps it, in the header, and is not
/// given one when its owner empties it later.
#[test]
fn a_main_site_with_a_menu_keeps_it() {
    run_test(async {
        let db = installed_db("bg79_own").await;
        insert_link(db.pool(), DEFAULT_TENANT_ID, "main", "/theirs").await;
        let host = [
            ("TENANT_RESOLUTION_METHOD", "host"),
            ("NETWORK_HOST", NETWORK_HOST),
            ("BASE_DOMAIN", BASE_DOMAIN),
        ];
        let page = front_page_of_a_server(&db, &host, NETWORK_HOST).await;
        assert_eq!(main_nav(&page), ["/theirs"], "{page}");
        sqlx::query("DELETE FROM item WHERE kind = 7")
            .execute(db.pool())
            .await
            .unwrap();
        front_page_of_a_server(&db, &host, NETWORK_HOST).await;
        assert!(main_menu(db.pool(), DEFAULT_TENANT_ID).await.is_empty());
        assert!(main_tiles(db.pool(), DEFAULT_TENANT_ID).await.is_empty());
    });
}

/// Neither the migrations nor a starting server add a link or a tile to a
/// single site.
#[test]
fn a_single_site_is_given_nothing() {
    run_test(async {
        let db = installed_db("bg79_one").await;
        let before = everything(db.pool()).await;
        assert!(main_menu(db.pool(), DEFAULT_TENANT_ID).await.is_empty());
        assert!(main_tiles(db.pool(), DEFAULT_TENANT_ID).await.is_empty());
        front_page_of_a_server(&db, &[], "localhost").await;
        assert_eq!(everything(db.pool()).await, before);
    });
}

/// A single site with no `main` menu draws the plugins' root entries in its
/// header, as it always has.
#[test]
fn a_single_site_without_a_menu_draws_the_plugin_entries() {
    run_test(async {
        let app = build_app(TenantResolution::Default).await;
        let page = Browser::anonymous(&app, "localhost").page("/").await;
        assert_eq!(main_nav(&page), ["/", "/blog"], "{page}");
        assert!(
            !page.contains("main-nav__link") && !page.contains("tile-menu__link"),
            "{page}"
        );
        assert!(main_menu(&app.db, DEFAULT_TENANT_ID).await.is_empty());

        // Sites left from a time the install hosted some, seeded as every site
        // is, are not on its pages.
        for name in ["left_one", "left_two"] {
            let id = Uuid::now_v7();
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(id)
                .bind(name)
                .execute(&app.db)
                .await
                .unwrap();
            sqlx::query("SELECT seed_site_main_menu($1)")
                .bind(id)
                .execute(&app.db)
                .await
                .unwrap();
        }
        trovato_kernel::menu::invalidate_config_menus();
        let page = Browser::anonymous(&app, "localhost").page("/").await;
        assert_eq!(main_nav(&page), ["/", "/blog"], "{page}");
        assert!(
            !page.contains("main-nav__link") && !page.contains("tile-menu__link"),
            "{page}"
        );
    });
}

// ---------------------------------------------------------------------------
// What a page costs
// ---------------------------------------------------------------------------

/// Records every statement sqlx runs, from its `sqlx::query` events.
struct Statements(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

struct StatementText(String);

impl tracing::field::Visit for StatementText {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "summary" {
            self.0 = format!("{value:?}");
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "summary" {
            self.0 = value.to_string();
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() == "sqlx::query" {
            let mut text = StatementText(String::new());
            event.record(&mut text);
            self.0.lock().unwrap().push(text.0);
        }
    }
}

/// A warm front page of a hosted site runs as many statements as it did when
/// the header drew the plugin entries.
#[test]
fn a_warm_front_page_runs_as_many_statements_as_before() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;
    run_test(async {
        let a = seed_site("bg79cost").await;
        let visitor = Browser::anonymous(app(), &a.host);
        common::scoped_subscribers_see_every_callsite();
        common::settle_cache_generations().await;
        // Another test's write clears the shared menu cache between two
        // requests, so the fewest of several is the warm page's own cost.
        let mut fewest: Option<Vec<String>> = None;
        for _ in 0..8 {
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let subscriber = tracing_subscriber::registry().with(Statements(seen.clone()));
            visitor.page("/").with_subscriber(subscriber).await;
            let ran = seen.lock().unwrap().clone();
            if fewest.as_ref().is_none_or(|f| ran.len() < f.len()) {
                fewest = Some(ran);
            }
        }
        let ran = fewest.expect("a page was read");
        assert_eq!(ran.len(), WARM_FRONT_PAGE_STATEMENTS, "{ran:#?}");
    });
}
