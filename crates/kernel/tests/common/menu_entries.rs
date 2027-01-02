//! A single site whose plugins put entries in its menus, and what its tests say and read of
//! them: what `menu_override_test` and `menu_override_servers_test` share. Each includes it
//! with `#[path]`, beside `menu_sites`.
//!
//! One app on a scratch database of this process, with four plugins: `trovato_blog`
//! (`/blog`), `test_main_entries` (entries of `main`, one gated and one under it),
//! `test_menu_entries` (entries under `/user`) and `trovato_audit_log`. Its menus are
//! everybody's, so one test runs at a time.

#![allow(dead_code)]

use std::sync::OnceLock;

use serde_json::{Value, json};
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::{self as config_yaml, ConfigOpResult};
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::tile::Tile;
use trovato_kernel_test_common::{self as common, TestApp};
use uuid::Uuid;

use super::menu_sites::*;

pub const PLUGINS: [&str; 4] = [
    "trovato_blog",
    "test_main_entries",
    "test_menu_entries",
    "trovato_audit_log",
];
pub const PAGE: &str = "/test-main-entries/page";
pub const UNDER: &str = "/test-main-entries/page/under";
pub const LAST: &str = "/test-main-entries/last";
/// A route its plugin keeps out of menus.
pub const APART: &str = "/test-main-entries/apart";
pub const EXTRA: &str = "/test-menu-entries/extra";
pub const MINE: &str = "/user/{uid}/test-menu-entries";
/// The one the other plugin put an entry under.
pub const ACCOUNT_ENTRY: &str = "/test-main-entries/account";
pub const PERM_PAGE: &str = "see test main page";
pub const PERM_EXTRA: &str = "see test menu extra";

pub const FORM: &str = "menu_override_form";
pub const SET: &str = "menu_override_set";
pub const LOOP: &str = "An entry cannot be under itself or under one of its own.";

/// The database of [`site`], for a second server on it.
pub static DATABASE: OnceLock<String> = OnceLock::new();

/// Held by each test while it runs.
pub static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A single site's server on [`DATABASE`] that has `plugins`.
pub async fn server(plugins: &[&str]) -> TestApp {
    let dir = tempfile::tempdir().expect("a plugins directory");
    for name in plugins {
        copy_plugin(name, dir.path());
    }
    let (url, from) = (
        DATABASE.get().expect("a database").clone(),
        dir.path().to_path_buf(),
    );
    let app = TestApp::with_config(move |config| {
        config.database_url = url;
        config.plugins_dirs = vec![from];
        config.disabled_plugins = Vec::new();
        config.database_max_connections = 8;
    })
    .await;
    // Loaded at boot; nothing a test here requests reads it afterwards.
    dir.close().expect("remove the plugins directory");
    app
}

pub fn copy_plugin(name: &str, into: &std::path::Path) {
    let from = common::project_root().join("plugins").join(name);
    let to = into.join(name);
    std::fs::create_dir_all(to.join("migrations")).unwrap();
    for file in [format!("{name}.wasm"), format!("{name}.info.toml")] {
        std::fs::copy(from.join(&file), to.join(&file))
            .unwrap_or_else(|e| panic!("copy {name}/{file} (build the plugins first): {e}"));
    }
    for migration in std::fs::read_dir(from.join("migrations"))
        .into_iter()
        .flatten()
    {
        let migration = migration.unwrap().path();
        let name = migration.file_name().unwrap();
        std::fs::copy(&migration, to.join("migrations").join(name)).unwrap();
    }
}

/// The site's server, which every helper of [`menu_sites`] asks from then on.
pub fn site() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("bg15vo").await;
                DATABASE.set(db.url()).expect("the one database");
                for name in PLUGINS {
                    trovato_kernel::plugin::status::install_plugin(db.pool(), name, "1.0.0")
                        .await
                        .expect("enable the plugin");
                }
                db.keep_until_exit().await;
                server(&PLUGINS).await
            })
        })
        .join()
        .expect("single site test app init thread panicked")
    })
}

/// Run `test` with no other beside it, on a site without a link, an override or a tile of
/// another test. They are taken away here and not when a test ends, since the next one may
/// have begun by then.
pub fn on_site<F: std::future::Future<Output = ()>>(test: F) {
    site();
    common::run_test(async {
        let _alone = ALONE.lock().await;
        sqlx::query("DELETE FROM item WHERE kind = 7")
            .execute(&app().db)
            .await
            .unwrap();
        for tile in Tile::list_all(&app().db).await.expect("list the tiles") {
            if tile.machine_name.starts_with("bg15vo_") {
                Tile::delete(&app().db, tile.id)
                    .await
                    .expect("remove a tile");
            }
        }
        store("main", None).await;
        store("account", None).await;
        test.await;
    });
}

/// Store `overrides` of a menu as they are, past every check, with the levels every menu has
/// at first, and every cache cleared.
pub async fn store(menu: &str, overrides: Option<Value>) {
    sqlx::query(
        "INSERT INTO menu (tenant_id, name, label, settings) VALUES ($1, $2, $2, $3) \
         ON CONFLICT (tenant_id, name) DO UPDATE SET settings = EXCLUDED.settings, \
                                                     max_depth = EXCLUDED.max_depth",
    )
    .bind(DEFAULT_TENANT_ID)
    .bind(menu)
    .bind(overrides.map_or_else(|| json!({}), |o| json!({ "overrides": o })))
    .execute(&app().db)
    .await
    .expect("store the overrides");
    trovato_kernel::menu::invalidate_config_menus();
}

