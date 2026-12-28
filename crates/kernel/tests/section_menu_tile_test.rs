#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The section menu tile (B626): a tile of type `section_menu` lists the
//! second level headings of the page it is drawn on (and the third level
//! ones, when set to), on an item page, a gather page and a page a plugin
//! draws, wherever the tile's own visibility shows it. It draws nothing on
//! a page with fewer sections than its minimum, and a page without one is
//! drawn as before, its headings left as they were written.
//!
//! Tiles are shown on every page unless their visibility says otherwise, so
//! every tile here names the one page it is for in its `paths` (or the one
//! role it is for), and every item type, page, gather, user and tile is the
//! test's own and removed when it ends.
//!
//! Requires Postgres + Redis, and the `test_plugin_api` plugin built
//! (`./scripts/ci-build-plugins.sh`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

const PLUGIN: &str = "test_plugin_api";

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
        .expect("app init thread panicked")
    })
}

async fn build_app() -> TestApp {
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
    let root = common::project_root();
    TestApp::with_config(|config| {
        config.templates_dirs = vec![root.join("templates")];
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![root.join("plugins")];
        }
    })
    .await
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// An item type of the test's own with a body field, removed (with its
/// items) when the test ends: its machine name.
async fn fresh_type(app: &TestApp) -> String {
    let name = format!("b626_{}", &Uuid::now_v7().simple().to_string()[20..]);
    let fields = vec![FieldDefinition::new("field_body", FieldType::TextLong).label("Body")];
    app.state
        .content_types()
        .create(
            &name,
            "Section menu test",
            Some("Fixture type for section menu tests"),
            serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() }),
        )
        .await
        .expect("create the fixture type");
    let pool = app.db.clone();
    let registry = std::sync::Arc::clone(app.state.content_types());
    let machine_name = name.clone();
    // Registered before any item of the type, so it runs after their own
    // cleanups: anything left is removed with the type.
    defer_cleanup(move || async move {
        let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        let _ = sqlx::query(
            "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE type = $1)",
        )
        .bind(&machine_name)
        .execute(&pool)
        .await;
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        registry.invalidate(&machine_name);
    });
    name
}

/// A published item of `item_type` whose body is `body`, removed when the
/// test ends: its `/item/{id}` path.
async fn item(app: &TestApp, item_type: &str, title: &str, body: &str) -> String {
    promoted_item(app, item_type, title, body, false).await
}

