#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Docs tiles: a `menu` tile shown as a docs tree, a pager or a page's
//! contents, drawn on a page the menu it names links to, in the region it is
//! placed in; and the anchors every item page's second and third level
//! headings get.
//!
//! Every test makes its own menu, under a name no other test uses (the docs
//! cards read `docs`, so theirs adds links to that one), its own pages and its
//! own tiles, and removes them. A docs tile draws nothing on a
//! page its menu does not link to, so the tiles never show on another test's
//! pages.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;
use trovato_kernel::content::field_limits::FieldLimits;
use trovato_kernel::group::{GroupContentType, GroupType, GroupVisibility};
use trovato_kernel::menu::docs::{CardLink, DocsCard, cards};
use trovato_kernel::menu::navigation::{invalidate_config_menus, site_menus};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::models::{
    CreateItem, CreateMenuLink, CreateUrlAlias, ItemType, MenuLink, UrlAlias,
};
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

const ITEM_TYPE: &str = "docs_tiles_test";
const TYPE_SEED_LOCK: i64 = 0x_B46B_0000_0001;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// An app with content translation and locale strings on: the Italian test
/// reads both, and a locale service exists only on a state built with its
/// plugin enabled.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let shared = common::shared_app().await;
                common::ensure_translation_table(shared);
                shared
                    .ensure_plugin_enabled("trovato_content_translation")
                    .await;
                common::ensure_plugin_tables(shared, "trovato_locale");
                shared.ensure_plugin_enabled("trovato_locale").await;
                let root = common::project_root();
                let app = TestApp::with_config(|config| {
                    config.templates_dirs = vec![root.join("templates")];
                })
                .await;
                ensure_item_type(&app).await;
                app
            })
        })
        .join()
        .expect("app init thread panicked")
    })
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn ensure_item_type(app: &TestApp) {
    let fields = vec![body_field()];
    let settings = serde_json::json!({ "fields": fields });
    let mut tx = app.db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Docs tiles test', 'Fixture type for docs tiles tests', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    app.state
        .content_types()
        .replace(ITEM_TYPE, "Docs tiles test", None, settings)
        .await
        .ok();
}

/// A published page at `/<slug>` in English and Italian, removed when the
/// test ends.
struct Page {
    id: Uuid,
    alias: String,
    title: String,
}

async fn page(app: &TestApp, title: &str, body: &str) -> Page {
    page_of(app, ITEM_TYPE, title, body).await
}

async fn page_of(app: &TestApp, item_type: &str, title: &str, body: &str) -> Page {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({
                    "field_body": { "value": body, "format": "full_html" },
                })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("docs tiles test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    let (items, db) = (app.state.items().clone(), app.db.clone());
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&db)
            .await
            .ok();
        sqlx::query("DELETE FROM item_translation WHERE item_id = $1")
            .bind(id)
            .execute(&db)
            .await
            .ok();
        items.delete(id, &admin()).await.ok();
        trovato_kernel::menu::navigation::invalidate_config_menus();
    });
    let alias = format!("/docs-tiles-{}", Uuid::now_v7().simple());
    for language in ["en", "it"] {
        UrlAlias::create(
            &app.db,
            CreateUrlAlias {
                source: format!("/item/{id}"),
                alias: alias.clone(),
                language: Some(language.to_string()),
                stage_id: Some(LIVE_STAGE_ID),
            },
        )
        .await
        .expect("create alias");
    }
    Page {
        id,
        alias,
        title: title.to_string(),
    }
}

/// A link in `menu` to `path`, removed when the test ends.
async fn link(
    app: &TestApp,
    menu: &str,
    path: &str,
    title: &str,
    parent: Option<Uuid>,
    weight: i32,
    hidden: bool,
) -> Uuid {
    let id = MenuLink::create(
        &app.db,
        CreateMenuLink {
            menu_name: Some(menu.to_string()),
            path: path.to_string(),
            title: title.to_string(),
            parent_id: parent,
            weight: Some(weight),
            hidden: Some(hidden),
            plugin: None,
            stage_id: Some(LIVE_STAGE_ID),
        },
    )
    .await
    .expect("create menu link")
    .id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        MenuLink::delete(&db, id).await.ok();
    });
    id
}

