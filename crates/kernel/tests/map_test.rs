#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Maps (B627, `docs/design/display.md`, "Maps"): only a page that has a map
//! may load tiles from the tile server, and that stays true when the page
//! comes from the page cache.
//!
//! A page has a map when it draws the `map` look (an item page here) or when
//! a plugin's page writes the map markup (`plugins/test_plugin_api`,
//! `/tpa/map`). Such a page attaches the map module, Leaflet's stylesheet and
//! the tile server the kernel names, and its policy's `img-src` gains the
//! tile server's origin; every other page gains none of them.
//!
//! Requires Postgres + Redis and the fixture `.wasm` built into
//! `plugins/test_plugin_api/` (`./scripts/ci-build-plugins.sh`).

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::{TestApp, run_test};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

const PLUGIN: &str = "test_plugin_api";
const HOST: &str = "map-test.test";
const TILES: &str = "https://tile.openstreetmap.org";
const IMG_SRC_MAP: &str = "img-src 'self' data: https://tile.openstreetmap.org;";
const IMG_SRC_PLAIN: &str = "img-src 'self' data:;";

/// Maintenance mode answers every page 503: held shared, as the page cache
/// tests do.
static MAINTENANCE: common::SiteLock = common::SiteLock::new("maintenance_mode");

/// The fixture plugin's status, which every target using it turns on and
/// off again: one turn at a time across them all (`plugin_api_test`). An app
/// reads which plugins are enabled once, as it is built, and keeps what it
/// read, so a turn here is only as long as one build (see [`with_plugin`]):
/// the tests then run beside each other on the apps they built.
static PLUGIN_API: common::SiteLock = common::SiteLock::new("plugin:test_plugin_api:status");

/// Every change this process makes to the lens registry, one at a time: an
/// app's build, which loads the stored lenses, and a lens saved or deleted.
///
/// The registry is one for the process, and a load reads every stored lens
/// and then replaces the registry with what it read, so two loads at once
/// can end with the older read in place: a lens saved meanwhile is then
/// missing and its type draws the generated default, with no map. The tests
/// run beside each other, so their loads are taken in turn here. The cache
/// generation watchers load too, after a lens change anywhere; [`types`]
/// waits for every watcher to have acted on its own change, after which a
/// watcher's load reads a database that already holds the lens.
static LENSES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The app with the kernel's tile settings, built by the first test that
/// asks for it and shared by every test that needs no other settings.
static DEFAULT_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The app with maps turned off for the install, shared the same way.
static MAPS_OFF_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// The shared app: the page cache on, the fixture plugin loaded and the
/// kernel's tile settings. Holds maintenance mode shared until the test's
/// cleanups have run.
async fn app() -> &'static TestApp {
    shared(&DEFAULT_APP, |_| {}).await
}

/// The shared app with maps turned off, as [`app`]'s otherwise.
async fn maps_off_app() -> &'static TestApp {
    shared(&MAPS_OFF_APP, |config| config.runtime.map_tiles = None).await
}

/// The app in `cell`, built with `customize` by the first test to ask.
/// Holds maintenance mode shared as [`app`] does.
async fn shared(
    cell: &'static std::sync::OnceLock<TestApp>,
    customize: fn(&mut trovato_kernel::config::Config),
) -> &'static TestApp {
    MAINTENANCE.hold_shared().await;
    cell.get_or_init(|| with_plugin(customize))
}

/// An app of the test's own with `customize` applied, as [`app`]'s
/// otherwise, its pool closed when the test ends. Holds maintenance mode
/// shared as [`app`] does.
async fn own_app(
    customize: impl FnOnce(&mut trovato_kernel::config::Config) + Send + 'static,
) -> TestApp {
    MAINTENANCE.hold_shared().await;
    let app = with_plugin(customize);
    // The app keeps background tasks holding its pool: closed at the end.
    let app_pool = app.db.clone();
    common::defer_cleanup(move || async move {
        app_pool.close().await;
    });
    app
}

