#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Themes declare their regions (BG101): the standard set every theme
//! supports, a child theme's added regions, tiles kept across a theme switch,
//! the tile form's region list, and the landmarks the page draws.
//!
//! The fixture themes are `tests/fixtures/bg101_themes`: `promo` adds the
//! region `promo` to the standard set and `promoplus` extends `promo` with
//! `sidebar_third`. Each test places its own tiles and removes them; the
//! theme choice is site wide and the tiles are rows every process on the
//! database sees, so the tests take turns across processes.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::theme::ActiveThemes;
use trovato_kernel::theme::regions::{STANDARD, standard};
use trovato_kernel::theme::registry;
use uuid::Uuid;

/// The fixture regions' tiles are rows every process on the database sees, so
/// a turn holds across processes (the flake gate runs two at once), not only
/// against this file's other tests.
static THEMES: common::SiteLock = common::SiteLock::new("region_test:tiles");

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn themes_dir() -> std::path::PathBuf {
    common::project_root().join("crates/kernel/tests/fixtures/bg101_themes")
}

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let root = common::project_root();
                TestApp::with_config(|config| {
                    config.templates_dirs = vec![root.join("templates")];
                    config.themes_dirs = vec![themes_dir()];
                })
                .await
            })
        })
        .join()
        .expect("app init thread panicked")
    })
}

/// Make `theme` the front theme, and put stock back when the test ends.
async fn use_theme(app: &'static TestApp, theme: &str) {
    app.state.theme().set_active(ActiveThemes {
        default: theme.to_string(),
        admin: "stock".to_string(),
    });
}

/// The switch is in memory and tiles are read on every render (the page cache
/// is off in a test app), so nothing has to settle before the next test.
fn restore_stock_on_exit(app: &'static TestApp) {
    defer_cleanup(move || async move {
        app.state.theme().set_active(ActiveThemes::default());
    });
}