/// A `menu` tile naming `menu`, shown as `display`, in `region`; removed when
/// the test ends.
async fn tile(app: &TestApp, region: &str, menu: &str, display: &str) {
    let tile = Tile::create(
        &app.db,
        CreateTile {
            machine_name: format!("{display}_{}", Uuid::now_v7().simple()),
            label: format!("Label {display}"),
            region: Some(region.to_string()),
            tile_type: Some("menu".to_string()),
            config: Some(serde_json::json!({ "menu_name": menu, "display": display })),
            visibility: None,
            weight: Some(0),
            status: Some(1),
            plugin: None,
            stage_id: Some(LIVE_STAGE_ID),
        },
    )
    .await
    .expect("create tile");
    let (db, id) = (app.db.clone(), tile.id);
    defer_cleanup(move || async move {
        Tile::delete(&db, id).await.ok();
    });
}

async fn get(app: &TestApp, path: &str) -> String {
    let response = app
        .request(Request::get(path).body(Body::empty()).unwrap())
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {path}");
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

/// The markup of `region` on the page, up to the next region: empty when the
/// page draws no such region.
fn region<'a>(html: &'a str, name: &str) -> &'a str {
    let marker = format!("class=\"region region--{name}");
    let Some(start) = html
        .match_indices(&marker)
        .map(|(at, _)| at)
        .find(|at| matches!(html.as_bytes().get(at + marker.len()), Some(b'"' | b' ')))
    else {
        return "";
    };
    let rest = &html[start + marker.len()..];
    let end = rest.find("class=\"region region--").unwrap_or(rest.len());
    &rest[..end]
}

/// The `<a ...>` start tag linking to `href`, in `html`.
fn anchor<'a>(html: &'a str, href: &str) -> &'a str {
    let at = html
        .find(&format!("href=\"{href}\""))
        .unwrap_or_else(|| panic!("no link to {href} in:\n{html}"));
    let start = html[..at].rfind('<').unwrap();
    let end = at + html[at..].find('>').unwrap() + 1;
    &html[start..end]
}

/// A body with `n` second level headings.
fn sections(n: usize) -> String {
    (1..=n)
        .map(|i| format!("<h2>Part {i}</h2><p>Text.</p>"))
        .collect()
}

/// A two level menu: start, install (setup, a hidden draft, upgrade), and
/// last, each a page of its own, the menu named `menu`.
struct Docs {
    start: Page,
    install: Page,
    setup: Page,
    draft: Page,
    upgrade: Page,
    last: Page,
}

async fn docs_menu(app: &TestApp, menu: &str) -> Docs {
    common::defer_menu_cleanup(&app.db, menu);
    let m = &Uuid::now_v7().simple().to_string()[20..];
    let docs = Docs {
        start: page(app, &format!("Start {m}"), &sections(1)).await,
        install: page(app, &format!("Install {m}"), &sections(1)).await,
        setup: page(app, &format!("Setup <b>\"{m}\"</b>"), &sections(3)).await,
        draft: page(app, &format!("Draft {m}"), &sections(1)).await,
        upgrade: page(app, &format!("Upgrade {m}"), &sections(2)).await,
        last: page(app, &format!("Last {m}"), &sections(1)).await,
    };
    link(
        app,
        menu,
        &docs.start.alias,
        &docs.start.title,
        None,
        0,
        false,
    )
    .await;
    let install = link(
        app,
        menu,
        &docs.install.alias,
        &docs.install.title,
        None,
        1,
        false,
    )
    .await;
    // The setup link names the page by its source path, not its alias.
    let setup_path = format!("/item/{}", docs.setup.id);
    link(
        app,
        menu,
        &setup_path,
        &docs.setup.title,
        Some(install),
        0,
        false,
    )
    .await;
    link(
        app,
        menu,
        &docs.draft.alias,
        &docs.draft.title,
        Some(install),
        1,
        true,
    )
    .await;
    link(
        app,
        menu,
        &docs.upgrade.alias,
        &docs.upgrade.title,
        Some(install),
        2,
        false,
    )
    .await;
    link(
        app,
        menu,
        "https://example.com/elsewhere",
        "Elsewhere",
        None,
        2,
        false,
    )
    .await;
    link(
        app,
        menu,
        &docs.last.alias,
        &docs.last.title,
        None,
        3,
        false,
    )
    .await;
    docs
}