pub async fn settings(menu: &str) -> Value {
    sqlx::query_scalar("SELECT settings FROM menu WHERE tenant_id = $1 AND name = $2")
        .bind(DEFAULT_TENANT_ID)
        .bind(menu)
        .fetch_one(&app().db)
        .await
        .expect("the menu's settings")
}

pub fn visitor() -> Browser {
    Browser::anonymous("localhost")
}

/// Somebody signed in who holds `permissions`.
pub async fn member(permissions: &[&str]) -> (Uuid, Browser) {
    let (id, cookies) = common::user_holding(app(), "bg15vo", permissions).await;
    let mut browser = Browser::anonymous("localhost");
    browser.cookies = cookies;
    (id, browser)
}

/// Somebody who may edit the menus.
pub async fn editor() -> (Uuid, Browser) {
    member(&["administer menus", "access administration pages"]).await
}

pub async fn administrator() -> Browser {
    let name = format!("admin-{}", suffix());
    app()
        .create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    Browser::sign_in("localhost", &name).await
}

/// The navigation an administrator's page context carries, as a theme reads it.
pub async fn menus_of_a_theme() -> trovato_kernel::menu::SiteMenus {
    let viewer = trovato_kernel::tap::UserContext::administrator(Uuid::now_v7(), Vec::new());
    trovato_kernel::menu::navigation::site_menus(&app().state, &viewer, "en", "/").await
}

/// What the select `name` of a form has chosen.
pub fn chosen(form: &str, name: &str) -> Option<String> {
    let at = form.find(&format!("name=\"{name}\""))?;
    let select = &form[at..at + form[at..].find("</select>")?];
    let before = &select[..select.find("\" selected")?];
    Some(before[before.rfind('"')? + 1..].to_string())
}

/// The links of the list of class `list`, in order, with how deep each is.
pub fn drawn_in(html: &str, list: &str) -> Vec<(usize, String, String)> {
    let Some(at) = html.find(&format!("<ul class=\"{list}\"")) else {
        return Vec::new();
    };
    let (mut rest, mut depth, mut links) = (&html[at..], 0, Vec::new());
    while let Some(tag) = rest.find('<') {
        rest = &rest[tag..];
        if rest.starts_with("<ul") {
            depth += 1;
        } else if rest.starts_with("</ul") {
            depth -= 1;
            if depth == 0 {
                break;
            }
        } else if let Some(anchor) = rest.strip_prefix("<a href=\"") {
            let (href, after) = anchor.split_once('"').unwrap();
            let after = &after[after.find('>').unwrap() + 1..];
            let text = &after[..after.find("</a>").unwrap()];
            links.push((depth - 1, href.to_string(), text.trim().to_string()));
        }
        rest = &rest[1..];
    }
    links
}

pub fn plain(links: &[(usize, String, String)]) -> Vec<(usize, &str, &str)> {
    links
        .iter()
        .map(|(depth, href, title)| (*depth, href.as_str(), title.as_str()))
        .collect()
}

/// The main navigation in the header of the front page, as `who` sees it.
pub async fn header(who: &Browser) -> Vec<(usize, String, String)> {
    drawn_in(&who.page("/").await, "site-nav__menu")
}

/// The entries of `test_menu_entries` in the account links of the header, as `who` sees them.
pub async fn account(who: &Browser) -> Vec<(usize, String, String)> {
    drawn_in(&who.page("/").await, "site-nav__account")
        .into_iter()
        .filter(|(_, href, _)| href.contains("test-menu-entries"))
        .collect()
}

pub fn screen(menu: &str, path: &str) -> String {
    format!("{MENUS}/{menu}/override?path={}", urlencoding::encode(path))
}

/// Say `fields` of the entry at `path` on its form.
pub async fn say(who: &Browser, menu: &str, path: &str, fields: &[(&str, &str)]) -> Answer {
    who.submit(&screen(menu, path), FORM, fields).await
}

/// The row of the entry at `path` on its menu's page, as text.
pub fn row(html: &str, path: &str) -> Option<String> {
    let html = &html[html.find("id=\"plugin-entries\"")?..];
    let at = html.find(&format!("<code>{path}</code>"))?;
    let start = html[..at].rfind("<tr>")?;
    let row = &html[start..at + html[at..].find("</tr>")?];
    let mut text = String::new();
    let mut tag = false;
    for c in row.chars() {
        match c {
            '<' => tag = true,
            '>' => {
                tag = false;
                text.push(' ');
            }
            c if !tag => text.push(c),
            _ => {}
        }
    }
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Call a tool as an editor of the menus.
pub async fn call_here(
    name: &str,
    input: Value,
) -> Result<Value, trovato_kernel::tools::ToolError> {
    static EDITOR: tokio::sync::OnceCell<Uuid> = tokio::sync::OnceCell::const_new();
    let id = EDITOR
        .get_or_init(|| async {
            let name = format!("editor-{}", suffix());
            app()
                .create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
                .await;
            sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
                .bind(&name)
                .fetch_one(&app().db)
                .await
                .unwrap()
        })
        .await;
    call(DEFAULT_TENANT_ID, *id, name, input).await
}

pub async fn export() -> String {
    let storage = DirectConfigStorage::new(app().db.clone());
    let dir = tempfile::tempdir().expect("a directory");
    config_yaml::export_config(&storage, &app().db, dir.path(), false)
        .await
        .expect("export the site");
    std::fs::read_to_string(dir.path().join("menu.main.yml")).expect("the menu's file")
}

pub async fn import(file: &str) -> anyhow::Result<ConfigOpResult> {
    let storage = DirectConfigStorage::new(app().db.clone());
    let dir = tempfile::tempdir().expect("a directory");
    std::fs::write(dir.path().join("menu.main.yml"), file).expect("write the file");
    config_yaml::import_config(&storage, &app().db, dir.path(), false).await
}