/// A `custom_html` tile in `region` whose body is `marker`; removed when the
/// test ends.
async fn tile_in(app: &TestApp, region: &str, marker: &str) {
    let tile = Tile::create(
        &app.db,
        CreateTile {
            machine_name: marker.to_string(),
            label: format!("Label {marker}"),
            region: Some(region.to_string()),
            tile_type: Some("custom_html".to_string()),
            config: Some(serde_json::json!({ "body": marker, "format": "plain_text" })),
            visibility: None,
            weight: Some(0),
            status: Some(1),
            plugin: None,
            stage_id: Some(LIVE_STAGE_ID),
        },
    )
    .await
    .expect("create tile");
    let pool = app.db.clone();
    let id = tile.id;
    defer_cleanup(move || async move {
        let _ = Tile::delete(&pool, id).await;
    });
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {uri}");
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

fn marker(region: &str) -> String {
    format!("rg{}{}", region.replace('_', ""), Uuid::now_v7().simple())
}

/// The live bug: a tile in Content top or Content bottom was saved, offered
/// by the form, and never drawn.
#[test]
fn content_top_and_content_bottom_tiles_render() {
    run_test(async {
        let app = app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        use_theme(app, "stock").await;
        let (top, bottom) = (marker("contenttop"), marker("contentbottom"));
        tile_in(app, "content_top", &top).await;
        tile_in(app, "content_bottom", &bottom).await;
        let page = get(app, "", "/").await;
        assert!(page.contains(&top), "a Content top tile shows");
        assert!(page.contains(&bottom), "a Content bottom tile shows");
        assert!(
            page.find(&top).unwrap() < page.find(&bottom).unwrap(),
            "top comes before bottom"
        );
    });
}

/// A page whose template replaces the content (login, search) still draws
/// Content top, Content bottom and the sidebars.
#[test]
fn pages_with_their_own_content_draw_the_regions() {
    run_test(async {
        let app = app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        use_theme(app, "stock").await;
        let mut markers = Vec::new();
        for name in ["content_top", "content_bottom", "sidebar", "sidebar_second"] {
            let m = marker(name);
            tile_in(app, name, &m).await;
            markers.push((name, m));
        }
        for uri in ["/user/login", "/search?q=region"] {
            let page = get(app, "", uri).await;
            for (name, m) in &markers {
                assert!(page.contains(m), "{uri}: a tile in {name} shows");
            }
        }
    });
}

/// Every standard region draws a tile placed in it, in the markup its
/// landmark asks for.
#[test]
fn every_standard_region_renders_with_its_landmark() {
    run_test(async {
        let app = app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        use_theme(app, "stock").await;
        let mut markers = Vec::new();
        for (name, _, _) in STANDARD {
            let m = marker(name);
            tile_in(app, name, &m).await;
            markers.push((*name, m));
        }
        let page = get(app, "", "/").await;
        for (name, m) in &markers {
            // `sticky_bar` is drawn only inside the sticky bar, which the
            // theme setting `sticky_bar` turns on; it is off here
            // (`theme_gallery_test` and the B547 browser checks draw it).
            if *name == "sticky_bar" {
                assert!(!page.contains(m.as_str()), "the sticky bar is off");
                continue;
            }
            assert!(page.contains(m), "a tile in {name} shows");
            assert!(
                page.contains(&format!("region--{name}")),
                "{name} has its wrapper"
            );
        }
        assert!(page.contains(
            r#"<aside class="region region--sidebar page-layout__sidebar" aria-label="Sidebar">"#
        ));
        assert!(page.contains(r#"<aside class="region region--sidebar_second page-layout__sidebar" aria-label="Second sidebar">"#));
        assert!(page.contains(
            r#"<nav class="region region--navigation container" aria-label="Navigation">"#
        ));
        assert!(
            page.contains(r#"<section class="region region--hero container" aria-label="Hero">"#)
        );
        assert_eq!(page.matches("<header ").count(), 1, "one banner");
        assert_eq!(page.matches("<footer ").count(), 1, "one contentinfo");
        // The footer rows are inside that one footer.
        let footer = &page[page.find("<footer ").unwrap()..];
        for name in ["footer_top", "footer", "footer_bottom"] {
            assert!(
                footer.contains(&format!("region--{name}")),
                "{name} in footer"
            );
        }
        // Two sidebars follow the content in the document, so they stack
        // after it on a narrow screen.
        let main = page.find("page-layout__main").unwrap();
        assert!(page.find("region--sidebar ").unwrap() > main);
        assert!(page.find("region--sidebar_second").unwrap() > main);
    });
}

/// A region with no tile emits nothing.
#[test]
fn an_empty_region_emits_no_markup() {
    run_test(async {
        let app = app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        use_theme(app, "promoplus").await;
        let page = get(app, "", "/").await;
        for name in ["promo", "sidebar_third"] {
            assert!(
                !page.contains(&format!("region--{name}")),
                "{name} is empty"
            );
        }
    });
}

/// A child theme inherits its base's added regions, adds its own, and both
/// are offered by the tile form and drawn.
#[test]
fn a_child_themes_added_regions_are_offered_and_render() {
    run_test(async {
        let app = app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        let themes = registry::discover(&[themes_dir()]);
        let plus = themes
            .iter()
            .find(|t| t.machine_name == "promoplus")
            .unwrap();
        let names: Vec<&str> = plus.regions.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            &names[..13],
            standard()
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(&names[13..], ["promo", "sidebar_third"]);

        use_theme(app, "promoplus").await;
        let (promo, third) = (marker("promo"), marker("sidebarthird"));
        tile_in(app, "promo", &promo).await;
        tile_in(app, "sidebar_third", &third).await;
        let page = get(app, "", "/").await;
        assert!(page.contains(&promo) && page.contains(&third));
        assert!(page.contains(r#"aria-label="Promo strip""#));
        assert!(page.contains(r#"aria-label="Third sidebar""#));

        let cookies = admin_cookies(app).await;
        let form = get(app, &cookies, "/admin/structure/tiles/add").await;
        for value in ["promo", "sidebar_third", "top_bar", "sidebar_second"] {
            assert!(
                form.contains(&format!(r#"value="{value}""#)),
                "the form offers {value}"
            );
        }
    });
}

/// The tile form offers the active theme's regions, by label, and no others.
#[test]
fn the_tile_form_lists_the_active_themes_regions() {
    run_test(async {
        let app = app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        use_theme(app, "stock").await;
        let cookies = admin_cookies(app).await;
        let form = get(app, &cookies, "/admin/structure/tiles/add").await;
        for (name, label, _) in STANDARD {
            assert!(form.contains(&format!(r#"value="{name}""#)), "{name}");
            assert!(form.contains(label), "{label}");
        }
        assert!(
            !form.contains(r#"value="promo""#),
            "stock does not declare promo"
        );
    });
}

/// A tile in a region the new theme lacks is kept, flagged on the tiles
/// page, and drawn again when a theme that declares the region returns.
#[test]
fn a_tile_survives_a_theme_switch() {
    run_test(async {
        let app = app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        let m = marker("promo");
        tile_in(app, "promo", &m).await;
        let cookies = admin_cookies(app).await;

        use_theme(app, "promo").await;
        assert!(get(app, "", "/").await.contains(&m));

        use_theme(app, "stock").await;
        assert!(!get(app, "", "/").await.contains(&m), "not shown by stock");
        let stored = Tile::find_by_machine_name(&app.db, &m)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.region, "promo", "the placement is kept");
        let listing = get(app, &cookies, "/admin/structure/tiles").await;
        assert!(listing.contains("Not shown by this theme"));
        let edit = get(
            app,
            &cookies,
            &format!("/admin/structure/tiles/{}/edit", stored.id),
        )
        .await;
        assert!(
            edit.contains("not shown by this theme"),
            "editing keeps the region"
        );

        use_theme(app, "promo").await;
        assert!(get(app, "", "/").await.contains(&m), "back again");
    });
}

/// Sign in as a new administrator, removed when the test ends.
async fn admin_cookies(app: &'static TestApp) -> String {
    let name = format!("rgadmin{}", Uuid::now_v7().simple());
    let cookies = app
        .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(name)
            .execute(&pool)
            .await;
    });
    cookies
}