/// A page in a two level docs menu gets the tree with itself current and its
/// parent open, previous and next in depth first order (a hidden link and a
/// link to another host skipped), and its contents, each in its region.
#[test]
fn a_page_in_a_docs_menu_gets_the_tree_the_pager_and_its_contents() {
    run_test(async {
        let app = app();
        let menu = format!("docs_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let docs = docs_menu(app, &menu).await;
        tile(app, "sidebar", &menu, "docs_tree").await;
        tile(app, "sidebar_second", &menu, "page_contents").await;
        tile(app, "content_bottom", &menu, "docs_pager").await;

        let html = get(app, &docs.setup.alias).await;
        let tree = region(&html, "sidebar");
        assert!(
            tree.contains("<nav class=\"docs-tree\" aria-label=\"Documentation\">"),
            "{html}"
        );
        let setup = format!("/item/{}", docs.setup.id);
        assert!(
            anchor(tree, &setup).contains("aria-current=\"page\""),
            "{tree}"
        );
        assert!(
            !anchor(tree, &docs.start.alias).contains("aria-current"),
            "{tree}"
        );
        assert!(
            tree.contains("<details class=\"docs-tree__group\" open>"),
            "{tree}"
        );
        assert!(
            !tree.contains(&docs.draft.alias),
            "a hidden link is not drawn: {tree}"
        );
        // Titles are text: escaped, never markup.
        assert!(!tree.contains("<b>"), "{tree}");
        assert!(tree.contains("Setup &lt;b&gt;&quot;"), "{tree}");

        let pager = region(&html, "content_bottom");
        assert!(
            anchor(pager, &docs.install.alias).contains("rel=\"prev\""),
            "{pager}"
        );
        assert!(
            anchor(pager, &docs.upgrade.alias).contains("rel=\"next\""),
            "{pager}"
        );
        assert!(pager.contains(&docs.install.title) && pager.contains(&docs.upgrade.title));

        let contents = region(&html, "sidebar_second");
        assert!(contents.contains("aria-label=\"On this page\""), "{html}");
        for id in ["part-1", "part-2", "part-3"] {
            assert!(contents.contains(&format!("href=\"#{id}\"")), "{contents}");
            assert!(html.contains(&format!("<h2 id=\"{id}\">")), "{html}");
        }

        let first = get(app, &docs.start.alias).await;
        let pager = region(&first, "content_bottom");
        assert!(
            !pager.contains("rel=\"prev\"") && pager.contains("rel=\"next\""),
            "{pager}"
        );
        let last = get(app, &docs.last.alias).await;
        let pager = region(&last, "content_bottom");
        assert!(
            pager.contains("rel=\"prev\"") && !pager.contains("rel=\"next\""),
            "{pager}"
        );
        assert!(
            anchor(pager, &docs.upgrade.alias).contains("rel=\"prev\""),
            "{pager}"
        );
    });
}

/// "On this page" needs three headings; with two it is left out, while the
/// tree and pager stay.
#[test]
fn contents_appear_with_three_headings_and_not_with_two() {
    run_test(async {
        let app = app();
        let menu = format!("docs_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let docs = docs_menu(app, &menu).await;
        tile(app, "sidebar", &menu, "docs_tree").await;
        tile(app, "sidebar_second", &menu, "page_contents").await;

        let two = get(app, &docs.upgrade.alias).await;
        assert!(two.contains("class=\"docs-tree\""), "{two}");
        assert!(!two.contains("class=\"page-contents\""), "{two}");
        let three = get(app, &docs.setup.alias).await;
        assert!(three.contains("class=\"page-contents\""), "{three}");
    });
}

/// A page the menu does not link to, and a page of a menu no tile names, get
/// none of the docs markup.
#[test]
fn a_page_outside_the_menu_or_with_no_tile_gets_no_docs_markup() {
    run_test(async {
        let app = app();
        let menu = format!("docs_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let untiled = format!("docs_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let docs = docs_menu(app, &menu).await;
        let other = docs_menu(app, &untiled).await;
        let outside = page(app, "Outside", &sections(4)).await;
        for display in ["docs_tree", "page_contents", "docs_pager"] {
            tile(app, "sidebar", &menu, display).await;
        }
        assert!(
            get(app, &docs.setup.alias)
                .await
                .contains("class=\"docs-tree\"")
        );
        for path in [&outside.alias, &other.setup.alias] {
            let html = get(app, path).await;
            for class in ["docs-tree", "page-contents", "docs-pager"] {
                assert!(
                    !html.contains(&format!("class=\"{class}")),
                    "{path}: {html}"
                );
            }
        }
    });
}

/// Any menu, under any name, in any declared region.
#[test]
fn the_tiles_render_in_whichever_region_they_are_placed() {
    run_test(async {
        let app = app();
        let menu = format!("handbook_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let docs = docs_menu(app, &menu).await;
        tile(app, "content_top", &menu, "docs_tree").await;
        tile(app, "sidebar", &menu, "docs_pager").await;
        tile(app, "content_bottom", &menu, "page_contents").await;

        let html = get(app, &docs.setup.alias).await;
        for (name, class) in [
            ("content_top", "docs-tree"),
            ("sidebar", "docs-pager"),
            ("content_bottom", "page-contents"),
        ] {
            assert!(
                region(&html, name).contains(&format!("class=\"{class}\"")),
                "{class} in {name}: {html}"
            );
        }
    });
}

/// Every `h2` and `h3` of an item page gets an id from its text: readable
/// for an Italian heading, unique, an existing id kept, never markup.
#[test]
fn headings_get_readable_unique_ids_and_keep_their_own() {
    run_test(async {
        let app = app();
        let page = page(
            app,
            "Headings",
            "<h2>Perché usarlo così</h2><h2 id=\"mine\">Kept</h2>\
             <h3>Setup</h3><h3>Setup</h3><h3>Use <code>&lt;b&gt;</code></h3><h4>Deep</h4>",
        )
        .await;
        let html = get(app, &page.alias).await;
        for heading in [
            "<h2 id=\"perche-usarlo-cosi\">Perché usarlo così</h2>",
            "<h2 id=\"mine\">Kept</h2>",
            "<h3 id=\"setup\">Setup</h3>",
            "<h3 id=\"setup-2\">Setup</h3>",
            "<h3 id=\"use-b\">Use <code>&lt;b&gt;</code></h3>",
            "<h4>Deep</h4>",
        ] {
            assert!(html.contains(heading), "{heading} in {html}");
        }
    });
}

/// The Italian page gets the Italian titles of the pages translated and the
/// Italian labels from the locale strings.
#[test]
fn the_italian_page_gets_italian_titles_and_labels() {
    run_test(async {
        let app = app();
        // `locale_string` is network wide: a second copy of this test (the
        // flake gate runs two) takes its turn, and only rows this test
        // inserted are removed; a translation already there is kept and read.
        common::hold_across_processes(&app.db, "docs_tiles_test:locale_string").await;
        let locale = app.state.locale().expect("a locale service").clone();
        let mut label = std::collections::HashMap::new();
        for (en, it) in [
            ("Documentation", "Documentazione"),
            ("On this page", "In questa pagina"),
            ("Previous and next page", "Pagina precedente e successiva"),
            ("Previous", "Precedente"),
            ("Next", "Successiva"),
        ] {
            let inserted: Option<Uuid> = sqlx::query_scalar(
                "INSERT INTO locale_string (source, translation, language) VALUES ($1, $2, 'it') \
                 ON CONFLICT (source, language, context) DO NOTHING RETURNING id",
            )
            .bind(en)
            .bind(it)
            .fetch_optional(&app.db)
            .await
            .unwrap();
            if let Some(id) = inserted {
                let (db, locale) = (app.db.clone(), locale.clone());
                defer_cleanup(move || async move {
                    sqlx::query("DELETE FROM locale_string WHERE id = $1")
                        .bind(id)
                        .execute(&db)
                        .await
                        .ok();
                    locale.clear_cache();
                });
            }
            let stored: String = sqlx::query_scalar(
                "SELECT translation FROM locale_string WHERE language = 'it' AND source = $1 \
                 AND context = ''",
            )
            .bind(en)
            .fetch_one(&app.db)
            .await
            .unwrap();
            label.insert(en, stored);
        }
        locale.load_language("it").await.unwrap();

        let menu = format!("docs_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let docs = docs_menu(app, &menu).await;
        for (page, title) in [(&docs.setup, "Configurare"), (&docs.install, "Installare")] {
            sqlx::query(
                "INSERT INTO item_translation (item_id, language, title, fields) \
                 VALUES ($1, 'it', $2, '{}'::jsonb)",
            )
            .bind(page.id)
            .bind(title)
            .execute(&app.db)
            .await
            .unwrap();
        }
        trovato_kernel::menu::navigation::invalidate_config_menus();
        tile(app, "sidebar", &menu, "docs_tree").await;
        tile(app, "sidebar_second", &menu, "page_contents").await;
        tile(app, "content_bottom", &menu, "docs_pager").await;

        let html = get(app, &format!("/it/item/{}", docs.setup.id)).await;
        for want in [
            format!("aria-label=\"{}\"", label["Documentation"]),
            format!("aria-label=\"{}\"", label["On this page"]),
            format!("aria-label=\"{}\"", label["Previous and next page"]),
            label["Previous"].clone(),
            label["Next"].clone(),
        ] {
            assert!(html.contains(&want), "{want} in {html}");
        }
        let tree = region(&html, "sidebar");
        assert!(
            anchor(tree, &format!("/it/item/{}", docs.setup.id)).contains("aria-current=\"page\""),
            "{tree}"
        );
        assert!(
            tree.contains("Configurare") && tree.contains("Installare"),
            "{tree}"
        );
        assert!(
            region(&html, "content_bottom").contains("Installare"),
            "{html}"
        );
    });
}

/// The tile form draws a menu tile's two controls in the menu group, which
/// closes before the next type's group opens (the form hides every group but
/// the chosen type's), and a display chosen there is stored and shown again.
#[test]
fn the_tile_form_groups_the_menu_controls_and_keeps_the_chosen_display() {
    run_test(async {
        let app = app();
        let name = format!("docs_admin_{}", Uuid::now_v7().simple());
        app.create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let db = app.db.clone();
        let user = name.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(&user)
                .execute(&db)
                .await
                .ok();
        });
        let cookies = app.login(&name, "test-password-123").await;
        let page = |uri: String| {
            let cookies = cookies.clone();
            async move {
                let response = app
                    .request_with_cookies(Request::get(&uri).body(Body::empty()).unwrap(), &cookies)
                    .await;
                assert_eq!(response.status(), StatusCode::OK, "GET {uri}");
                let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
                    .await
                    .unwrap();
                String::from_utf8_lossy(&bytes).into_owned()
            }
        };

        let form = page("/admin/structure/tiles/add".to_string()).await;
        let start = form.find(r#"id="fields-menu""#).expect("a menu group");
        let end = form
            .find(r#"id="fields-gather_query""#)
            .expect("a gather group");
        let group = &form[start..end];
        assert!(
            group.contains(r#"name="menu_name""#) && group.contains(r#"name="menu_display""#),
            "{group}"
        );
        assert!(!form[..start].contains(r#"name="menu_display""#));
        assert_eq!(
            group.matches("<div").count(),
            group.matches("</div>").count(),
            "the menu group closes before the gather group: {group}"
        );

        let machine = format!("docs_form_{}", Uuid::now_v7().simple());
        let menu = format!("docs_{}", &Uuid::now_v7().simple().to_string()[20..]);
        common::defer_menu_cleanup(&app.db, &menu);
        let (db, forget) = (app.db.clone(), machine.clone());
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM tile WHERE machine_name = $1")
                .bind(&forget)
                .execute(&db)
                .await
                .ok();
        });
        let body = std::iter::once(common::form_fields(&form, "tile_form"))
            .chain(
                [
                    ("machine_name", machine.as_str()),
                    ("label", "Docs tree"),
                    ("region", "sidebar"),
                    ("tile_type", "menu"),
                    ("menu_name", menu.as_str()),
                    ("menu_display", "docs_tree"),
                    ("weight", "0"),
                ]
                .iter()
                .map(|(k, v)| format!("{k}={}", urlencoding::encode(v))),
            )
            .collect::<Vec<_>>()
            .join("&");
        let saved = app
            .request_with_cookies(
                Request::post("/admin/structure/tiles/add")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(saved.status(), StatusCode::SEE_OTHER);
        let (id, config): (Uuid, serde_json::Value) =
            sqlx::query_as("SELECT id, config FROM tile WHERE machine_name = $1")
                .bind(&machine)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            config,
            serde_json::json!({ "menu_name": menu, "display": "docs_tree" })
        );
        let edit = page(format!("/admin/structure/tiles/{id}/edit")).await;
        assert!(
            edit.contains(r#"<option value="docs_tree" selected>"#),
            "the edit form shows the stored display"
        );
    });
}

/// A link written with a language prefix is that language's page only: the
/// English page is not in a menu that links to its Italian address alone.
#[test]
fn a_link_with_a_language_prefix_marks_only_that_language() {
    run_test(async {
        let app = app();
        let menu = format!("docs_{}", &Uuid::now_v7().simple().to_string()[20..]);
        common::defer_menu_cleanup(&app.db, &menu);
        let guide = page(app, "Guide", "<p>Guide.</p>").await;
        link(
            app,
            &menu,
            &format!("/it{}", guide.alias),
            "Guida",
            None,
            0,
            false,
        )
        .await;
        trovato_kernel::menu::navigation::invalidate_config_menus();
        tile(app, "sidebar", &menu, "docs_tree").await;

        assert!(!get(app, &guide.alias).await.contains("class=\"docs-tree\""));
        let italian = get(app, &format!("/it{}", guide.alias)).await;
        assert!(
            anchor(region(&italian, "sidebar"), &format!("/it{}", guide.alias))
                .contains("aria-current=\"page\""),
            "{italian}"
        );
    });
}

/// The docs cards `viewer` gets on the front page in `language`.
async fn docs_cards(app: &TestApp, viewer: &UserContext, language: &str) -> Vec<DocsCard> {
    let menus = site_menus(&app.state, viewer, language, "/").await;
    let links: Vec<CardLink<'_>> = menus.menus_by_name["docs"]
        .iter()
        .map(|link| CardLink {
            title: &link.title,
            path: &link.path,
        })
        .collect();
    cards(&app.state, viewer, language, &links).await
}

/// The opening on the card titled `title`.
fn opening<'a>(cards: &'a [DocsCard], title: &str) -> Option<&'a str> {
    let card = cards.iter().find(|c| c.title == title);
    let card = card.unwrap_or_else(|| panic!("a card titled {title}: {cards:?}"));
    card.summary.as_deref()
}

async fn translate(app: &TestApp, id: Uuid, title: &str, fields: serde_json::Value) {
    sqlx::query(
        "INSERT INTO item_translation (item_id, language, title, fields) VALUES ($1, 'it', $2, $3)",
    )
    .bind(id)
    .bind(title)
    .bind(fields)
    .execute(&app.db)
    .await
    .unwrap();
}

fn html(text: &str) -> serde_json::Value {
    serde_json::json!({ "value": text, "format": "full_html" })
}

fn reader() -> UserContext {
    UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()])
}

/// A card of the `docs` menu says the page's opening in the reader's
/// language, as the page itself reads there: the translation's where there is
/// one, even at an address that names the language, the body's where the
/// translation empties the summary, the page's own otherwise, and none where
/// the reader may not see the field.
#[test]
fn a_docs_card_opens_with_the_translation() {
    run_test(async {
        let app = app();
        let summary = FieldDefinition::new("field_summary", FieldType::TextLong).label("Summary");
        let summarised = own_type(app, vec![summary, body_field()], &[]).await;
        let limited = own_type(app, vec![body_field()], &["field_body"]).await;
        let italian = "<p>Inizio italiano.</p>";

        let mut rows = Vec::new();
        for (name, item_type, translated, prefixed, en, it) in [
            (
                "Guide",
                ITEM_TYPE,
                true,
                false,
                Some("English."),
                Some("Inizio italiano."),
            ),
            (
                "Address",
                ITEM_TYPE,
                true,
                true,
                None,
                Some("Inizio italiano."),
            ),
            (
                "Notes",
                ITEM_TYPE,
                false,
                false,
                Some("English."),
                Some("English."),
            ),
            (
                "Emptied",
                &summarised,
                true,
                false,
                Some("In short."),
                Some("Inizio italiano."),
            ),
            ("Plans", &limited, true, false, None, None),
        ] {
            let title = format!("{name} {}", Uuid::now_v7().simple());
            let page = page_of(app, item_type, &title, "<p>English.</p>").await;
            if item_type == summarised {
                sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                    .bind(page.id)
                    .bind(serde_json::json!({ "field_summary": html("<p>In short.</p>") }))
                    .execute(&app.db)
                    .await
                    .unwrap();
                app.state.items().invalidate(page.id);
            }
            if translated {
                let fields =
                    serde_json::json!({ "field_summary": html(""), "field_body": html(italian) });
                translate(app, page.id, &title, fields).await;
            }
            let path = if prefixed {
                format!("/it/item/{}", page.id)
            } else {
                page.alias
            };
            link(app, "docs", &path, &title, None, 0, false).await;
            rows.push((title, prefixed, en, it));
        }
        invalidate_config_menus();

        let (en, it) = (
            docs_cards(app, &reader(), "en").await,
            docs_cards(app, &reader(), "it").await,
        );
        for (title, prefixed, in_english, in_italian) in &rows {
            assert_eq!(opening(&it, title), *in_italian, "{title}, it");
            if !prefixed {
                assert_eq!(opening(&en, title), *in_english, "{title}, en");
            }
        }
    });
}

/// Once warm, the cards of a page that may be in a group, of one that does
/// not exist and of an ordinary one run no statement.
#[test]
fn warm_docs_cards_run_no_statement() {
    run_test(async {
        let app = app();
        let grouped = own_type(app, vec![body_field()], &[]).await;
        let mut group = GroupType::new(&format!("{grouped}_g"), "Docs", GroupVisibility::Private);
        group.content_types = vec![GroupContentType {
            item_type: grouped.clone(),
            cardinality: 1,
        }];
        let (state, db, name) = (
            app.state.clone(),
            app.db.clone(),
            group.machine_name.clone(),
        );
        defer_cleanup(move || async move {
            state.groups().delete_type(&name).await.ok();
            ItemType::delete(&db, &name).await.ok();
        });
        app.state
            .groups()
            .save_type(&group)
            .await
            .expect("group type");

        let suffix = Uuid::now_v7().simple().to_string();
        let (plain, held, gone) = (
            format!("Plain {suffix}"),
            format!("Held {suffix}"),
            format!("Gone {suffix}"),
        );
        let open = page(app, &plain, "<p>Open.</p>").await;
        let in_group = page_of(app, &grouped, &held, "<p>Held.</p>").await;
        link(app, "docs", &open.alias, &plain, None, 0, false).await;
        link(app, "docs", &in_group.alias, &held, None, 0, false).await;
        link(
            app,
            "docs",
            &format!("/item/{}", Uuid::now_v7()),
            &gone,
            None,
            0,
            false,
        )
        .await;
        invalidate_config_menus();

        let viewer = reader();
        // Another test's write clears the caches, so the cheapest of a few
        // draws is the warm one.
        let mut fewest = usize::MAX;
        for _ in 0..40 {
            let (cards, statements) = statements_of(docs_cards(app, &viewer, "en")).await;
            assert_eq!(opening(&cards, &plain), Some("Open."));
            assert_eq!(opening(&cards, &held), None, "its title alone");
            assert_eq!(opening(&cards, &gone), None);
            fewest = fewest.min(statements);
            if fewest == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(fewest, 0);
    });
}

/// `run`'s own result, and the number of statements it issued.
async fn statements_of<F: std::future::Future<Output = T>, T>(run: F) -> (T, usize) {
    common::scoped_subscribers_see_every_callsite();
    let seen = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(Statements(seen.clone()));
    let result = run.with_subscriber(subscriber).await;
    (result, seen.load(Ordering::Relaxed))
}

struct Statements(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn body_field() -> FieldDefinition {
    FieldDefinition::new("field_body", FieldType::TextLong).label("Body")
}

/// A content type of the test's own with `fields`, of which only a role no
/// viewer here holds may see `limited`.
async fn own_type(app: &TestApp, fields: Vec<FieldDefinition>, limited: &[&str]) -> String {
    let name = format!("docs_own_{}", &Uuid::now_v7().simple().to_string()[20..]);
    let (db, owned) = (app.db.clone(), name.clone());
    defer_cleanup(move || async move {
        ItemType::delete(&db, &owned).await.ok();
    });
    let types = app.state.content_types();
    types
        .create(&name, "Own", None, serde_json::json!({ "fields": fields }))
        .await
        .expect("create type");
    let limits: Vec<_> = limited
        .iter()
        .map(|field| {
            (
                field.to_string(),
                FieldLimits {
                    view: true,
                    edit: false,
                },
            )
        })
        .collect();
    if !limits.is_empty() {
        types
            .set_field_limits(&name, &limits)
            .await
            .expect("limit the fields");
    }
    name
}