/// [`build`] with the fixture plugin among the app's plugins, in one turn of
/// [`PLUGIN_API`]: the plugin is turned on, the app built (which lists the
/// enabled plugins, loads them and keeps that set), and the plugin turned
/// off again, so no other target finds it on.
///
/// The turn runs on a thread of its own and the build on another, whose
/// join catches a build that panics, as the spawn's result catches a thread
/// that could not start: the plugin is turned off again then too, and the
/// panic goes on to the test.
fn with_plugin(
    customize: impl FnOnce(&mut trovato_kernel::config::Config) + Send + 'static,
) -> TestApp {
    let handle = common::shared_runtime_handle();
    let outcome = std::thread::spawn(move || {
        let build_on = handle.clone();
        handle.block_on(PLUGIN_API.hold_while(async move {
            trovato_test_utils::env::load_dotenv();
            let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
            common::ensure_database_migrated(&database_url).await;
            let pool = sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .connect(&database_url)
                .await
                .expect("failed to connect for fixture setup");
            // Installs the plugin enabled, or enables it again.
            trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
                .await
                .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
            let built = match std::thread::Builder::new()
                .spawn(move || build_on.block_on(build(customize)))
            {
                Ok(thread) => thread.join(),
                Err(e) => Err(Box::new(format!("could not start the build's thread: {e}"))
                    as Box<dyn std::any::Any + Send>),
            };
            sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
                .bind(PLUGIN)
                .execute(&pool)
                .await
                .expect("turn the fixture plugin off again");
            pool.close().await;
            built
        }))
    })
    .join();
    match outcome {
        Ok(Ok(app)) => app,
        Ok(Err(panic)) | Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// An app over the shared database and Redis with the page cache on and
/// `customize` applied, built in a turn of [`LENSES`].
async fn build(customize: impl FnOnce(&mut trovato_kernel::config::Config)) -> TestApp {
    let _lenses = LENSES.lock().await;
    TestApp::with_config(|config| {
        config.database_max_connections = 4;
        config.runtime.page_cache.ttl_secs = 300;
        config.runtime.edge_cache.max_age = 60;
        config.runtime.edge_cache.s_maxage = 600;
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
        customize(config);
    })
    .await
}

/// Two types this call owns, named for it alone, since the tests run at
/// once: places drawn with the `map` look in `full`, and a type with no map,
/// removed with their items when the test ends. Returns their names, the
/// places' first.
async fn types(app: &TestApp) -> (String, String) {
    let suffix = &Uuid::new_v4().simple().to_string()[..12];
    let place_type = format!("b627_place_{suffix}");
    let plain_type = format!("b627_plain_{suffix}");
    let fields = vec![
        FieldDefinition::new("field_lat", FieldType::Float),
        FieldDefinition::new("field_lon", FieldType::Float),
    ];
    for (item_type, label, fields) in [
        (&place_type, "Map place probe", fields.clone()),
        (&plain_type, "Map plain probe", Vec::new()),
    ] {
        app.cleanup_content_type_on_exit(item_type);
        let pool = app.db.clone();
        let owned = item_type.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                .bind(owned)
                .execute(&pool)
                .await;
        });
        app.state
            .content_types()
            .replace(
                item_type,
                label,
                None,
                serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() }),
            )
            .await
            .unwrap();
    }
    let pool = app.db.clone();
    let owned = place_type.clone();
    common::defer_cleanup(move || async move {
        let _lenses = LENSES.lock().await;
        let _ = trovato_kernel::display::store::delete(&pool, &owned, "full").await;
    });
    let lens: trovato_kernel::display::lens::LensConfig =
        serde_json::from_value(serde_json::json!({
            "fields": [
                { "field": "title" },
                { "field": "field_lat", "look": "map", "label": "hidden", "settings": {
                    "longitude_field": "field_lon", "zoom": 16,
                } },
            ],
        }))
        .expect("the places' lens");
    let lenses = LENSES.lock().await;
    trovato_kernel::display::store::save(&app.db, &place_type, "full", &lens, &fields)
        .await
        .unwrap()
        .expect("a valid lens");
    // Every watcher's load since the save has read it (see `LENSES`). A
    // bound for a hang, not a measure of time.
    assert!(
        trovato_kernel::cache::generation::settled(std::time::Duration::from_secs(120)).await,
        "the cache generation watchers did not act on the lens change"
    );
    drop(lenses);
    (place_type, plain_type)
}