/// [`item`], promoted to the front page when `promote` is set.
async fn promoted_item(
    app: &TestApp,
    item_type: &str,
    title: &str,
    body: &str,
    promote: bool,
) -> String {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(i16::from(promote)),
                sticky: Some(0),
                fields: Some(serde_json::json!({
                    "field_body": { "value": body, "format": "full_html" },
                })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("section menu test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    let items = app.state.items().clone();
    defer_cleanup(move || async move {
        items.delete(id, &admin()).await.ok();
    });
    format!("/item/{id}")
}

/// A tile of `tile_type` with `config` in `region`, shown only at `path`,
/// removed when the test ends.
async fn tile_at(
    app: &TestApp,
    region: &str,
    tile_type: &str,
    label: &str,
    config: serde_json::Value,
    path: &str,
) -> String {
    let machine_name = format!("b626_{}", Uuid::now_v7().simple());
    let tile = Tile::create(
        &app.db,
        CreateTile {
            machine_name: machine_name.clone(),
            label: label.to_string(),
            region: Some(region.to_string()),
            tile_type: Some(tile_type.to_string()),
            config: Some(config),
            visibility: Some(serde_json::json!({ "paths": [path] })),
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
    machine_name
}

/// A section menu tile in `region` at `path`.
async fn section_menu(
    app: &TestApp,
    region: &str,
    config: serde_json::Value,
    path: &str,
) -> String {
    tile_at(app, region, "section_menu", "Sections", config, path).await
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

/// The markup of the tile `machine_name` on the page, up to its end: empty
/// when the page draws no such tile.
fn tile_html<'a>(html: &'a str, machine_name: &str) -> &'a str {
    let Some(at) = html.find(&format!("id=\"tile-{machine_name}\"")) else {
        return "";
    };
    let start = html[..at].rfind("<div").unwrap_or(at);
    let rest = &html[start..];
    let end = rest.find("</nav>").map_or(rest.len(), |at| at + 6);
    &rest[..end]
}

/// The `href`s of the links in `html`, in order.
fn hrefs(html: &str) -> Vec<&str> {
    html.match_indices("href=\"")
        .map(|(at, _)| {
            let from = at + 6;
            &html[from..from + html[from..].find('"').unwrap()]
        })
        .collect()
}

/// A body with second level headings `titles`, each with a paragraph.
fn sections(titles: &[&str]) -> String {
    titles
        .iter()
        .map(|t| format!("<h2>{t}</h2><p>Text about {t}.</p>"))
        .collect()
}

/// On an item page the tile lists the second level headings, linked to the
/// ids the page gives them; set to two levels it lists the third level ones
/// as well; a heading's own id is kept.
#[test]
fn an_item_page_gets_a_menu_of_its_sections() {
    run_test(async {
        let app = app();
        let m = &Uuid::now_v7().simple().to_string()[20..];
        let body = format!(
            "{}<h3>Smaller {m}</h3><p>Detail.</p><h2 id=\"own-{m}\">Kept {m}</h2><p>More.</p>",
            sections(&[&format!("First {m}"), &format!("Second {m}")])
        );
        let ty = fresh_type(app).await;
        let path = item(app, &ty, &format!("Guide {m}"), &body).await;
        let bar = section_menu(app, "sidebar", serde_json::json!({}), &path).await;
        let deep = section_menu(
            app,
            "content_top",
            serde_json::json!({ "max_level": 3 }),
            &path,
        )
        .await;

        let html = get(app, &path).await;
        let menu = tile_html(&html, &bar);
        assert!(menu.contains("tile--section_menu"), "{html}");
        assert!(menu.contains("<nav class=\"section-menu\""), "{menu}");
        assert!(menu.contains("data-section-menu"), "{menu}");
        assert_eq!(
            hrefs(menu),
            [
                format!("#first-{m}"),
                format!("#second-{m}"),
                format!("#own-{m}")
            ],
            "{menu}"
        );
        assert!(
            html.contains(&format!("<h2 id=\"first-{m}\">First {m}</h2>")),
            "{html}"
        );
        assert!(
            html.contains(&format!("<h2 id=\"own-{m}\">Kept {m}</h2>")),
            "{html}"
        );
        let menu = tile_html(&html, &deep);
        assert_eq!(
            hrefs(menu),
            [
                format!("#first-{m}"),
                format!("#second-{m}"),
                format!("#smaller-{m}"),
                format!("#own-{m}")
            ],
            "{menu}"
        );
        assert!(menu.contains("section-menu__item--h3"), "{menu}");
        // The module that marks the section on screen comes with the tile.
        assert!(html.contains("/static/js/section-menu.js"), "{html}");
        assert!(html.contains("/static/css/section-menu.css"), "{html}");
    });
}

/// A page with fewer sections than the tile's minimum draws no tile at all,
/// and no module; the default minimum is two.
#[test]
fn fewer_sections_than_the_minimum_draw_nothing() {
    run_test(async {
        let app = app();
        let m = &Uuid::now_v7().simple().to_string()[20..];
        let ty = fresh_type(app).await;
        let one = item(
            app,
            &ty,
            &format!("One {m}"),
            &sections(&[&format!("Only {m}")]),
        )
        .await;
        let plain = section_menu(app, "sidebar", serde_json::json!({}), &one).await;
        let html = get(app, &one).await;
        assert_eq!(tile_html(&html, &plain), "", "{html}");
        assert!(!html.contains("/static/js/section-menu.js"), "{html}");
        assert!(!html.contains("/static/css/section-menu.css"), "{html}");

        let three = item(
            app,
            &ty,
            &format!("Three {m}"),
            &sections(&[&format!("A {m}"), &format!("B {m}"), &format!("C {m}")]),
        )
        .await;
        let four = section_menu(
            app,
            "sidebar",
            serde_json::json!({ "min_sections": 4 }),
            &three,
        )
        .await;
        let two = section_menu(
            app,
            "content_top",
            serde_json::json!({ "min_sections": 2 }),
            &three,
        )
        .await;
        let html = get(app, &three).await;
        assert_eq!(tile_html(&html, &four), "", "{html}");
        assert_eq!(hrefs(tile_html(&html, &two)).len(), 3, "{html}");
    });
}

/// Two headings with one text get two ids, and an id a heading is given
/// that another element of the page also has is renamed, in the heading and
/// in the menu's link to it.
#[test]
fn a_duplicate_id_is_made_unique_in_the_heading_and_its_link() {
    run_test(async {
        let app = app();
        let m = &Uuid::now_v7().simple().to_string()[20..];
        let body = sections(&[
            &format!("Twice {m}"),
            &format!("Twice {m}"),
            &format!("Clash {m}"),
        ]);
        let ty = fresh_type(app).await;
        let path = item(app, &ty, &format!("Duplicates {m}"), &body).await;
        tile_at(
            app,
            "sidebar_second",
            "custom_html",
            "Clashing",
            serde_json::json!({ "body": format!("<p id=\"clash-{m}\">An id the heading would take.</p>"), "format": "full_html" }),
            &path,
        )
        .await;
        let menu = section_menu(app, "sidebar", serde_json::json!({}), &path).await;

        let html = get(app, &path).await;
        let links = hrefs(tile_html(&html, &menu));
        assert_eq!(
            links,
            [
                format!("#twice-{m}"),
                format!("#twice-{m}-2"),
                format!("#clash-{m}-2")
            ],
            "{html}"
        );
        assert!(
            html.contains(&format!("<h2 id=\"clash-{m}-2\">Clash {m}</h2>")),
            "{html}"
        );
        assert_eq!(
            html.matches(&format!("id=\"clash-{m}\"")).count(),
            1,
            "{html}"
        );
    });
}

/// A gather page's headings (here its header's) are listed, and given ids,
/// only when a section menu is drawn on it: without one the page keeps the
/// headings as they were written.
#[test]
fn a_gather_page_gets_a_menu_of_its_sections_and_only_with_the_tile() {
    run_test(async {
        let app = app();
        let m = &Uuid::now_v7().simple().to_string()[20..];
        let ty = fresh_type(app).await;
        let query_id = format!("b626_sections_{m}");
        let query: trovato_kernel::gather::GatherQuery =
            serde_json::from_value(serde_json::json!({
                "query_id": query_id,
                "label": format!("Listing {m}"),
                "definition": {
                    "base_table": "item",
                    "item_type": ty,
                    "filters": [{ "exposed": false, "field": "title", "operator": "contains", "value": m }],
                    "stage_aware": true,
                },
                "display": {
                    "format": "list",
                    "items_per_page": 10,
                    "header": format!("<h2>Near {m}</h2><p>Close by.</p><h2>Far {m}</h2><p>Further.</p>"),
                },
                "plugin": "core"
            }))
            .expect("gather deserializes");
        app.state
            .gather()
            .register_query(query)
            .await
            .expect("register gather");
        let (state, cleanup_id) = (app.state.clone(), query_id.clone());
        defer_cleanup(move || async move {
            let _ = state.gather().delete_query(&cleanup_id).await;
        });
        let path = format!("/gather/{query_id}");

        let html = get(app, &path).await;
        assert!(
            html.contains(&format!("<h2>Near {m}</h2>")),
            "no ids without the tile: {html}"
        );

        let menu = section_menu(app, "sidebar", serde_json::json!({}), &path).await;
        let html = get(app, &path).await;
        assert_eq!(
            hrefs(tile_html(&html, &menu)),
            // The gather page's own title is a second level heading too.
            [
                format!("#listing-{m}"),
                format!("#near-{m}"),
                format!("#far-{m}")
            ],
            "{html}"
        );
        assert!(
            html.contains(&format!("<h2 id=\"near-{m}\">Near {m}</h2>")),
            "{html}"
        );
    });
}

/// A page a plugin draws gets the menu too, its own id kept, and the third
/// level heading listed only when the tile asks for it.
#[test]
fn a_plugin_page_gets_a_menu_of_its_sections() {
    run_test(async {
        let app = app();
        let path = "/tpa/sections";
        // The plugin's page is one address: a tile here would show on every
        // run's page at once, so each run's tile is told apart by its name.
        let menu = section_menu(app, "sidebar", serde_json::json!({ "max_level": 3 }), path).await;
        let html = get(app, path).await;
        assert_eq!(
            hrefs(tile_html(&html, &menu)),
            [
                "#getting-there",
                "#from-the-station",
                "#where-to-stay",
                "#going-home"
            ],
            "{html}"
        );
        assert!(
            html.contains("<h2 id=\"getting-there\">Getting there</h2>"),
            "{html}"
        );
        assert!(
            html.contains("<h2 id=\"where-to-stay\">Staying</h2>"),
            "{html}"
        );
    });
}

/// A gather page `/gather/{query_id}` whose header holds two second level
/// headings, `Near {m}` and `Far {m}`, removed when the test ends.
async fn gather_with_sections(app: &TestApp, ty: &str, m: &str) -> String {
    let query_id = format!("b626_bar_off_{m}");
    let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(serde_json::json!({
        "query_id": query_id,
        "label": format!("Listing {m}"),
        "definition": {
            "base_table": "item",
            "item_type": ty,
            "filters": [{ "exposed": false, "field": "title", "operator": "contains", "value": m }],
            "stage_aware": true,
        },
        "display": {
            "format": "list",
            "items_per_page": 10,
            "header": format!("<h2>Near {m}</h2><p>Close by.</p><h2>Far {m}</h2><p>Further.</p>"),
        },
        "plugin": "core"
    }))
    .expect("gather deserializes");
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register gather");
    let (state, cleanup_id) = (app.state.clone(), query_id.clone());
    defer_cleanup(move || async move {
        let _ = state.gather().delete_query(&cleanup_id).await;
    });
    format!("/gather/{query_id}")
}

/// A section menu placed in the sticky bar while the bar is off (the
/// default here) is not drawn, so it does no work either: the page's
/// headings stay as they were written and the module is not loaded.
#[test]
fn a_menu_in_a_sticky_bar_that_is_off_does_no_work() {
    run_test(async {
        let app = app();
        let m = &Uuid::now_v7().simple().to_string()[20..];
        let ty = fresh_type(app).await;
        let path = gather_with_sections(app, &ty, m).await;
        let menu = section_menu(app, "sticky_bar", serde_json::json!({}), &path).await;
        let html = get(app, &path).await;
        assert!(!html.contains("data-sticky-bar"), "the bar is off: {html}");
        assert_eq!(tile_html(&html, &menu), "", "{html}");
        assert!(
            html.contains(&format!("<h2>Near {m}</h2>")),
            "headings untouched: {html}"
        );
        assert!(!html.contains("/static/js/section-menu.js"), "{html}");
        assert!(!html.contains("/static/css/section-menu.css"), "{html}");
    });
}

/// The stock front page, the promoted listing, gets a menu of its sections
/// too: each post's title is a second level heading under the page's own.
#[test]
fn the_front_page_gets_a_menu_of_its_sections() {
    run_test(async {
        let app = app();
        let m = &Uuid::now_v7().simple().to_string()[20..];
        let ty = fresh_type(app).await;
        for title in ["One", "Two"] {
            promoted_item(
                app,
                &ty,
                &format!("Front {m} {title}"),
                "<p>Text.</p>",
                true,
            )
            .await;
        }
        let menu = section_menu(app, "sidebar", serde_json::json!({}), "/").await;
        let html = get(app, "/").await;
        let links = hrefs(tile_html(&html, &menu));
        for id in [format!("#front-{m}-one"), format!("#front-{m}-two")] {
            assert!(links.contains(&id.as_str()), "{id} in {links:?}: {html}");
        }
        assert!(html.contains(&format!("id=\"front-{m}-one\"")), "{html}");
        assert!(html.contains("/static/js/section-menu.js"), "{html}");
        assert!(html.contains("/static/css/section-menu.css"), "{html}");
    });
}

/// Structure, Tiles, Add tile saves a section menu's two settings, the edit
/// form shows them again, and a value out of range is refused beside its
/// field with nothing changed.
#[test]
fn the_tile_form_saves_and_reloads_a_section_menu() {
    run_test(async {
        let app = app();
        let m = &Uuid::now_v7().simple().to_string()[20..];
        let machine_name = format!("b626_form_{m}");
        let db = app.db.clone();
        let owned = machine_name.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM tile WHERE machine_name = $1")
                .bind(&owned)
                .execute(&db)
                .await;
        });
        let (_, cookies) = common::owned_login(app, "b626form", true).await;
        let page = |path: String| admin_get(app, &cookies, path);
        let submit =
            |path: String, fields: String| admin_submit(app, &cookies, &machine_name, path, fields);
        let stored = || async {
            sqlx::query_as::<_, (Uuid, serde_json::Value)>(
                "SELECT id, config FROM tile WHERE machine_name = $1",
            )
            .bind(&machine_name)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };

        let add = page("/admin/structure/tiles/add".to_string()).await;
        let form = common::form_in(&add, "tile_form").unwrap();
        assert!(form.contains("name=\"section_levels\""), "{form}");
        assert!(form.contains("name=\"section_min\""), "{form}");

        let (status, html) = submit(
            "/admin/structure/tiles/add".to_string(),
            "section_levels=3&section_min=4".to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        let (id, config) = stored().await;
        assert_eq!(
            config,
            serde_json::json!({ "max_level": 3, "min_sections": 4 })
        );

        let edit = format!("/admin/structure/tiles/{id}/edit");
        let html = page(edit.clone()).await;
        let form = common::form_in(&html, "tile_form").unwrap();
        let select = &form[form.find("name=\"section_levels\"").unwrap()..];
        let select = &select[..select.find("</select>").unwrap()];
        assert!(
            select.contains("value=\"3\" selected"),
            "two levels shown again: {select}"
        );
        let min = &form[form.find("name=\"section_min\"").unwrap()..];
        assert!(
            min[..min.find('>').unwrap()].contains("value=\"4\""),
            "{min}"
        );

        for (fields, error) in [
            ("section_levels=3&section_min=0", "section_min-error"),
            ("section_levels=3&section_min=51", "section_min-error"),
            ("section_levels=5&section_min=4", "section_levels-error"),
        ] {
            let (status, html) = submit(edit.clone(), fields.to_string()).await;
            assert_ne!(status, StatusCode::SEE_OTHER, "{fields}");
            assert!(
                html.contains(&format!("id=\"{error}\"")),
                "{fields}: {html}"
            );
            assert_eq!(
                stored().await.1,
                serde_json::json!({ "max_level": 3, "min_sections": 4 }),
                "{fields}"
            );
        }
    });
}

/// The admin page `path`, as the user of `cookies`.
async fn admin_get(app: &TestApp, cookies: &str, path: String) -> String {
    let response = app
        .request_with_cookies(Request::get(&path).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {path}");
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

/// The tile form at `path` sent for a section menu named `machine_name`
/// with `fields`: the status and page of the answer. Left unticked, the
/// tile is saved switched off, so it shows on no page while the test runs.
async fn admin_submit(
    app: &TestApp,
    cookies: &str,
    machine_name: &str,
    path: String,
    fields: String,
) -> (StatusCode, String) {
    let form = admin_get(app, cookies, path.clone()).await;
    let body = format!(
        "{}&machine_name={machine_name}&label=Sections&region=sidebar&tile_type=section_menu&weight=0&{fields}",
        common::form_fields(&form, "tile_form"),
    );
    let response = app
        .request_with_cookies(
            Request::post(&path)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}
