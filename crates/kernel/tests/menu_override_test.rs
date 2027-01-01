#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The entries plugins put in the menus of a single site can be renamed, moved and
//! hidden (BG15 part 21, decision 5).
//!
//! What a site says of an entry is `settings.overrides` of the entry's menu, by the path
//! the plugin registered. Its page is the plugin's: no override opens or closes it.
//!
//! One app on a scratch database of this process, with four plugins: `trovato_blog`
//! (`/blog`), `test_main_entries` (entries of `main`, one gated and one under it),
//! `test_menu_entries` (entries under `/user`) and `trovato_audit_log`. Its menus are
//! everybody's, so one test runs at a time. Requires Postgres (a user allowed to create a
//! database), Redis, and the plugins built (`./scripts/ci-build-plugins.sh`).

mod common;
#[path = "common/menu_sites.rs"]
mod menu_sites;

use std::sync::OnceLock;

use axum::http::StatusCode;
use common::{TestApp, form_in};
use menu_sites::*;
use serde_json::{Value, json};
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::{self as config_yaml, ConfigOpResult};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use uuid::Uuid;

const PLUGINS: [&str; 4] = [
    "trovato_blog",
    "test_main_entries",
    "test_menu_entries",
    "trovato_audit_log",
];
const PAGE: &str = "/test-main-entries/page";
const UNDER: &str = "/test-main-entries/page/under";
const LAST: &str = "/test-main-entries/last";
/// A route its plugin keeps out of menus.
const APART: &str = "/test-main-entries/apart";
const EXTRA: &str = "/test-menu-entries/extra";
const MINE: &str = "/user/{uid}/test-menu-entries";
/// The one the other plugin put an entry under.
const ACCOUNT_ENTRY: &str = "/test-main-entries/account";
const PERM_PAGE: &str = "see test main page";
const PERM_EXTRA: &str = "see test menu extra";

const FORM: &str = "menu_override_form";
const SET: &str = "menu_override_set";
const LOOP: &str = "An entry cannot be under itself or under one of its own.";

/// The database of [`site`], for a second server on it.
static DATABASE: OnceLock<String> = OnceLock::new();

