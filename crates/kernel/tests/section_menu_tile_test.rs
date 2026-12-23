#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The section menu tile (B626): a tile of type `section_menu` lists the
//! second level headings of the page it is drawn on (and the third level
//! ones, when set to), on an item page, a gather page and a page a plugin
//! draws, wherever the tile's own visibility shows it. It draws nothing on
//! a page with fewer sections than its minimum, and a page without one is
//! drawn as before, its headings left as they were written.
//!
//! Tiles are shown on every page unless their visibility says otherwise, so
//! every tile here names the one page it is for in its `paths`, and every
//! page, gather and tile is the test's own and removed when it ends.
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

const ITEM_TYPE: &str = "section_menu_test";
const TYPE_SEED_LOCK: i64 = 0x_B626_0000_0001;
const PLUGIN: &str = "test_plugin_api";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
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
    let app = TestApp::with_config(|config| {
        config.templates_dirs = vec![root.join("templates")];
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![root.join("plugins")];
        }
    })
    .await;
    ensure_item_type(&app).await;
    app
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn ensure_item_type(app: &TestApp) {
    let fields = vec![FieldDefinition::new("field_body", FieldType::TextLong).label("Body")];
    let settings = serde_json::json!({ "fields": fields });
    let mut tx = app.db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Section menu test', 'Fixture type for section menu tests', true, 'Title', 'core', $2) \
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
        .replace(ITEM_TYPE, "Section menu test", None, settings)
        .await
        .ok();
}

/// A published item whose body is `body`, removed when the test ends: its
/// `/item/{id}` path.
async fn item(app: &TestApp, title: &str, body: &str) -> String {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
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
        let path = item(app, &format!("Guide {m}"), &body).await;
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
    });
}

/// A page with fewer sections than the tile's minimum draws no tile at all,
/// and no module; the default minimum is two.
#[test]
fn fewer_sections_than_the_minimum_draw_nothing() {
    run_test(async {
        let app = app();
        let m = &Uuid::now_v7().simple().to_string()[20..];
        let one = item(app, &format!("One {m}"), &sections(&[&format!("Only {m}")])).await;
        let plain = section_menu(app, "sidebar", serde_json::json!({}), &one).await;
        let html = get(app, &one).await;
        assert_eq!(tile_html(&html, &plain), "", "{html}");
        assert!(!html.contains("/static/js/section-menu.js"), "{html}");

        let three = item(
            app,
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
        let path = item(app, &format!("Duplicates {m}"), &body).await;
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
        let query_id = format!("b626_sections_{m}");
        let query: trovato_kernel::gather::GatherQuery =
            serde_json::from_value(serde_json::json!({
                "query_id": query_id,
                "label": format!("Listing {m}"),
                "definition": {
                    "base_table": "item",
                    "item_type": ITEM_TYPE,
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