async fn item(app: &TestApp, item_type: &str, title: &str, fields: serde_json::Value) -> Uuid {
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
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

/// An anonymous GET with the target's host; a fresh query string on an item
/// page so no earlier run's cache entry answers.
async fn get(app: &TestApp, path: &str) -> Response {
    app.request(
        Request::get(path)
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

fn unique(path: &str) -> String {
    format!("{path}?map={}", Uuid::now_v7().simple())
}

fn policy(response: &Response) -> String {
    response
        .headers()
        .get("content-security-policy")
        .expect("every page has a policy")
        .to_str()
        .unwrap()
        .to_string()
}

fn cache_marker(response: &Response) -> Option<String> {
    response
        .headers()
        .get("x-trovato-page-cache")
        .map(|v| v.to_str().unwrap().to_string())
}

/// The page's HTML, a slash Tera wrote as `&#x2F;` read back as `/`, as a
/// browser reads it, so an address is found however it was escaped.
async fn body(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

/// The styles of a list with its map.
const LIST_STYLES: &str = "/static/css/spreads/map.css?v=";

/// What a page with a map carries and a page without one does not.
fn assert_map_page(policy: &str, html: &str, what: &str) {
    assert!(policy.contains(IMG_SRC_MAP), "{what}: {policy}");
    for needle in [
        "<script type=\"module\" src=\"/static/js/behaviours/map.js?v=",
        "<script type=\"module\" src=\"/static/js/behaviours/open-in-maps.js?v=",
        "<link rel=\"stylesheet\" href=\"/static/vendor/leaflet/leaflet.css?v=",
        "<link rel=\"stylesheet\" href=\"/static/css/map.css?v=",
        "data-trovato-map-tiles data-leaflet=\"/static/vendor/leaflet/leaflet.js?v=",
        "data-behaviour=\"map\"",
    ] {
        assert!(html.contains(needle), "{what}: {needle} missing");
    }
}

fn assert_no_map(policy: &str, html: &str, what: &str) {
    assert!(policy.contains(IMG_SRC_PLAIN), "{what}: {policy}");
    assert!(!policy.contains(TILES), "{what}: {policy}");
    for needle in [
        "behaviours/map.js",
        "/static/css/map.css",
        "leaflet",
        "data-trovato-map-tiles",
        "tile.openstreetmap.org",
    ] {
        assert!(!html.contains(needle), "{what}: {needle} present");
    }
}

/// An item page drawing the `map` look may load tiles, rendered and from the
/// page cache alike; the same site's page without a map, and its front page,
/// may not.
#[test]
fn a_map_page_loads_tiles_rendered_and_from_the_page_cache() {
    run_test(async {
        let app = app().await;
        let (place_type, plain_type) = types(app).await;
        let place = item(
            app,
            &place_type,
            "Torre \"Grossa\" <b>& co</b>",
            serde_json::json!({ "field_lat": 43.4672, "field_lon": 11.0425 }),
        )
        .await;
        let plain = item(app, &plain_type, "No map here", serde_json::json!({})).await;

        let path = unique(&format!("/it/item/{place}"));
        let first = get(app, &path).await;
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(cache_marker(&first).as_deref(), Some("miss"));
        let first_policy = policy(&first);
        let first_body = body(first).await;
        assert_map_page(&first_policy, &first_body, "rendered");
        // The place's name is text: its markup and quotes are escaped.
        assert!(
            first_body.contains(
                "<span class=\"map__name\">Torre &quot;Grossa&quot; &lt;b&gt;&amp; co&lt;/b&gt;</span>"
            ),
            "the escaped name"
        );
        assert!(!first_body.contains("<b>& co</b>"));
        assert!(first_body.contains("data-lat=\"43.4672\" data-lon=\"11.0425\""));
        assert!(first_body.contains("data-zoom=\"16\""));

        let second = get(app, &path).await;
        assert_eq!(second.status(), StatusCode::OK);
        assert_eq!(cache_marker(&second).as_deref(), Some("hit"));
        let second_policy = policy(&second);
        assert_eq!(second_policy, first_policy);
        let second_body = body(second).await;
        assert_eq!(second_body, first_body);
        assert_map_page(&second_policy, &second_body, "from the page cache");

        let path = unique(&format!("/it/item/{plain}"));
        for round in ["rendered", "from the page cache"] {
            let response = get(app, &path).await;
            assert_eq!(response.status(), StatusCode::OK);
            let p = policy(&response);
            assert_no_map(
                &p,
                &body(response).await,
                &format!("a page without a map, {round}"),
            );
        }

        let front = get(app, "/").await;
        let p = policy(&front);
        assert_no_map(&p, &body(front).await, "the front page");
    });
}

/// A plugin's page holding the map markup gets the map behaviour, Leaflet's
/// stylesheet, the kernel's tile server and the tile origin; one without the
/// markup gets none of them, and neither does the map page answered as an
/// error.
#[test]
fn a_plugin_page_with_the_map_markup_loads_tiles_and_no_other_does() {
    run_test(async {
        let app = app().await;

        let map = get(app, "/tpa/map").await;
        assert_eq!(map.status(), StatusCode::OK);
        let p = policy(&map);
        let html = body(map).await;
        assert_map_page(&p, &html, "the plugin's map page");
        // The kernel's tile server, never one from the page.
        assert!(
            html.contains("data-url=\"https://tile.openstreetmap.org/{z}/{x}/{y}.png\""),
            "the tile server"
        );
        assert!(html.contains("Torre &quot;Grossa&quot; &lt;b&gt;viewpoint&lt;/b&gt;"));

        assert!(!html.contains(LIST_STYLES), "no cards, no styles for them");

        // Cards of the plugin's own tied to a map (B628,
        // `docs/design/display.md`, "A list with its map"): the one map
        // module, the cards' styles, the card without a place offering no
        // map, and the map and "Show on map" hidden until script runs.
        let cards = get(app, "/tpa/map?cards").await;
        assert_eq!(cards.status(), StatusCode::OK);
        let p = policy(&cards);
        let html = body(cards).await;
        assert_map_page(&p, &html, "the plugin's list with its map");
        assert!(html.contains(LIST_STYLES), "the cards' styles");
        for (needle, count) in [
            ("behaviours/map.js", 1),
            ("<div class=\"map-list\" data-map-list>", 1),
            ("data-map-card", 5),
            ("data-map-show hidden>", 4),
            (" data-lat=\"", 4),
            ("aria-label=\"Map: places to visit\" hidden></div>", 1),
        ] {
            assert_eq!(html.matches(needle).count(), count, "{needle}");
        }

        let plain = get(app, "/tpa/themed").await;
        assert_eq!(plain.status(), StatusCode::OK);
        let p = policy(&plain);
        assert_no_map(&p, &body(plain).await, "the plugin's page without a map");

        let missing = get(app, "/tpa/map?missing").await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        let p = policy(&missing);
        assert!(
            p.contains(IMG_SRC_PLAIN),
            "an error page loads no tiles: {p}"
        );
        assert!(!p.contains(TILES), "{p}");
    });
}

/// Markup that only looks like a map (in a comment, a script's text, another
/// attribute's value) makes no page with a map: no module, no stylesheet, no
/// tile server and no tile origin. Nor does the map markup on a plugin's
/// admin page, which draws no page behaviours: there it stays its list.
#[test]
fn text_that_only_looks_like_a_map_and_an_admin_page_load_no_tiles() {
    run_test(async {
        let app = app().await;

        let decoy = get(app, &unique("/tpa/map").replace("?map=", "?not-a-map&map=")).await;
        assert_eq!(decoy.status(), StatusCode::OK);
        let p = policy(&decoy);
        let html = body(decoy).await;
        assert!(
            html.contains("A title with markup in it."),
            "the decoy page"
        );
        assert_no_map(&p, &html, "a plugin's page naming a map only in text");

        let (_id, cookies) = common::user_holding(
            app,
            "b627admin",
            &["access administration pages", "write test notes"],
        )
        .await;
        let response = app
            .request_with_cookies(
                Request::get("/admin/tpa/dashboard?map")
                    .header(header::HOST, HOST)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let p = policy(&response);
        let html = body(response).await;
        assert!(
            html.contains("tpa-admin-content"),
            "the plugin's admin page"
        );
        assert!(
            html.contains("<span class=\"map__name\">Monteriggioni</span>"),
            "the list of places"
        );
        assert_no_map(&p, &html, "a plugin's admin page with the map markup");
    });
}

/// An item page cached with a map is not served once the tile settings
/// change: with maps turned off, the same address renders again, as a list
/// with no map module and no tile origin; with another server, it names that
/// one.
#[test]
fn a_cached_map_page_is_not_served_after_the_tile_settings_change() {
    run_test(async {
        let app = app().await;
        let (place_type, _) = types(app).await;
        let place = item(
            app,
            &place_type,
            "Monteriggioni",
            serde_json::json!({ "field_lat": 43.3896, "field_lon": 11.2235 }),
        )
        .await;
        let path = unique(&format!("/it/item/{place}"));
        let first = get(app, &path).await;
        assert_eq!(cache_marker(&first).as_deref(), Some("miss"));
        let second = get(app, &path).await;
        assert_eq!(cache_marker(&second).as_deref(), Some("hit"));
        let p = policy(&second);
        assert_map_page(&p, &body(second).await, "cached with maps on");

        let off = maps_off_app().await;
        let response = get(off, &path).await;
        assert_ne!(cache_marker(&response).as_deref(), Some("hit"));
        let p = policy(&response);
        let html = body(response).await;
        assert!(!p.contains(TILES), "{p}");
        assert!(!html.contains("behaviours/map.js"), "maps off");
        assert!(!html.contains("data-trovato-map-tiles"), "maps off");

        let other = own_app(|config| {
            let tiles = trovato_kernel::display::map::MapTiles::from_lookup(&|name| match name {
                "MAP_TILE_URL" => Some("https://tiles.example.org/{z}/{x}/{y}.png".to_string()),
                "MAP_TILE_ATTRIBUTION" => Some("Example tiles".to_string()),
                _ => None,
            })
            .unwrap();
            config.runtime.security_headers = config
                .runtime
                .security_headers
                .clone()
                .with_tile_origin(tiles.as_ref().map(|t| t.origin()));
            config.runtime.map_tiles = tiles;
        })
        .await;
        let response = get(&other, &path).await;
        assert_ne!(cache_marker(&response).as_deref(), Some("hit"));
        let p = policy(&response);
        let html = body(response).await;
        assert!(p.contains("https://tiles.example.org"), "{p}");
        assert!(!p.contains(TILES), "{p}");
        assert!(html.contains("data-url=\"https://tiles.example.org/{z}/{x}/{y}.png\""));
        assert!(html.contains("Example tiles"));
        assert!(!html.contains("tile.openstreetmap.org"));
    });
}

/// Maps switched off for the install: a page with a map shows its places
/// and their links, attaches no map module, stylesheet or tile server, and
/// loads no tiles.
#[test]
fn with_maps_off_a_map_page_shows_its_places_and_loads_no_tiles() {
    run_test(async {
        let app = maps_off_app().await;
        let map = get(app, "/tpa/map").await;
        assert_eq!(map.status(), StatusCode::OK);
        let p = policy(&map);
        let html = body(map).await;
        assert!(p.contains(IMG_SRC_PLAIN), "{p}");
        assert!(!p.contains(TILES), "{p}");
        assert!(!html.contains("behaviours/map.js"));
        assert!(!html.contains("leaflet"));
        assert!(!html.contains("data-trovato-map-tiles"));
        // The list and its menus are the page.
        assert!(html.contains("<span class=\"map__name\">Monteriggioni</span>"));
        assert!(html.contains("behaviours/open-in-maps.js"));
        assert!(html.contains("https://maps.apple.com/directions?destination=43.3896,11.2235"));

        // Cards tied to a map (B628) keep their styles and links, and the map
        // and "Show on map" stay hidden: nothing is there to show them.
        let html = body(get(app, "/tpa/map?cards").await).await;
        assert!(html.contains(LIST_STYLES), "the cards' styles");
        assert!(!html.contains("behaviours/map.js"));
        assert_eq!(html.matches("data-map-show hidden>").count(), 4);
        assert!(html.contains("role=\"list\"><li class=\"map-list__card\""));
    });
}

/// Italian for the words of a drive, as a translator would send them.
const ITALIAN_PO: &str = r#"
msgid ""
msgstr ""
"Language: it\n"

msgid "About {time} by car"
msgstr "Circa {time} in auto"

msgid "{hours} h {minutes} min"
msgstr "{hours} ore e {minutes} min"
"#;

/// B629: the `map` look writes a place's stored route and says its time in
/// the page's language, as text a visitor without script reads; a route the
/// viewer may not see is not in the page.
#[test]
fn the_look_carries_a_route_and_says_its_time_in_two_languages() {
    use trovato_kernel::content::field_limits::FieldLimits;
    run_test(async {
        // Building it loads the lens registry: in turn (see `LENSES`).
        let lenses = LENSES.lock().await;
        let shared = common::shared_app().await;
        drop(lenses);
        common::ensure_plugin_tables(shared, "trovato_locale");
        shared.ensure_plugin_enabled("trovato_locale").await;
        // An app of its own: one built before the locale plugin was turned on
        // has no translations.
        let app = own_app(|_| {}).await;
        let kind = format!("b629_{}", &Uuid::now_v7().simple().to_string()[20..]);
        app.cleanup_content_type_on_exit(&kind);
        let fields = vec![
            FieldDefinition::new("field_lat", FieldType::Float),
            FieldDefinition::new("field_lon", FieldType::Float),
            FieldDefinition::new("field_route", FieldType::TextLong),
            FieldDefinition::new("field_drive", FieldType::Integer),
        ];
        app.state
            .content_types()
            .create(
                &kind,
                "Route probe",
                None,
                serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() }),
            )
            .await
            .unwrap();
        let (pool, name) = (app.db.clone(), kind.clone());
        common::defer_cleanup(move || async move {
            let _lenses = LENSES.lock().await;
            let _ = trovato_kernel::display::store::delete(&pool, &name, "full").await;
        });
        let lens: trovato_kernel::display::lens::LensConfig =
            serde_json::from_value(serde_json::json!({ "fields": [
                { "field": "field_lat", "look": "map", "label": "hidden", "settings": {
                    "longitude_field": "field_lon",
                    "route_field": "field_route", "route_minutes_field": "field_drive",
                    "origin_latitude": 43.4703, "origin_longitude": 11.0436,
                } },
            ] }))
            .expect("the lens");
        let lenses = LENSES.lock().await;
        trovato_kernel::display::store::save(&app.db, &kind, "full", &lens, &fields)
            .await
            .unwrap()
            .expect("a valid lens");
        // As in `types`: every watcher's load has read the lens.
        assert!(
            trovato_kernel::cache::generation::settled(std::time::Duration::from_secs(120)).await,
            "the cache generation watchers did not act on the lens change"
        );
        drop(lenses);
        let place = item(
            &app,
            &kind,
            "Volterra",
            serde_json::json!({
                "field_lat": 43.4022, "field_lon": 10.8609, "field_drive": 70,
                "field_route": { "format": "plain_text", "value":
                    r#"{"type":"LineString","coordinates":[[11.0436,43.4703],[10.8609,43.4022]]}"# },
            }),
        )
        .await;
        let locale = app.state.locale().expect("a locale service").clone();
        let italian = trovato_kernel::i18n::po::parse(ITALIAN_PO).unwrap();
        locale.import_translations("it", &italian).await.unwrap();

        let english = body(get(&app, &unique(&format!("/item/{place}"))).await).await;
        let translated = body(get(&app, &unique(&format!("/it/item/{place}"))).await).await;
        app.state
            .content_types()
            .set_field_limits(
                &kind,
                &[(
                    "field_route".into(),
                    FieldLimits {
                        view: true,
                        edit: false,
                    },
                )],
            )
            .await
            .unwrap();
        let hidden = body(get(&app, &unique(&format!("/item/{place}"))).await).await;

        // Cleaned up before asserting, so no other test reads the words.
        sqlx::query("DELETE FROM locale_string WHERE language = 'it' AND source = ANY($1)")
            .bind(vec!["About {time} by car", "{hours} h {minutes} min"])
            .execute(&app.db)
            .await
            .unwrap();
        locale.clear_cache();

        for (html, time) in [
            (&english, "About 1 h 10 min by car"),
            (&translated, "Circa 1 ore e 10 min in auto"),
        ] {
            assert!(
                html.contains(&format!("<span class=\"map__time\">{time}</span>")),
                "{time}: {html}"
            );
            assert!(
                html.contains(
                    "data-route=\"{&quot;type&quot;:&quot;LineString&quot;,&quot;coordinates&quot;:\
                     [[11.0436,43.4703],[10.8609,43.4022]]}\" data-route-minutes=\"70\""
                ),
                "the route: {html}"
            );
            assert!(
                html.contains("data-origin-latitude=\"43.4703\" data-origin-longitude=\"11.0436\""),
                "the start: {html}"
            );
        }
        // The script says the time from the same table, in the page's language.
        assert!(
            translated.contains("<span data-s=\"About {time} by car\">Circa {time} in auto</span>")
        );
        assert!(!hidden.contains("data-route"), "a hidden route: {hidden}");
        assert!(!hidden.contains("LineString"), "a hidden route: {hidden}");
        assert!(hidden.contains("data-lat=\"43.4022\""), "its place stays");
    });
}