/// Held by each test while it runs.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A single site's server on [`DATABASE`] that has `plugins`.
async fn server(plugins: &[&str]) -> TestApp {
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
        config.themes_dirs = vec![common::project_root().join("themes")];
        config.database_max_connections = 8;
    })
    .await;
    // Loaded at boot; nothing a test here requests reads it afterwards.
    dir.close().expect("remove the plugins directory");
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
fn site() -> &'static TestApp {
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
fn on_site<F: std::future::Future<Output = ()>>(test: F) {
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
async fn store(menu: &str, overrides: Option<Value>) {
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

async fn settings(menu: &str) -> Value {
    sqlx::query_scalar("SELECT settings FROM menu WHERE tenant_id = $1 AND name = $2")
        .bind(DEFAULT_TENANT_ID)
        .bind(menu)
        .fetch_one(&app().db)
        .await
        .expect("the menu's settings")
}

fn visitor() -> Browser {
    Browser::anonymous("localhost")
}

/// Somebody signed in who holds `permissions`.
async fn member(permissions: &[&str]) -> (Uuid, Browser) {
    let (id, cookies) = common::user_holding(app(), "bg15vo", permissions).await;
    let mut browser = Browser::anonymous("localhost");
    browser.cookies = cookies;
    (id, browser)
}

/// Somebody who may edit the menus.
async fn editor() -> (Uuid, Browser) {
    member(&["administer menus", "access administration pages"]).await
}

async fn administrator() -> Browser {
    let name = format!("admin-{}", suffix());
    app()
        .create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    Browser::sign_in("localhost", &name).await
}

/// The navigation an administrator's page context carries, as a theme reads it.
async fn menus_of_a_theme() -> trovato_kernel::menu::SiteMenus {
    let viewer = trovato_kernel::tap::UserContext::administrator(Uuid::now_v7(), Vec::new());
    trovato_kernel::menu::navigation::site_menus(&app().state, &viewer, "en", "/").await
}

/// What the select `name` of a form has chosen.
fn chosen(form: &str, name: &str) -> Option<String> {
    let at = form.find(&format!("name=\"{name}\""))?;
    let select = &form[at..at + form[at..].find("</select>")?];
    let before = &select[..select.find("\" selected")?];
    Some(before[before.rfind('"')? + 1..].to_string())
}

/// The links of the list of class `list`, in order, with how deep each is.
fn drawn_in(html: &str, list: &str) -> Vec<(usize, String, String)> {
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

fn plain(links: &[(usize, String, String)]) -> Vec<(usize, &str, &str)> {
    links
        .iter()
        .map(|(depth, href, title)| (*depth, href.as_str(), title.as_str()))
        .collect()
}

/// The main navigation in the header of the front page, as `who` sees it.
async fn header(who: &Browser) -> Vec<(usize, String, String)> {
    drawn_in(&who.page("/").await, "site-nav__menu")
}

/// The entries of `test_menu_entries` in the account links of the header, as `who` sees them.
async fn account(who: &Browser) -> Vec<(usize, String, String)> {
    drawn_in(&who.page("/").await, "site-nav__account")
        .into_iter()
        .filter(|(_, href, _)| href.contains("test-menu-entries"))
        .collect()
}

fn screen(menu: &str, path: &str) -> String {
    format!("{MENUS}/{menu}/override?path={}", urlencoding::encode(path))
}

/// Say `fields` of the entry at `path` on its form.
async fn say(who: &Browser, menu: &str, path: &str, fields: &[(&str, &str)]) -> Answer {
    who.submit(&screen(menu, path), FORM, fields).await
}

/// The row of the entry at `path` on its menu's page, as text.
fn row(html: &str, path: &str) -> Option<String> {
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

// ---------------------------------------------------------------------------
// What is drawn
// ---------------------------------------------------------------------------

/// Without an override the entries are drawn as the plugins say, for a visitor, a member
/// and the administrator. This is what every site has when it is upgraded.
#[test]
fn without_an_override_the_entries_are_as_the_plugins_say() {
    on_site(async {
        let visitor = visitor();
        assert_eq!(
            plain(&header(&visitor).await),
            [
                (0, "/", "Home"),
                (0, "/blog", "Blog"),
                (0, LAST, "Test main last")
            ]
        );
        assert!(account(&visitor).await.is_empty());

        let (id, holder) = member(&[PERM_PAGE, PERM_EXTRA]).await;
        assert_eq!(
            plain(&header(&holder).await),
            [
                (0, "/", "Home"),
                (0, "/blog", "Blog"),
                (0, PAGE, "Test main page"),
                (1, UNDER, "Test main under"),
                (0, LAST, "Test main last"),
            ]
        );
        let mine = MINE.replace("{uid}", &id.to_string());
        assert_eq!(
            plain(&account(&holder).await),
            [(0, EXTRA, "Test menu extra"), (0, &mine, "Test menu mine")]
        );

        let administrator = administrator().await;
        assert_eq!(
            plain(&header(&administrator).await),
            plain(&header(&holder).await)
        );
        let theirs = account(&administrator).await;
        let theirs: Vec<&str> = theirs.iter().map(|link| link.2.as_str()).collect();
        assert_eq!(
            theirs,
            ["Test menu extra", "Test menu mine", "Test menu under"]
        );

        // What a theme reads by the path of the parent.
        let menus = menus_of_a_theme().await;
        let parents: Vec<&str> = menus
            .menus_by_parent
            .keys()
            .map(String::as_str)
            .filter(|parent| !parent.starts_with("/admin"))
            .collect();
        assert_eq!(parents, [ACCOUNT_ENTRY, PAGE, "/user"]);
        let under = |parent: &str| -> Vec<&str> {
            let under = menus.menus_by_parent[parent].iter();
            under.map(|link| link.title.as_str()).collect()
        };
        assert_eq!(under(PAGE), ["Test main under"]);
        assert_eq!(under(ACCOUNT_ENTRY), ["Test menu under"]);
        assert_eq!(
            under("/user"),
            ["Test menu extra", "Test menu mine", "Test main account"]
        );
    });
}

/// A theme that looks up the entries under a path finds the path, whatever was moved away.
#[test]
fn a_theme_finds_every_parent_the_plugins_name() {
    on_site(async {
        let parents = async || -> Vec<String> {
            let menus = menus_of_a_theme().await;
            menus.menus_by_parent.into_keys().collect()
        };
        let before = parents().await;
        call_here(
            SET,
            json!({ "menu_name": "main", "path": UNDER, "parent": "" }),
        )
        .await
        .expect("move the only entry under the page");
        assert_eq!(parents().await, before);
        assert!(menus_of_a_theme().await.menus_by_parent[PAGE].is_empty());
    });
}

/// Settings that are no map of overrides say nothing, and above all they are no link: a
/// `main` menu with a link would be drawn instead of the entries.
#[test]
fn settings_that_are_no_overrides_take_no_entry_away() {
    on_site(async {
        let expected = header(&visitor()).await;
        assert_eq!(expected.len(), 3);
        for settings in [
            json!(["overrides"]),
            json!("overrides"),
            json!({ "overrides": null }),
            json!({ "overrides": ["/blog"] }),
            json!({ "overrides": "/blog" }),
        ] {
            sqlx::query("UPDATE menu SET settings = $2 WHERE tenant_id = $1 AND name = 'main'")
                .bind(DEFAULT_TENANT_ID)
                .bind(&settings)
                .execute(&app().db)
                .await
                .expect("store the settings");
            trovato_kernel::menu::invalidate_config_menus();
            assert_eq!(header(&visitor()).await, expected, "{settings}");
            let menus = menus_of_a_theme().await;
            assert!(!menus.main_menu_owned, "{settings}");
            // An override can be set all the same.
            call_here(
                SET,
                json!({ "menu_name": "main", "path": "/blog", "title": "News" }),
            )
            .await
            .expect("set an override");
            assert_eq!(header(&visitor()).await[1].2, "News", "{settings}");
        }
    });
}

/// An editor renames, moves and hides entries of the main navigation with plain posts,
/// and every page shows it at once.
#[test]
fn an_entry_of_the_main_navigation_is_renamed_moved_and_hidden() {
    on_site(async {
        let (_, editor) = editor().await;
        let (_, holder) = member(&[PERM_PAGE]).await;

        let answer = say(
            &editor,
            "main",
            "/blog",
            &[("title", " News "), ("weight", "20")],
        )
        .await;
        saved(&answer);
        assert_eq!(
            settings("main").await,
            json!({ "overrides": { "/blog": { "title": "News", "weight": 20 } } })
        );
        assert_eq!(
            plain(&header(&holder).await),
            [
                (0, "/", "Home"),
                (0, PAGE, "Test main page"),
                (1, UNDER, "Test main under"),
                (0, LAST, "Test main last"),
                (0, "/blog", "News"),
            ]
        );

        // Under another entry, and the one that was under an entry to the top.
        saved(
            &say(
                &editor,
                "main",
                "/blog",
                &[("title", "News"), ("parent", LAST)],
            )
            .await,
        );
        saved(
            &say(
                &editor,
                "main",
                UNDER,
                &[("parent", "top"), ("weight", "-20")],
            )
            .await,
        );
        assert_eq!(
            plain(&header(&holder).await),
            [
                (0, UNDER, "Test main under"),
                (0, "/", "Home"),
                (0, PAGE, "Test main page"),
                (0, LAST, "Test main last"),
                (1, "/blog", "News"),
            ]
        );

        // Hidden, it takes what is under it along.
        saved(&say(&editor, "main", LAST, &[("shown", "no")]).await);
        assert_eq!(
            plain(&header(&holder).await),
            [
                (0, UNDER, "Test main under"),
                (0, "/", "Home"),
                (0, PAGE, "Test main page"),
            ]
        );
    });
}

/// The entries under `/user` are the account menu's: they move and hide the same way, and
/// the top of that menu is the account links.
#[test]
fn an_entry_of_the_account_links_is_renamed_moved_and_hidden() {
    on_site(async {
        let (_, editor) = editor().await;
        let (id, holder) = member(&[PERM_EXTRA]).await;
        let mine = MINE.replace("{uid}", &id.to_string());

        saved(
            &say(
                &editor,
                "account",
                EXTRA,
                &[("title", "More"), ("weight", "9")],
            )
            .await,
        );
        assert_eq!(
            plain(&account(&holder).await),
            [(0, mine.as_str(), "Test menu mine"), (0, EXTRA, "More")]
        );
        saved(&say(&editor, "account", EXTRA, &[("parent", MINE)]).await);
        assert_eq!(
            plain(&account(&holder).await),
            [
                (0, mine.as_str(), "Test menu mine"),
                (1, EXTRA, "Test menu extra")
            ]
        );
        saved(&say(&editor, "account", EXTRA, &[("parent", "top")]).await);
        assert_eq!(account(&holder).await.len(), 2);
        assert!(account(&holder).await.iter().all(|(depth, ..)| *depth == 0));
        saved(&say(&editor, "account", MINE, &[("shown", "no")]).await);
        assert_eq!(
            plain(&account(&holder).await),
            [(0, EXTRA, "Test menu extra")]
        );
    });
}

/// The tile that shows the main menu as the navigation bar draws the same entries, on a site
/// without links.
#[test]
fn the_tile_of_the_main_menu_draws_the_overrides() {
    on_site(async {
        Tile::create(
            &app().db,
            CreateTile {
                machine_name: format!("bg15vo_{}", suffix()),
                label: "Main menu".to_string(),
                region: Some("navigation".to_string()),
                tile_type: Some("menu".to_string()),
                config: Some(json!({ "menu_name": "main", "display": "main_nav" })),
                visibility: Some(json!({})),
                weight: Some(0),
                status: Some(1),
                plugin: None,
                stage_id: Some(LIVE_STAGE_ID),
            },
        )
        .await
        .expect("place the tile");
        call_here(
            SET,
            json!({ "menu_name": "main", "path": "/blog", "title": "News", "weight": 8 }),
        )
        .await
        .expect("rename the entry");
        let html = visitor().page("/").await;
        let at = html.find("id=\"tile-bg15vo_").expect("the tile");
        let tile = &html[at..];
        let links: Vec<usize> = [">Test main last<", ">News<"]
            .iter()
            .map(|title| {
                tile.find(title)
                    .unwrap_or_else(|| panic!("no {title}: {tile}"))
            })
            .collect();
        assert!(links[0] < links[1], "{tile}");
        assert!(!tile.contains(">Blog<"), "{tile}");
    });
}

/// Call a tool as an editor of the menus.
async fn call_here(name: &str, input: Value) -> Result<Value, trovato_kernel::tools::ToolError> {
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

/// What is left blank is as the plugin says, and an override that says nothing is none.
#[test]
fn a_blank_field_is_as_the_plugin_says() {
    on_site(async {
        let (_, editor) = editor().await;
        saved(&say(&editor, "main", "/blog", &[("weight", "7")]).await);
        assert_eq!(
            settings("main").await["overrides"],
            json!({ "/blog": { "weight": 7 } })
        );
        assert_eq!(
            plain(&header(&visitor()).await),
            [
                (0, "/", "Home"),
                (0, LAST, "Test main last"),
                (0, "/blog", "Blog")
            ]
        );
        let form = editor.page(&screen("main", "/blog")).await;
        let form = form_in(&form, FORM).unwrap();
        assert_eq!(common::input_value_in(form, "weight").as_deref(), Some("7"));
        assert_eq!(
            common::input_value_in(form, "title").unwrap_or_default(),
            ""
        );
        assert!(form.contains("As the plugin says (Top level)"), "{form}");

        saved(
            &say(
                &editor,
                "main",
                "/blog",
                &[("title", "  "), ("weight", " ")],
            )
            .await,
        );
        assert_eq!(settings("main").await, json!({}));
        assert_eq!(header(&visitor()).await[1].1, "/blog");
    });
}

/// Entries of one weight are drawn in the order the plugins registered them, whichever
/// of them an override gives that weight.
#[test]
fn entries_of_one_weight_keep_one_order() {
    on_site(async {
        let (_, holder) = member(&[PERM_PAGE]).await;
        for path in ["/", PAGE, UNDER, LAST] {
            call_here(
                SET,
                json!({ "menu_name": "main", "path": path, "weight": 0, "parent": "" }),
            )
            .await
            .expect("one weight for all");
        }
        // By plugin name, then as the plugin lists them; the kernel's own comes last.
        let order: Vec<String> = header(&holder).await.into_iter().map(|l| l.1).collect();
        assert_eq!(order, [PAGE, UNDER, LAST, "/blog", "/"]);
    });
}

// ---------------------------------------------------------------------------
// What an override does not do
// ---------------------------------------------------------------------------

/// Hiding an entry closes no page, and renaming or moving one opens none.
#[test]
fn an_override_neither_opens_nor_closes_the_page() {
    on_site(async {
        let (_, holder) = member(&[PERM_PAGE]).await;
        let (_, other) = member(&[]).await;
        let answers = async || {
            [
                holder.get(PAGE).await.status,
                other.get(PAGE).await.status,
                visitor().get(LAST).await.status,
            ]
        };
        let as_the_plugin_says = [StatusCode::OK, StatusCode::FORBIDDEN, StatusCode::OK];
        assert_eq!(answers().await, as_the_plugin_says);

        for (path, fields) in [
            (PAGE, json!({ "title": "Renamed", "weight": -20 })),
            (LAST, json!({ "shown": false })),
        ] {
            let mut input = fields;
            input["menu_name"] = json!("main");
            input["path"] = json!(path);
            call_here(SET, input).await.expect("set an override");
        }
        assert_eq!(answers().await, as_the_plugin_says);
        assert_eq!(header(&holder).await[0].2, "Renamed");
        let seen = header(&other).await;
        assert!(seen.iter().all(|(_, href, _)| href != PAGE), "{seen:?}");

        // An entry under one a person may not see is not drawn for them.
        call_here(
            SET,
            json!({ "menu_name": "main", "path": "/blog", "parent": PAGE }),
        )
        .await
        .expect("move the blog");
        assert!(header(&holder).await.iter().any(|l| l.1 == "/blog"));
        assert!(!header(&other).await.iter().any(|l| l.1 == "/blog"));

        call_here(
            SET,
            json!({ "menu_name": "main", "path": PAGE, "shown": false }),
        )
        .await
        .expect("hide the page's entry");
        assert_eq!(answers().await, as_the_plugin_says);
    });
}

/// A typed title is text wherever it is drawn.
#[test]
fn a_title_is_text() {
    on_site(async {
        const TITLE: &str = "<b>Loud</b> & \"quoted\"";
        let (_, editor) = editor().await;
        saved(&say(&editor, "main", "/blog", &[("title", TITLE)]).await);
        for html in [
            visitor().page("/").await,
            editor.page(&format!("{MENUS}/main")).await,
            editor.page(&screen("main", "/blog")).await,
        ] {
            assert!(!html.contains("<b>Loud"), "{html}");
            assert!(html.contains("&lt;b&gt;Loud"), "{html}");
        }
        let error = say(&editor, "main", "/blog", &[("title", &"x".repeat(256))]).await;
        assert_eq!(error.status, StatusCode::OK);
        assert!(
            error_at(&error.body, "title").is_some_and(|e| e.contains("at most 255")),
            "{}",
            error.body
        );
    });
}

/// The form takes a post with a token only, from who may edit the menus only.
#[test]
fn only_an_editor_of_the_menus_sets_one() {
    on_site(async {
        let (_, editor) = editor().await;
        let (_, other) = member(&["administer content", "access administration pages"]).await;
        let at = screen("main", "/blog");
        assert_eq!(other.get(&at).await.status, StatusCode::FORBIDDEN);
        let page = editor.page(&at).await;
        let mut fields = hidden(&page, FORM);
        fields.push(("title".to_string(), "Mine".to_string()));
        assert_eq!(other.post(&at, &fields).await.status, StatusCode::FORBIDDEN);
        let bare = [("title".to_string(), "Mine".to_string())];
        assert_ne!(editor.post(&at, &bare).await.status, StatusCode::SEE_OTHER);
        assert_ne!(visitor().post(&at, &fields).await.status, StatusCode::OK);
        assert_eq!(settings("main").await, json!({}));
    });
}

// ---------------------------------------------------------------------------
// The screens and the tools
// ---------------------------------------------------------------------------

/// The menu's page lists its entries with what each says and what its plugin says, and
/// the way to change it.
#[test]
fn the_menus_page_lists_the_entries_of_plugins() {
    on_site(async {
        let (_, editor) = editor().await;
        saved(
            &say(
                &editor,
                "main",
                "/blog",
                &[("title", "News"), ("parent", LAST)],
            )
            .await,
        );
        saved(&say(&editor, "main", LAST, &[("shown", "no")]).await);
        let html = editor.page(&format!("{MENUS}/main")).await;
        let blog = row(&html, "/blog").expect("the blog's row");
        for said in [
            "News",
            "The plugin says: Blog",
            "Test main last",
            "The plugin says: Top level",
            "Hidden with the entry above it",
            "trovato_blog",
            "Override",
        ] {
            assert!(blog.contains(said), "{said}: {blog}");
        }
        assert!(
            html.contains(&format!("href=\"{}\"", screen("main", "/blog")))
                || html.contains(&format!("href=\"{MENUS}/main/override?path=/blog\"")),
            "{html}"
        );
        let last = row(&html, LAST).expect("the last entry's row");
        assert!(last.contains("Hidden") && !last.contains("above"), "{last}");
        let home = row(&html, "/").expect("home's row");
        assert!(
            home.contains("Shown") && !home.contains("The plugin says"),
            "{home}"
        );
        // Neither another menu's entries nor what its plugin keeps out of menus.
        for elsewhere in [EXTRA, APART, "/blog/:slug"] {
            assert_eq!(row(&html, elsewhere), None);
        }
        let account = editor.page(&format!("{MENUS}/account")).await;
        assert!(row(&account, EXTRA).is_some() && row(&account, "/blog").is_none());
        assert_eq!(row(&account, "/test-menu-entries/{slug}"), None);
        let footer = editor.page(&format!("{MENUS}/footer")).await;
        assert!(!footer.contains("id=\"plugin-entries\""), "{footer}");

        // The list of all menus leads to them.
        let index = editor.page(MENUS).await;
        assert!(
            index.contains("To rename, move or hide one, open its menu"),
            "{index}"
        );

        // A main menu with links of its own draws those, which the page says.
        const LINKS_INSTEAD: &str = "Visitors see the links above and not these entries";
        assert!(!html.contains(LINKS_INSTEAD));
        call_here(
            "menu_link_create",
            json!({ "menu_name": "main", "title": "About", "path": "/about" }),
        )
        .await
        .expect("a link");
        let html = editor.page(&format!("{MENUS}/main")).await;
        assert!(html.contains(LINKS_INSTEAD), "{html}");
        assert!(row(&html, "/blog").is_some());
    });
}

/// A move between two entries of one title is a move, and the page says so.
#[test]
fn a_move_between_entries_of_one_title_is_listed() {
    on_site(async {
        let (_, editor) = editor().await;
        for (path, says) in [
            (LAST, json!({ "title": "Test main page" })),
            (UNDER, json!({ "parent": LAST })),
        ] {
            let mut input = says;
            input["menu_name"] = json!("main");
            input["path"] = json!(path);
            call_here(SET, input).await.expect("set an override");
        }
        let html = editor.page(&format!("{MENUS}/main")).await;
        let under = row(&html, UNDER).expect("the entry's row");
        let both = format!("Test main page ({LAST}) The plugin says: Test main page ({PAGE})");
        assert!(under.contains(&both), "{under}");
        let last = row(&html, PAGE).expect("the page's row");
        assert!(!last.contains("The plugin says"), "{last}");
    });
}

/// The form and the tool store the same, and each takes an override away.
#[test]
fn the_form_and_the_tool_store_the_same() {
    on_site(async {
        let (_, editor) = editor().await;
        let fields = [
            ("title", "News"),
            ("parent", LAST),
            ("weight", "-3"),
            ("shown", "no"),
        ];
        saved(&say(&editor, "main", "/blog", &fields).await);
        let by_form = settings("main").await;
        let form = editor.page(&screen("main", "/blog")).await;
        let mut reset = hidden(&form, FORM);
        reset.extend(fields.map(|(name, value)| (name.to_string(), value.to_string())));
        reset.push(("reset".to_string(), "1".to_string()));
        saved(&editor.post(&screen("main", "/blog"), &reset).await);
        assert_eq!(settings("main").await, json!({}));

        let whole = json!({ "menu_name": "main", "path": "/blog", "title": "News",
                            "parent": LAST, "weight": -3, "shown": false });
        call_here(SET, whole).await.expect("by the tool");
        assert_eq!(settings("main").await, by_form);

        let read = call_here("menu_get", json!({ "name": "main" }))
            .await
            .unwrap();
        let entries = read["entries"].as_array().unwrap();
        let blog = entries.iter().find(|e| e["path"] == "/blog").unwrap();
        assert_eq!(
            *blog,
            json!({ "path": "/blog", "plugin": "trovato_blog", "title": "News", "parent": LAST,
                    "weight": -3, "shown": false,
                    "override": { "title": "News", "weight": -3, "parent": LAST, "shown": false } })
        );
        assert_eq!(read["unused_overrides"], json!([]));

        // It states the whole override, so a field left out is the plugin's again.
        call_here(
            SET,
            json!({ "menu_name": "main", "path": "/blog", "title": "News" }),
        )
        .await
        .unwrap();
        assert_eq!(
            settings("main").await["overrides"]["/blog"],
            json!({ "title": "News" })
        );
        call_here(SET, json!({ "menu_name": "main", "path": "/blog" }))
            .await
            .expect("none at all takes it away");
        assert_eq!(settings("main").await, json!({}));
    });
}

/// Only an entry of the menu can be overridden, and one its plugin keeps out of menus is
/// not put there.
#[test]
fn what_is_no_entry_of_the_menu_is_refused() {
    on_site(async {
        let (_, editor) = editor().await;
        for (menu, path) in [
            ("main", "/nowhere"),
            ("main", EXTRA),
            ("main", "/blog/:slug"),
            ("main", APART),
            ("account", "/blog"),
            ("footer", "/blog"),
            ("no_such_menu", "/blog"),
        ] {
            let input = json!({ "menu_name": menu, "path": path, "title": "Mine" });
            assert!(call_here(SET, input).await.is_err(), "{menu} {path}");
            let answer = editor.get(&screen(menu, path)).await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{menu} {path}");
        }
        let form = format!("{MENUS}/main/override");
        assert_eq!(editor.get(&form).await.status, StatusCode::NOT_FOUND);

        let why = call_here(
            SET,
            json!({ "menu_name": "main", "path": APART, "shown": true }),
        )
        .await
        .expect_err("the plugin keeps it out of menus")
        .to_string();
        assert!(why.contains("keeps this entry out of menus"), "{why}");
        assert_eq!(settings("main").await, json!({}));
    });
}

/// To take away the override of an entry the menu does not have, and has none of, is refused:
/// the path was mistyped. Where the entry is there and nothing was said of it, all is as
/// asked, and nothing is written for it.
#[test]
fn taking_away_what_is_not_there() {
    use trovato_kernel::cache::generation::{self, CacheKind};
    on_site(async {
        call_here(
            SET,
            json!({ "menu_name": "main", "path": "/blog", "title": "News" }),
        )
        .await
        .expect("an override");
        for (menu, path) in [
            ("main", "/blogs"),
            ("main", "/blog/"),
            ("main", EXTRA),
            ("main", APART),
            ("account", "/blog"),
            ("footer", "/blog"),
        ] {
            let why = call_here(SET, json!({ "menu_name": menu, "path": path }))
                .await
                .expect_err(path)
                .to_string();
            assert!(!why.contains("keeps this entry"), "{menu} {path}: {why}");
        }

        let records = async || -> i64 {
            sqlx::query_scalar(
                "SELECT count(*) FROM audit_log WHERE entity_type = 'menu' AND entity_id = 'main'",
            )
            .fetch_one(&app().db)
            .await
            .expect("count the records")
        };
        let clears = async || {
            assert!(generation::settled(std::time::Duration::from_secs(10)).await);
            generation::current(app().state.redis(), CacheKind::Menus).await
        };
        // Another program's write may clear the same Redis's menus in one of these.
        let mut quiet = false;
        for _ in 0..20 {
            let before = (records().await, clears().await);
            let answer = call_here(SET, json!({ "menu_name": "main", "path": LAST }))
                .await
                .expect("all is as the plugin says");
            assert_eq!(answer, json!({ "path": LAST }));
            assert_eq!(records().await, before.0, "no record of no change");
            if clears().await == before.1 {
                quiet = true;
                break;
            }
        }
        assert!(quiet, "every call cleared the menus");

        // Taking away what is there is recorded.
        let before = records().await;
        call_here(SET, json!({ "menu_name": "main", "path": "/blog" }))
            .await
            .expect("take it away");
        assert_eq!(records().await, before + 1);
        assert_eq!(settings("main").await, json!({}));
    });
}

/// No database text holds a NUL, so a title with one is refused at its field, and a file with
/// one before anything of it is stored.
#[test]
fn a_title_with_a_nul_is_refused() {
    on_site(async {
        let (_, editor) = editor().await;
        let answer = say(&editor, "main", "/blog", &[("title", "a\0b")]).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert!(error_at(&answer.body, "title").is_some(), "{}", answer.body);
        for input in [json!({ "title": "a\0b" }), json!({ "parent": "/a\0b" })] {
            let mut input = input;
            input["menu_name"] = json!("main");
            input["path"] = json!("/blog");
            let why = call_here(SET, input).await.expect_err("a NUL");
            assert!(
                !matches!(why, trovato_kernel::tools::ToolError::Internal),
                "{why:?}"
            );
        }
        for overrides in [
            r#"{"/blog": {"title": "a\0b"}}"#,
            r#"{"/blog": {"parent": "/a\0b"}}"#,
            r#"{"/a\0b": {"title": "a"}}"#,
        ] {
            let file = format!("name: main\nlabel: Changed\nsettings:\n  overrides: {overrides}\n");
            let why = match import(&file).await {
                Err(why) => format!("{why:#}"),
                Ok(done) => format!("{done:?}"),
            };
            assert!(why.contains("menu.main"), "{overrides}: {why}");
            assert!(why.contains("overrides: "), "{overrides}: {why}");
        }
        assert_eq!(settings("main").await, json!({}));
    });
}

// ---------------------------------------------------------------------------
// Where an entry may be
// ---------------------------------------------------------------------------

/// An entry cannot be under itself, under one of its own, or deeper than the menu goes.
/// The refusal is at the field, with everything typed kept.
#[test]
fn a_place_that_cannot_be_is_refused_at_the_field() {
    on_site(async {
        let (_, editor) = editor().await;
        let parents = async |path: &str| {
            let html = editor.page(&screen("main", path)).await;
            let at = html.find("name=\"parent\"").expect("the select");
            html[at..at + html[at..].find("</select>").unwrap()].to_string()
        };
        // The form does not offer what the save refuses.
        let offered = parents(PAGE).await;
        for (path, is) in [(PAGE, false), (UNDER, false), (LAST, true), (EXTRA, false)] {
            assert_eq!(offered.contains(&format!("value=\"{path}\"")), is, "{path}");
        }
        for (parent, why) in [
            (PAGE, LOOP),
            (UNDER, LOOP),
            (EXTRA, "Choose an entry of this menu."),
            ("/nowhere", "Choose an entry of this menu."),
        ] {
            let fields = [("title", "Kept title"), ("parent", parent), ("weight", "4")];
            let answer = say(&editor, "main", PAGE, &fields).await;
            assert_eq!(answer.status, StatusCode::OK, "{parent}");
            let error = error_at(&answer.body, "parent").unwrap_or_default();
            assert!(error.contains(why), "{parent}: {}", answer.body);
            let form = form_in(&answer.body, FORM).unwrap();
            for (name, value) in [("title", "Kept title"), ("weight", "4")] {
                assert_eq!(common::input_value_in(form, name).as_deref(), Some(value));
            }
            // So is the place, though the form does not offer it: saved again as it stands,
            // it is refused again, and not stored as something else.
            assert_eq!(chosen(form, "parent").as_deref(), Some(parent));
            let mut again = hidden(&answer.body, FORM);
            for name in ["title", "weight"] {
                let value = common::input_value_in(form, name).unwrap();
                again.push((name.to_string(), value));
            }
            again.push(("parent".to_string(), chosen(form, "parent").unwrap()));
            let answer = editor.post(&screen("main", PAGE), &again).await;
            assert!(error_at(&answer.body, "parent").is_some(), "{parent}");
            assert_eq!(settings("main").await, json!({}), "{parent}");
        }
        let answer = say(&editor, "main", PAGE, &[("weight", "heavy")]).await;
        assert!(
            error_at(&answer.body, "weight").is_some_and(|e| e.contains("whole number")),
            "{}",
            answer.body
        );
        assert_eq!(settings("main").await, json!({}));

        // Deeper than the menu's levels: the entry brings the one under it.
        sqlx::query("UPDATE menu SET max_depth = 2 WHERE tenant_id = $1 AND name = 'main'")
            .bind(DEFAULT_TENANT_ID)
            .execute(&app().db)
            .await
            .unwrap();
        let answer = say(&editor, "main", PAGE, &[("parent", LAST)]).await;
        let error = error_at(&answer.body, "parent").unwrap_or_default();
        assert!(error.contains('2'), "{}", answer.body);
        assert!(
            answer.body.contains(&format!("{MENUS}/main/edit")),
            "the way to the menu's levels: {}",
            answer.body
        );
        // Alone it fits.
        saved(&say(&editor, "main", "/blog", &[("parent", LAST)]).await);
    });
}

/// Two entries moved under each other at once: one of the two is refused.
#[test]
fn two_moves_at_once_make_no_loop() {
    on_site(async {
        for _ in 0..8 {
            store("main", None).await;
            let under = |path: &'static str, parent: &'static str| {
                call_here(
                    SET,
                    json!({ "menu_name": "main", "path": path, "parent": parent }),
                )
            };
            let (a, b) = tokio::join!(under("/blog", LAST), under(LAST, "/blog"));
            assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
            assert_eq!(header(&visitor()).await.len(), 3);
        }
    });
}

/// An entry that is where the plugin put it again cannot end up under one of its own.
#[test]
fn back_to_the_plugins_place_is_no_loop_either() {
    on_site(async {
        let set = |path: &'static str, parent: Option<&'static str>| {
            call_here(
                SET,
                json!({ "menu_name": "main", "path": path, "parent": parent }),
            )
        };
        set(UNDER, Some("")).await.expect("to the top");
        set(PAGE, Some(UNDER)).await.expect("the other way round");
        let why = set(UNDER, None).await.expect_err("a loop").to_string();
        assert!(why.contains(LOOP), "{why}");
        set(PAGE, None).await.expect("this one first");
        set(UNDER, None).await.expect("then that one");
        assert_eq!(settings("main").await, json!({}));
    });
}

/// A loop a file or a statement stored loses no entry: each is where its plugin put it
/// until one of them can be moved.
#[test]
fn a_loop_that_was_stored_loses_no_entry() {
    on_site(async {
        store(
            "main",
            Some(json!({
                "/blog": { "parent": LAST, "title": "News" },
                LAST: { "parent": "/blog" },
                "/": { "parent": "/gone" },
                PAGE: { "parent": EXTRA, "weight": "heavy" },
            })),
        )
        .await;
        let (_, holder) = member(&[PERM_PAGE]).await;
        // The first by its path counts.
        assert_eq!(
            plain(&header(&holder).await),
            [
                (0, "/", "Home"),
                (0, PAGE, "Test main page"),
                (1, UNDER, "Test main under"),
                (0, LAST, "Test main last"),
                (1, "/blog", "News"),
            ]
        );
        let (_, editor) = editor().await;
        let html = editor.page(&format!("{MENUS}/main")).await;
        for path in ["/", "/blog", LAST, PAGE, UNDER] {
            assert!(row(&html, path).is_some(), "{path}");
        }
    });
}

// ---------------------------------------------------------------------------
// What an override outlives
// ---------------------------------------------------------------------------

/// An override is there after a restart. While its plugin is gone it is kept and listed as
/// unused, where it can be taken away, and when the plugin is back it counts.
#[test]
fn an_override_outlives_a_restart_and_its_plugin() {
    on_site(async {
        let (_, editor) = editor().await;
        let on = |server: &'static TestApp, who: &Browser| Browser {
            host: who.host.clone(),
            cookies: who.cookies.clone(),
            on: server,
        };
        saved(&say(&editor, "main", LAST, &[("title", "Still here")]).await);
        saved(&say(&editor, "main", "/blog", &[("parent", LAST)]).await);

        let restarted: &'static TestApp = Box::leak(Box::new(server(&PLUGINS).await));
        trovato_kernel::menu::clear_local_config_menus();
        let expected = [
            (0, "/", "Home"),
            (0, LAST, "Still here"),
            (1, "/blog", "Blog"),
        ];
        assert_eq!(plain(&header(&on(restarted, &visitor())).await), expected);

        let without: &'static TestApp = Box::leak(Box::new(server(&["trovato_blog"]).await));
        assert_eq!(
            plain(&header(&on(without, &visitor())).await),
            [(0, "/", "Home"), (0, "/blog", "Blog")],
            "the blog is where its plugin has it"
        );
        let there = on(without, &editor);
        let html = there.page(&format!("{MENUS}/main")).await;
        assert!(html.contains("Overrides that are not used"), "{html}");
        let gone = row(&html, LAST).expect("the unused override");
        assert!(
            gone.contains("Still here") && gone.contains("Remove"),
            "{gone}"
        );
        // Saving another entry keeps it, and what that one says of a place that is gone.
        let form = there.page(&screen("main", "/blog")).await;
        assert!(
            form.contains(&format!("value=\"{LAST}\" selected")),
            "{form}"
        );
        saved(
            &say(
                &there,
                "main",
                "/blog",
                &[("parent", LAST), ("title", "News")],
            )
            .await,
        );
        let kept = settings("main").await;
        assert_eq!(
            kept["overrides"],
            json!({ LAST: { "title": "Still here" }, "/blog": { "title": "News", "parent": LAST } })
        );

        assert_eq!(
            plain(&header(&visitor()).await),
            [
                (0, "/", "Home"),
                (0, LAST, "Still here"),
                (1, "/blog", "News")
            ],
            "it counts where the plugin is"
        );

        // Its form there says what is stored and takes it away.
        let form = there.page(&screen("main", LAST)).await;
        assert!(form.contains("Still here"), "{form}");
        let mut remove = hidden(&form, FORM);
        remove.push(("reset".to_string(), "1".to_string()));
        saved(&there.post(&screen("main", LAST), &remove).await);
        assert_eq!(
            settings("main").await["overrides"],
            json!({ "/blog": { "title": "News", "parent": LAST } })
        );
    });
}

/// Every other write of a menu keeps its overrides, and two of them at once both stay.
#[test]
fn other_writes_keep_the_overrides() {
    on_site(async {
        let (_, editor) = editor().await;
        sqlx::query(
            "UPDATE menu SET settings = '{\"other\": 1}' WHERE tenant_id = $1 AND name = 'main'",
        )
        .bind(DEFAULT_TENANT_ID)
        .execute(&app().db)
        .await
        .unwrap();
        let set = |path: &'static str| {
            call_here(
                SET,
                json!({ "menu_name": "main", "path": path, "title": "Mine" }),
            )
        };
        let (a, b) = tokio::join!(set("/blog"), set(LAST));
        a.expect("the one");
        b.expect("and the other");
        let all = json!({ "other": 1,
            "overrides": { "/blog": { "title": "Mine" }, LAST: { "title": "Mine" } } });
        assert_eq!(settings("main").await, all);

        let form = format!("{MENUS}/main/edit");
        let fields = [("label", "Main navigation"), ("max_depth", "9")];
        saved(&editor.submit(&form, "menu_form", &fields).await);
        call_here("menu_update", json!({ "name": "main", "description": "x" }))
            .await
            .unwrap();
        call_here(
            "menu_link_create",
            json!({ "menu_name": "main", "title": "About", "path": "/about" }),
        )
        .await
        .unwrap();
        assert_eq!(settings("main").await, all);
        call_here(SET, json!({ "menu_name": "main", "path": "/blog" }))
            .await
            .unwrap();
        assert_eq!(settings("main").await["other"], 1);
    });
}

// ---------------------------------------------------------------------------
// Config files
// ---------------------------------------------------------------------------

async fn export() -> String {
    let storage = DirectConfigStorage::new(app().db.clone());
    let dir = tempfile::tempdir().expect("a directory");
    config_yaml::export_config(&storage, &app().db, dir.path(), false)
        .await
        .expect("export the site");
    std::fs::read_to_string(dir.path().join("menu.main.yml")).expect("the menu's file")
}

async fn import(file: &str) -> anyhow::Result<ConfigOpResult> {
    let storage = DirectConfigStorage::new(app().db.clone());
    let dir = tempfile::tempdir().expect("a directory");
    std::fs::write(dir.path().join("menu.main.yml"), file).expect("write the file");
    config_yaml::import_config(&storage, &app().db, dir.path(), false).await
}

/// An export carries the overrides, and an import on another server brings them.
#[test]
fn an_override_travels_in_the_menus_file() {
    on_site(async {
        call_here(
            SET,
            json!({ "menu_name": "main", "path": "/blog", "title": "News", "parent": LAST }),
        )
        .await
        .unwrap();
        // One of a plugin this server does not have is kept.
        let mut stored = settings("main").await["overrides"].clone();
        stored["/elsewhere"] = json!({ "shown": false });
        store("main", Some(stored.clone())).await;
        let file = export().await;
        let drawn = header(&visitor()).await;
        assert_eq!(drawn[2].2, "News", "{drawn:?}");

        store("main", None).await;
        assert_eq!(header(&visitor()).await[1].2, "Blog");
        import(&file).await.expect("import the file");
        assert_eq!(settings("main").await["overrides"], stored);
        assert_eq!(header(&visitor()).await, drawn, "drawn at once");
        assert_eq!(export().await, file, "byte for byte");
        let (_, editor) = editor().await;
        let html = editor.page(&format!("{MENUS}/main")).await;
        assert!(html.contains("Overrides that are not used"), "{html}");
        assert!(row(&html, "/elsewhere").is_some_and(|row| row.contains("Remove")));
    });
}

/// A file is the whole of the menu's record, so one from before the overrides takes them
/// away. The import says how many.
#[test]
fn an_import_says_what_overrides_it_takes_away() {
    on_site(async {
        let said = json!({
            "/blog": { "title": "News" }, LAST: { "weight": 9 }, "/elsewhere": { "shown": false }
        });
        store("main", Some(said)).await;
        let told = async |overrides: &str| -> Vec<String> {
            let file = format!("name: main\nlabel: Main\nsettings: {{{overrides}}}\n");
            let done = import(&file).await.expect("import the file");
            let warnings = done.warnings.into_iter();
            warnings.filter(|said| said.contains("overrides")).collect()
        };
        // What it changes or brings is what the file is for.
        let same = "overrides: {/blog: {title: Posts}, /new: {weight: 1}, \
                    /elsewhere: {shown: false}, /test-main-entries/last: {weight: 9}}";
        assert_eq!(told(same).await, Vec::<String>::new());
        let fewer = told("overrides: {/blog: {title: News}}").await;
        assert_eq!(fewer.len(), 1, "{fewer:?}");
        assert!(
            fewer[0].contains("main") && fewer[0].contains('3'),
            "{fewer:?}"
        );
        let none = told("").await;
        assert!(none.len() == 1 && none[0].contains('1'), "{none:?}");
        assert_eq!(settings("main").await, json!({}));
        assert!(told("").await.is_empty());
    });
}

/// Moves that were each in order can store parents that lead round, when a plugin was off at
/// one of them. The site's own export is still imported as it is, and the import says so.
#[test]
fn a_sites_own_export_is_imported_when_its_parents_lead_round() {
    on_site(async {
        let (_, editor) = editor().await;
        saved(&say(&editor, "main", "/blog", &[("parent", LAST)]).await);
        saved(&say(&editor, "main", LAST, &[("parent", "/")]).await);
        let refused = say(&editor, "main", "/", &[("parent", "/blog")]).await;
        assert!(refused.body.contains(LOOP), "{}", refused.body);

        // Without the plugin of the one between them, nothing leads round.
        let without: &'static TestApp = Box::leak(Box::new(server(&["trovato_blog"]).await));
        let there = Browser {
            host: editor.host.clone(),
            cookies: editor.cookies.clone(),
            on: without,
        };
        saved(&say(&there, "main", "/", &[("parent", "/blog")]).await);

        // With it again they do. No entry is lost, and the export is taken back.
        trovato_kernel::menu::clear_local_config_menus();
        let drawn = header(&visitor()).await;
        assert_eq!(drawn.len(), 3, "{drawn:?}");
        let (stored, file) = (settings("main").await, export().await);
        store("main", None).await;
        let done = import(&file).await.expect("import the site's own export");
        let told: Vec<&String> = done
            .warnings
            .iter()
            .filter(|said| said.contains("lead round"))
            .collect();
        assert_eq!(told.len(), 1, "{:?}", done.warnings);
        assert!(told[0].contains("menu 'main'"), "{told:?}");
        assert_eq!(settings("main").await, stored);
        assert_eq!(header(&visitor()).await, drawn);
        assert_eq!(export().await, file, "byte for byte");
    });
}

/// A file whose overrides are not what this release reads is refused by its name, and
/// nothing of it is written.
#[test]
fn a_file_with_a_wrong_override_is_refused() {
    on_site(async {
        for (overrides, names) in [
            ("[]", "overrides"),
            ("{blog: {title: News}}", "blog"),
            ("{/blog: News}", "/blog"),
            ("{/blog: {titel: News}}", "titel"),
            ("{/blog: {title: ''}}", "title"),
            ("{/blog: {title: 3}}", "/blog"),
            ("{/blog: {weight: heavy}}", "/blog"),
            ("{/blog: {parent: news}}", "parent"),
            ("{/blog: {parent: /blog}}", "parent"),
            ("{/blog: {shown: maybe}}", "/blog"),
            ("{/blog: {parent: 3}}", "/blog"),
            ("{/blog: {title: \"a\\0b\"}}", "NUL"),
        ] {
            let file = format!("name: main\nlabel: Changed\nsettings:\n  overrides: {overrides}\n");
            let why = match import(&file).await {
                Err(why) => format!("{why:#}"),
                Ok(done) => format!("{done:?}"),
            };
            assert!(why.contains("menu.main"), "{overrides}: {why}");
            assert!(why.contains(names), "{overrides}: {why}");
            assert_eq!(settings("main").await, json!({}), "{overrides}");
        }
        for whole in ["[overrides]", "overrides", "3", "~"] {
            let file = format!("name: main\nlabel: Changed\nsettings: {whole}\n");
            let why = match import(&file).await {
                Err(why) => format!("{why:#}"),
                Ok(done) => format!("{done:?}"),
            };
            assert!(why.contains("menu.main"), "{whole}: {why}");
            assert!(why.contains("settings"), "{whole}: {why}");
            assert_eq!(settings("main").await, json!({}), "{whole}");
        }
    });
}
