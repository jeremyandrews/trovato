// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Tiles as items (BG15 part 13): the kind `tile` (code 6), the eight tile
//! types, rendering a tile item, its access rule, its field checks and its
//! stage refusal. Its absence from every listing, feed, search, Pagefind
//! document, sitemap and dashboard count is `item_kinds_listing_test`'s, which
//! seeds a tile type beside the other kinds and counts content beside it.
//!
//! A tile item draws what a tile of the same settings draws: each rendering
//! test compares the item with a `Tile` held in memory, drawn as a page draws
//! its tiles (`TileService::render_regions`), byte for byte.
//!
//! Every item, type and user a test makes is its own, named for it, and
//! removed when the test ends.

mod common;

use std::collections::HashMap;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::own_site::{host_app, own_site};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::Tile;
use trovato_kernel::models::{CreateItem, Item, UpdateItem};
use trovato_kernel::services::tile::{
    TileAssets, TilePlacement, TileRenderContext, render_tile_item_html,
};
use trovato_kernel::tap::UserContext;
use trovato_sdk::host_errors::ERR_ITEM_INVALID_FIELDS;
use uuid::Uuid;

/// The tile types the migration seeds, with the renderer each names.
const TYPES: [(&str, &str); 8] = [
    ("basic", "text"),
    ("menu", "menu"),
    ("gather_query", "gather"),
    ("language_switcher", "language_switcher"),
    ("user_login", "user_login"),
    ("search_form", "search_form"),
    ("section_menu", "section_menu"),
    ("chat", "chat"),
];

fn stamp() -> String {
    format!("t{}", Uuid::now_v7().simple())
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// Remove an item when the test ends.
fn forget_item(app: &TestApp, id: Uuid) {
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
}

/// An update that changes nothing, for `..no_change()`.
fn no_change() -> UpdateItem {
    UpdateItem {
        title: None,
        status: None,
        promote: None,
        sticky: None,
        fields: None,
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    }
}

fn create_input(item_type: &str, title: &str, fields: Value) -> CreateItem {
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
        log: Some("tile items test".to_string()),
    }
}

/// A published tile item of `item_type` on Live, made by the administrator.
async fn tile_item(app: &TestApp, item_type: &str, title: &str, fields: Value) -> Item {
    let item = app
        .state
        .items()
        .create(create_input(item_type, title, fields), &admin())
        .await
        .unwrap_or_else(|e| panic!("create a {item_type} tile item: {e:#}"));
    forget_item(app, item.id);
    item
}

/// A `Tile` held in memory only, as `render_regions` draws it.
fn legacy_tile(id: Uuid, machine_name: &str, label: &str, tile_type: &str, config: Value) -> Tile {
    Tile {
        id,
        machine_name: machine_name.to_string(),
        label: label.to_string(),
        region: "sidebar".to_string(),
        tile_type: tile_type.to_string(),
        config,
        visibility: json!({}),
        weight: 0,
        status: 1,
        plugin: "core".to_string(),
        stage_id: LIVE_STAGE_ID,
        created: 0,
        changed: 0,
        fields: None,
        placed: None,
    }
}

/// What one page knows when a tile is drawn on it.
struct Page<'a> {
    viewer: &'a UserContext,
    path: &'a str,
    headings: Option<&'a [trovato_kernel::content::headings::Heading]>,
    route_args: Option<&'a HashMap<String, String>>,
}

/// Draw `legacy` as today's tiles are drawn, and `item` placed where it is,
/// on one page for one viewer, with one session: the two HTML strings.
async fn draw_both(
    app: &TestApp,
    page: &Page<'_>,
    legacy: &Tile,
    item: &Item,
) -> (Option<String>, Option<String>) {
    let session = tower_sessions::Session::new(
        None,
        std::sync::Arc::new(tower_sessions::MemoryStore::default()),
        None,
    );
    let roles = trovato_kernel::services::tile::viewer_roles(page.viewer);
    let page_root = json!({});
    // Menus with links, so a menu tile, a standard display and a docs display
    // (the docs menu links to the page the tests draw on) have something to
    // draw.
    let link = |title: &str, path: &str| trovato_kernel::menu::MenuTreeLink {
        title: title.to_string(),
        path: path.to_string(),
        active: false,
        children: Vec::new(),
    };
    let menus: std::collections::BTreeMap<String, Vec<trovato_kernel::menu::MenuTreeLink>> = [
        (
            "footer".to_string(),
            vec![link("About", "/about"), link("Contact", "/contact")],
        ),
        (
            "social".to_string(),
            vec![link("Mastodon", "https://social.example/@site")],
        ),
        (
            "docs".to_string(),
            vec![
                link("Start", "/bg15n/start"),
                link("Guide", "/bg15n/page"),
                link("Next", "/bg15n/next"),
            ],
        ),
    ]
    .into_iter()
    .collect();
    let standard = Default::default();
    let assets = TileAssets::default();
    let render = TileRenderContext {
        state: &app.state,
        session: &session,
        viewer: page.viewer,
        language: "en",
        roles: &roles,
        menus_by_name: &menus,
        standard_menus: &standard,
        page_root: &page_root,
        current_path: page.path,
        translations: None,
        current_item: None,
        headings: page.headings,
        sections: None,
        route_args: page.route_args,
        visitor_chat: true,
        assets: &assets,
    };
    let regions = trovato_kernel::theme::regions::standard();
    let today = app
        .state
        .tiles()
        .render_regions(
            &regions,
            std::slice::from_ref(legacy),
            &HashMap::new(),
            page.path,
            &render,
        )
        .await
        .remove("sidebar");
    let placement = TilePlacement {
        id: legacy.id,
        machine_name: &legacy.machine_name,
        region: &legacy.region,
    };
    let drawn = render_tile_item_html(item, &placement, &render).await;
    (today, drawn)
}

/// A conference item for a gather tile to list, and the gather. A second
/// gather, the first's id with `_arg` after it, also filters on the route
/// argument `q`, which a tile passes on only with `route_args` (an argument
/// that is not there filters nothing).
async fn listed_gather(app: &TestApp, marker: &str) -> String {
    app.ensure_conference_type().await;
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                fields: Some(common::with_conference_dates(json!({}))),
                ..create_input("conference", &format!("Listed {marker}"), json!({}))
            },
            &admin(),
        )
        .await
        .expect("create a conference");
    forget_item(app, item.id);
    let query_id = format!("bg15n_{marker}");
    for (id, by_argument) in [(query_id.clone(), false), (format!("{query_id}_arg"), true)] {
        let mut filters = vec![json!({
            "exposed": false,
            "field": "title",
            "operator": "contains",
            "value": marker,
        })];
        if by_argument {
            filters.push(json!({
                "exposed": false,
                "field": "title",
                "operator": "contains",
                "value": { "url_arg": "q" },
            }));
        }
        let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(json!({
            "query_id": id,
            "label": format!("BG15n gather {id}"),
            "definition": {
                "base_table": "item",
                "item_type": "conference",
                "filters": filters,
                "sorts": [{ "field": "title", "direction": "asc", "nulls": null }],
                "stage_aware": true,
            },
            "display": {
                "format": "table",
                "items_per_page": 20,
                "canonical_url": format!("/bg15n-gather-{id}"),
            },
            "plugin": "core"
        }))
        .expect("a gather");
        app.state
            .gather()
            .register_query(query)
            .await
            .expect("register the gather");
        let state = app.state.clone();
        defer_cleanup(move || async move {
            let _ = state.gather().delete_query(&id).await;
        });
    }
    query_id
}

/// One case: a tile type, today's config for it, the tile item's fields for
/// the same settings, and whether it draws anything on the page it is drawn
/// on (`true` for every case but the ones whose renderer has nothing to
/// show, so equality is never two empty answers alone), and a label for a case
/// whose HTML another case's is compared with.
struct Case {
    tile_type: &'static str,
    item_type: &'static str,
    config: Value,
    fields: Value,
    draws: bool,
    label: &'static str,
}

fn cases(gather: &str) -> Vec<Case> {
    let case = |tile_type, item_type, config, fields| Case {
        tile_type,
        item_type,
        config,
        fields,
        draws: true,
        label: "",
    };
    let labelled = |label, config, fields| Case {
        label,
        ..case("gather_query", "gather_query", config, fields)
    };
    let by_argument = format!("{gather}_arg");
    vec![
        // `custom_html`: its body and format, and every title heading.
        case(
            "custom_html",
            "basic",
            json!({ "body": "<p>Hello <em>tiles</em></p><script>x</script>", "format": "full_html" }),
            json!({ "body": { "value": "<p>Hello <em>tiles</em></p><script>x</script>", "format": "full_html" } }),
        ),
        case(
            "custom_html",
            "basic",
            json!({ "body": "Plain *words*", "format": "plain_text", "title_heading": "h3" }),
            json!({ "body": { "value": "Plain *words*", "format": "plain_text" }, "title_heading": "h3" }),
        ),
        case(
            "custom_html",
            "basic",
            json!({ "body": "<p>Default format</p>", "title_heading": "none" }),
            json!({ "body": "<p>Default format</p>", "title_heading": "none" }),
        ),
        case(
            "custom_html",
            "basic",
            json!({ "body": "<p>Four</p>", "format": "filtered_html", "title_heading": "h4" }),
            json!({ "body": { "value": "<p>Four</p>", "format": "filtered_html" }, "title_heading": "h4" }),
        ),
        // `menu`: the menu it names, and a standard display.
        case(
            "menu",
            "menu",
            json!({ "menu_name": "footer", "title_heading": "h3" }),
            json!({ "menu": "footer", "title_heading": "h3" }),
        ),
        case(
            "menu",
            "menu",
            json!({ "menu_name": "social", "display": "social_nav" }),
            json!({ "menu": "social", "display": "social_nav" }),
        ),
        // The documentation displays: a tree and a pager of the menu that links
        // to the page, and the page's own headings.
        case(
            "menu",
            "menu",
            json!({ "menu_name": "docs", "display": "docs_tree" }),
            json!({ "menu": "docs", "display": "docs_tree" }),
        ),
        case(
            "menu",
            "menu",
            json!({ "menu_name": "docs", "display": "docs_pager", "title_heading": "h3" }),
            json!({ "menu": "docs", "display": "docs_pager", "title_heading": "h3" }),
        ),
        case(
            "menu",
            "menu",
            json!({ "menu_name": "docs", "display": "page_contents" }),
            json!({ "menu": "docs", "display": "page_contents" }),
        ),
        // `gather_query`: its gather, count, route arguments, title rule and
        // display overrides.
        case(
            "gather_query",
            "gather_query",
            json!({ "query_id": gather, "items": 3, "title_heading": "h4" }),
            json!({ "gather": gather, "items": 3, "title_heading": "h4" }),
        ),
        case(
            "gather_query",
            "gather_query",
            json!({
                "query_id": gather, "items": 50, "route_args": true,
                "hide_title_when_empty": true, "offset": 0,
                "spread": { "name": "list" }, "row": { "lens": "teaser" },
            }),
            json!({
                "gather": gather, "items": 50, "route_args": true,
                "hide_title_when_empty": true, "offset": 0,
                "spread": "{\"name\":\"list\"}", "row": "{\"lens\":\"teaser\"}",
            }),
        ),
        // Settings whose effect shows: a row skipped leaves the gather empty,
        // which hides the title only when the tile says so, and the route
        // argument `q` (which matches no row) filters only with `route_args`.
        labelled(
            "listed",
            json!({ "query_id": gather, "hide_title_when_empty": true }),
            json!({ "gather": gather, "hide_title_when_empty": true }),
        ),
        labelled(
            "skipped, title hidden",
            json!({ "query_id": gather, "offset": 1, "hide_title_when_empty": true }),
            json!({ "gather": gather, "offset": 1, "hide_title_when_empty": true }),
        ),
        labelled(
            "skipped, title shown",
            json!({ "query_id": gather, "offset": 1 }),
            json!({ "gather": gather, "offset": 1 }),
        ),
        labelled(
            "by argument",
            json!({ "query_id": by_argument, "route_args": true }),
            json!({ "gather": by_argument, "route_args": true }),
        ),
        labelled(
            "not by argument",
            json!({ "query_id": by_argument }),
            json!({ "gather": by_argument }),
        ),
        // `language_switcher`: every language, or the ones it chooses.
        case(
            "language_switcher",
            "language_switcher",
            json!({}),
            json!({}),
        ),
        case(
            "language_switcher",
            "language_switcher",
            json!({ "languages": ["en", "it"], "title_heading": "h3" }),
            json!({ "languages": ["en", "it"], "title_heading": "h3" }),
        ),
        // `user_login`, `search_form`, `section_menu`, `chat`.
        case(
            "user_login",
            "user_login",
            json!({ "title_heading": "h3" }),
            json!({ "title_heading": "h3" }),
        ),
        case(
            "search_form",
            "search_form",
            json!({ "label": "Find it", "placeholder": "Words here" }),
            json!({ "search_label": "Find it", "search_placeholder": "Words here" }),
        ),
        case("search_form", "search_form", json!({}), json!({})),
        case(
            "section_menu",
            "section_menu",
            json!({ "max_level": 3, "min_sections": 2 }),
            json!({ "max_level": 3, "min_sections": 2 }),
        ),
        Case {
            draws: false,
            ..case(
                "section_menu",
                "section_menu",
                json!({ "min_sections": 4 }),
                json!({ "min_sections": 4 }),
            )
        },
        case("chat", "chat", json!({}), json!({})),
    ]
}

/// One tile item of each of the eight types, with each config key set,
/// draws byte for byte what a `Tile` with the same config draws, for
/// an anonymous visitor and for a signed in person.
#[test]
fn a_tile_item_draws_what_the_same_tile_draws() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let gather = listed_gather(app, &marker).await;
        let headings: Vec<trovato_kernel::content::headings::Heading> =
            [(2, "one", "One"), (3, "one-a", "One A"), (2, "two", "Two")]
                .into_iter()
                .map(
                    |(level, id, text)| trovato_kernel::content::headings::Heading {
                        level,
                        id: id.to_string(),
                        text: text.to_string(),
                        given: false,
                    },
                )
                .collect();
        // A route argument no listed row's title holds.
        let route_args = HashMap::from([("q".to_string(), "Elsewhere".to_string())]);
        let anonymous = UserContext::anonymous();
        let member = UserContext::authenticated(Uuid::now_v7(), vec!["access content".into()]);
        let mut seen_types = std::collections::BTreeSet::new();
        let mut labelled: HashMap<&str, Option<String>> = HashMap::new();
        for (n, case) in cases(&gather).into_iter().enumerate() {
            let title = format!("Tile {n} {marker}");
            let item = tile_item(app, case.item_type, &title, case.fields.clone()).await;
            let legacy = legacy_tile(
                Uuid::now_v7(),
                &format!("bg15n_{n}_{}", &marker[1..12]),
                &title,
                case.tile_type,
                case.config.clone(),
            );
            for viewer in [&anonymous, &member] {
                let page = Page {
                    viewer,
                    path: "/bg15n/page",
                    headings: Some(&headings),
                    route_args: Some(&route_args),
                };
                let (today, drawn) = draw_both(app, &page, &legacy, &item).await;
                assert_eq!(
                    drawn.as_deref().map(per_render),
                    today.as_deref().map(per_render),
                    "{} with {} for {:?}",
                    case.item_type,
                    case.config,
                    viewer.authenticated
                );
                // A login tile shows to a visitor who is not signed in alone.
                let shows = case.draws && !(case.tile_type == "user_login" && viewer.authenticated);
                assert_eq!(
                    today.is_some(),
                    shows,
                    "{} with {}: {today:?}",
                    case.tile_type,
                    case.config
                );
                // The member, who holds `access content`, sees the listed row.
                if !case.label.is_empty() && viewer.authenticated {
                    labelled.insert(case.label, today);
                }
            }
            seen_types.insert(case.item_type);
        }
        assert_eq!(seen_types.len(), 8, "every tile type is drawn");
        // Each of these settings changes what is drawn, so the comparisons above
        // would see a tile item that dropped it.
        let html = |label: &str| labelled[label].clone().unwrap_or_default();
        let title = ">Tile ";
        assert!(
            html("listed").contains(&format!("Listed {marker}")),
            "{}",
            html("listed")
        );
        assert!(!html("skipped, title hidden").contains(&format!("Listed {marker}")));
        assert!(
            !html("skipped, title hidden").contains(title),
            "{}",
            html("skipped, title hidden")
        );
        assert!(
            html("skipped, title shown").contains(title),
            "{}",
            html("skipped, title shown")
        );
        assert!(!html("by argument").contains(&format!("Listed {marker}")));
        assert!(html("not by argument").contains(&format!("Listed {marker}")));
    });
}

/// An unpublished tile item, or an item of another kind, draws nothing.
#[test]
fn only_a_published_tile_item_is_drawn() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let mut item = tile_item(app, "basic", &marker, json!({ "body": "<p>Hi</p>" })).await;
        let legacy = legacy_tile(
            Uuid::now_v7(),
            "bg15n_pub",
            &marker,
            "custom_html",
            json!({ "body": "<p>Hi</p>" }),
        );
        let viewer = admin();
        let page = Page {
            viewer: &viewer,
            path: "/",
            headings: None,
            route_args: None,
        };
        let (today, drawn) = draw_both(app, &page, &legacy, &item).await;
        assert!(drawn.is_some() && drawn == today, "{drawn:?}");
        item.status = 0;
        assert_eq!(draw_both(app, &page, &legacy, &item).await.1, None);
        item.status = 1;
        item.kind = 0;
        assert_eq!(draw_both(app, &page, &legacy, &item).await.1, None);
    });
}

/// The kind is registered once, code 6 and not searchable, and each of the
/// eight types names its renderer and has no page.
#[test]
fn the_kind_and_the_eight_types_are_installed() {
    run_test(async {
        let app = shared_app().await;
        let kind: (i16, bool) =
            sqlx::query_as("SELECT code, searchable FROM item_kind WHERE name = 'tile'")
                .fetch_one(&app.db)
                .await
                .expect("the tile kind");
        assert_eq!(kind, (6, false));
        for (name, renderer) in TYPES {
            let row: (String, Value) =
                sqlx::query_as("SELECT kind, settings FROM item_type WHERE type = $1")
                    .bind(name)
                    .fetch_one(&app.db)
                    .await
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(row.0, "tile", "{name}");
            assert_eq!(row.1["tile"]["renderer"], renderer, "{name}");
            assert_eq!(row.1["has_page"], false, "{name}");
            let fields: Vec<&str> = row.1["fields"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["field_name"].as_str().unwrap())
                .collect();
            assert!(fields.contains(&"title_heading"), "{name}: {fields:?}");
        }
        // No tile type is offered as a content type.
        let listed: Vec<String> = app
            .state
            .content_types()
            .list()
            .into_iter()
            .map(|t| t.machine_name)
            .collect();
        for (name, _) in TYPES {
            assert!(!listed.iter().any(|t| t == name), "{name} is listed");
        }
    });
}

/// GET with the session `cookies`, the status and the body.
async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let mut request = Request::builder().method("GET").uri(uri);
    if !cookies.is_empty() {
        request = request.header("cookie", cookies);
    }
    let response = app.request(request.body(Body::empty()).unwrap()).await;
    let status = response.status();
    let body = to_bytes(response.into_body(), 4_000_000).await.unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// Outside rendering, a tile item is refused through the JSON API, MCP and
/// the item service to a holder of `access content` and of `view any
/// content`, and returned to who may open the tile screens here: on the
/// network host a holder of `administer site`, and not of `administer site
/// tiles`, which opens a hosted site's own screens on its own host alone.
#[test]
fn a_tile_item_is_seen_outside_rendering_only_by_who_manages_tiles() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let item = tile_item(app, "basic", &marker, json!({ "body": "<p>Secret</p>" })).await;
        let api = format!("/api/v1/item/{}", item.id);

        for (perms, sees) in [
            (vec!["access content"], false),
            (vec!["access content", "view any content"], false),
            (vec!["access content", "administer content"], false),
            (vec!["access content", "administer site tiles"], false),
            (vec!["access content", "administer site"], true),
        ] {
            let (user, cookies) = common::user_holding(app, "bg15n", &perms).await;
            let (status, body) = get(app, &cookies, &api).await;
            assert_eq!(
                status == StatusCode::OK,
                sees,
                "JSON API for {perms:?}: {status} {body}"
            );
            if sees {
                assert!(body.contains(&marker), "{body}");
            }
            let token = common::tool_token(app, user).await;
            let (status, body) =
                common::call_tool(app, &token, "item_get", json!({ "id": item.id })).await;
            assert_eq!(
                status == StatusCode::OK,
                sees,
                "MCP for {perms:?}: {status} {body}"
            );
            let viewer =
                UserContext::authenticated(user, perms.iter().map(|p| (*p).to_string()).collect());
            let read = app
                .state
                .items()
                .load_for_view_filtered(item.id, &viewer, "view")
                .await
                .unwrap();
            assert_eq!(read.is_some(), sees, "item service for {perms:?}");
        }
        // The anonymous visitor.
        let (status, _) = get(app, "", &api).await;
        assert_ne!(status, StatusCode::OK);
    });
}

/// The plugin call `item-api.get-item` answers `null` for a tile item to a
/// holder of `access content` or `view any content`, and the item to who
/// may open the tile screens here (on the network host, `administer site`).
#[test]
fn get_item_from_a_plugin_follows_the_tile_rule() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let item = tile_item(app, "basic", &marker, json!({ "body": "<p>Plugin</p>" })).await;
        for (perms, sees) in [
            (vec!["access content"], false),
            (vec!["access content", "view any content"], false),
            (vec!["access content", "administer site tiles"], false),
            (vec!["access content", "administer site"], true),
        ] {
            let user = UserContext::authenticated(
                Uuid::now_v7(),
                perms.iter().map(|p| (*p).to_string()).collect(),
            );
            let body = plugin_get_item(app, user, item.id).await;
            assert_eq!(body.contains(&marker), sees, "{perms:?}: {body}");
            if !sees {
                assert_eq!(body, "null", "{perms:?}");
            }
        }
    });
}

/// Call `item-api.get-item` for `id` from a probe module as `user`: what it
/// wrote.
async fn plugin_get_item(app: &TestApp, user: UserContext, id: Uuid) -> String {
    let (code, body) = plugin_call(app, user, "get-item", &id.to_string()).await;
    assert!(code > 0, "get-item answered {code}");
    body
}

/// Call the `item-api` function `function` with `payload` from a probe module
/// as `user`: the host's answer code, and what it wrote when that is a length.
async fn plugin_call(
    app: &TestApp,
    user: UserContext,
    function: &str,
    payload: &str,
) -> (i32, String) {
    use trovato_kernel::plugin::limits::ResourceLimits;
    use trovato_kernel::plugin::{DbPolicy, PluginState};
    use trovato_kernel::tap::{RequestServices, RequestState};
    use wasmtime::{Engine, Linker, Module, Store};

    let wat = format!(
        r#"
(module
  (import "trovato:kernel/item-api" "{function}"
    (func $call (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 8)
  (func (export "run") (param i32) (result i32)
    (call $call (i32.const 0) (local.get 0) (i32.const 8192) (i32.const 16384))))
"#
    );
    let engine = Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    trovato_kernel::host::register_all(&mut linker).expect("register host functions");
    let module = Module::new(&engine, &wat).expect("compile the probe");
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new());
    services.set_item_service(app.state.items());
    let state = PluginState::with_db_policy(
        RequestState::new(user, services),
        "bg15n_probe".to_string(),
        std::sync::Arc::new(DbPolicy::default()),
        ResourceLimits::default(),
    );
    let mut store = Store::new(&engine, state);
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("the probe instantiates");
    let memory = instance.get_memory(&mut store, "memory").unwrap();
    memory.write(&mut store, 0, payload.as_bytes()).unwrap();
    let run = instance
        .get_typed_func::<i32, i32>(&mut store, "run")
        .expect("run");
    let code = run
        .call_async(&mut store, i32::try_from(payload.len()).unwrap())
        .await
        .expect("run completes");
    let mut buf = vec![0u8; usize::try_from(code.max(0)).unwrap()];
    memory.read(&store, 8192, &mut buf).unwrap();
    (code, String::from_utf8_lossy(&buf).into_owned())
}

/// `/item/{id}` answers 404 for a tile item, whoever asks.
#[test]
fn a_tile_item_has_no_page() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let item = tile_item(app, "basic", &marker, json!({ "body": "<p>No page</p>" })).await;
        let page = format!("/item/{}", item.id);
        let (_, member) =
            common::user_holding(app, "bg15n-m", &["access content", "view any content"]).await;
        let (_, manager) =
            common::user_holding(app, "bg15n-t", &["access content", "administer site"]).await;
        let (_, admin_cookies) = common::owned_login(app, "bg15n-a", true).await;
        for cookies in [
            "",
            member.as_str(),
            manager.as_str(),
            admin_cookies.as_str(),
        ] {
            let (status, body) = get(app, cookies, &page).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
            assert!(!body.contains(&marker), "{body}");
        }
    });
}

/// A value a tile type refuses (a gather count of 51, a text format that
/// does not exist, in a list of one too, an offset no gather can skip) is
/// refused with a field error on every write path: the item service's create
/// and update, the MCP tools, a plugin's `save-item` and a translation. A
/// search field label longer than 255 characters, which the tile form stores,
/// is stored.
#[test]
fn a_bad_tile_value_is_refused_on_every_write_path() {
    run_test(async {
        let app = shared_app().await;
        // The translations below need the translation plugin's table.
        common::ensure_translation_table(app);
        let marker = stamp();
        let bad: [(&str, Value, &str); 6] = [
            ("gather_query", json!({ "items": 51 }), "items"),
            ("gather_query", json!({ "items": 0 }), "items"),
            (
                "basic",
                json!({ "body": { "value": "x", "format": "no_such_format" } }),
                "body",
            ),
            (
                "basic",
                json!({ "body": [{ "value": "x", "format": "no_such_format" }] }),
                "body",
            ),
            ("gather_query", json!({ "spread": "not json" }), "spread"),
            (
                "gather_query",
                json!({ "offset": 4_294_967_296_i64 }),
                "offset",
            ),
        ];
        let field_of = |e: &anyhow::Error| {
            e.downcast_ref::<trovato_kernel::content::InvalidFieldValues>()
                .map(|invalid| {
                    invalid
                        .0
                        .iter()
                        .map(|v| v.field.clone())
                        .collect::<Vec<_>>()
                })
        };
        for (item_type, fields, field) in &bad {
            // Create.
            let refused = app
                .state
                .items()
                .create(create_input(item_type, &marker, fields.clone()), &admin())
                .await
                .inspect(|item| forget_item(app, item.id))
                .expect_err("a bad value was stored");
            assert_eq!(
                field_of(&refused),
                Some(vec![(*field).to_string()]),
                "{fields}: {refused:#}"
            );
            // Update.
            let good = tile_item(app, item_type, &marker, json!({})).await;
            let refused = app
                .state
                .items()
                .update(
                    good.id,
                    UpdateItem {
                        fields: Some(fields.clone()),
                        ..no_change()
                    },
                    &admin(),
                )
                .await
                .expect_err("a bad value was stored on update");
            assert_eq!(
                field_of(&refused),
                Some(vec![(*field).to_string()]),
                "{fields}: {refused:#}"
            );
            let stored = |id: Uuid| {
                sqlx::query_scalar::<_, Value>("SELECT fields FROM item WHERE id = $1")
                    .bind(id)
                    .fetch_one(&app.db)
            };
            let before = stored(good.id).await.unwrap();
            // A plugin's `save-item`, creating and updating.
            let title = format!("Plugin {marker}");
            let (code, _) = plugin_call(
                app,
                admin(),
                "save-item",
                &json!({ "type": item_type, "title": title, "fields": fields }).to_string(),
            )
            .await;
            assert_eq!(code, ERR_ITEM_INVALID_FIELDS, "save-item create {fields}");
            let made: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE title = $1")
                .bind(&title)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(made, 0, "{fields}");
            let (code, _) = plugin_call(
                app,
                admin(),
                "save-item",
                &json!({ "id": good.id, "fields": fields }).to_string(),
            )
            .await;
            assert_eq!(code, ERR_ITEM_INVALID_FIELDS, "save-item update {fields}");
            // A translation.
            let refused = app
                .state
                .items()
                .translate(
                    good.id,
                    "it",
                    &format!("Tradotto {marker}"),
                    fields,
                    &admin(),
                )
                .await
                .expect_err("a bad translated value was stored");
            assert_eq!(
                field_of(&refused),
                Some(vec![(*field).to_string()]),
                "translation {fields}: {refused:#}"
            );
            let translated: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM item_translation WHERE item_id = $1")
                    .bind(good.id)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_eq!(translated, 0, "{fields}");
            assert_eq!(stored(good.id).await.unwrap(), before, "{fields}");
        }

        // A good value is stored, translated too, and a search field label
        // longer than 255 characters, which the tile form stores, is kept.
        let good = tile_item(app, "gather_query", &marker, json!({ "items": 50 })).await;
        app.state
            .items()
            .translate(
                good.id,
                "it",
                &format!("Tradotto {marker}"),
                &json!({ "items": 20 }),
                &admin(),
            )
            .await
            .expect("a good translated value is stored");
        let long = "L".repeat(300);
        let search = tile_item(
            app,
            "search_form",
            &marker,
            json!({ "search_label": long, "search_placeholder": long }),
        )
        .await;
        assert!(
            search.fields.to_string().contains(&long),
            "{}",
            search.fields
        );

        // The MCP tools, as a tile manager.
        let (user, _) =
            common::user_holding(app, "bg15n-w", &["access content", "administer site"]).await;
        let token = common::tool_token(app, user).await;
        let (status, body) = common::call_tool(
            app,
            &token,
            "item_create",
            json!({ "content_type": "gather_query", "title": marker, "fields": { "items": 51 } }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body.to_string().contains("items"), "{body}");
        let good = tile_item(app, "basic", &marker, json!({})).await;
        let (status, body) = common::call_tool(
            app,
            &token,
            "item_update",
            json!({ "id": good.id, "fields": { "body": { "value": "x", "format": "no_such_format" } } }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body.to_string().contains("body"), "{body}");
        // And a good value through the tool is stored.
        let (status, body) = common::call_tool(
            app,
            &token,
            "item_create",
            json!({ "content_type": "gather_query", "title": marker, "fields": { "items": 50 } }),
        )
        .await;
        assert!(status.is_success(), "{body}");
        if let Some(id) = body["id"].as_str().and_then(|s| s.parse().ok()) {
            forget_item(app, id);
        }
    });
}

/// A tile item is Live only: one created in a stage, or saved into one, is
/// refused, and nothing is written.
#[test]
fn a_tile_item_saved_in_a_stage_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let stage = common::create_test_stage(app, "bg15n").await;
        let refused = app
            .state
            .items()
            .create(
                CreateItem {
                    stage_id: Some(stage),
                    ..create_input("basic", &marker, json!({ "body": "<p>Staged</p>" }))
                },
                &admin(),
            )
            .await
            .expect_err("a tile item was made in a stage");
        assert!(
            refused
                .downcast_ref::<trovato_kernel::content::kind::LiveOnly>()
                .is_some_and(|r| r.kind == "tile"),
            "{refused:#}"
        );
        let item = tile_item(app, "basic", &marker, json!({ "body": "<p>Live</p>" })).await;
        let refused = app
            .state
            .items()
            .update(
                item.id,
                UpdateItem {
                    title: Some(format!("Moved {marker}")),
                    stage_id: Some(stage),
                    ..no_change()
                },
                &admin(),
            )
            .await
            .expect_err("a tile item was saved into a stage");
        assert!(
            refused
                .downcast_ref::<trovato_kernel::content::kind::LiveOnly>()
                .is_some_and(|r| r.kind == "tile"),
            "{refused:#}"
        );
        let stored: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(item.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, marker);
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_revision WHERE item_id = $1 AND title <> $2",
        )
        .bind(item.id)
        .bind(&marker)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(pending, 0, "a staged revision was written");
    });
}

/// A holder of content grants alone may neither create, edit nor delete a
/// tile item, nor may a holder of `administer site tiles` on the network
/// host; who may open the tile screens here (`administer site`) may do all
/// three.
#[test]
fn only_who_manages_tiles_writes_a_tile_item() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let editor = UserContext::authenticated(
            Uuid::now_v7(),
            vec![
                "access content".to_string(),
                "create content".to_string(),
                "create basic content".to_string(),
                "edit any content".to_string(),
                "delete any content".to_string(),
                "administer content".to_string(),
            ],
        );
        assert!(
            !app.state
                .items()
                .may_create_type("basic", &editor)
                .await
                .unwrap()
        );
        assert!(
            app.state
                .items()
                .create(create_input("basic", &marker, json!({})), &editor)
                .await
                .is_err()
        );
        let item = tile_item(app, "basic", &marker, json!({})).await;
        let edit = UpdateItem {
            title: Some(format!("Edited {marker}")),
            ..no_change()
        };
        assert!(
            app.state
                .items()
                .update(item.id, edit.clone(), &editor)
                .await
                .is_err()
        );
        assert!(app.state.items().delete(item.id, &editor).await.is_err());

        // `administer site tiles` opens a hosted site's own tile screens on its
        // own host, not the network's.
        let elsewhere = UserContext::authenticated(
            Uuid::now_v7(),
            vec![
                "administer site tiles".to_string(),
                "access content".to_string(),
                "publish content".to_string(),
            ],
        );
        assert!(
            !app.state
                .items()
                .may_create_type("basic", &elsewhere)
                .await
                .unwrap()
        );
        assert!(
            app.state
                .items()
                .create(create_input("basic", &marker, json!({})), &elsewhere)
                .await
                .is_err()
        );
        assert!(
            app.state
                .items()
                .update(item.id, edit.clone(), &elsewhere)
                .await
                .is_err()
        );
        assert!(app.state.items().delete(item.id, &elsewhere).await.is_err());

        let (manager_id, _) = common::user_holding(
            app,
            "bg15n-mg",
            &["administer site", "access content", "publish content"],
        )
        .await;
        let manager = UserContext::authenticated(
            manager_id,
            vec![
                "administer site".to_string(),
                "access content".to_string(),
                "publish content".to_string(),
            ],
        );
        assert!(
            app.state
                .items()
                .may_create_type("basic", &manager)
                .await
                .unwrap()
        );
        let made = app
            .state
            .items()
            .create(
                CreateItem {
                    author_id: manager.id,
                    ..create_input("basic", &marker, json!({}))
                },
                &manager,
            )
            .await
            .expect("a tile manager makes a tile item");
        forget_item(app, made.id);
        app.state
            .items()
            .update(made.id, edit, &manager)
            .await
            .expect("a tile manager edits it")
            .expect("it is there");
        assert!(
            app.state
                .items()
                .delete(made.id, &manager)
                .await
                .expect("delete")
        );
    });
}

/// The owner of one site never gets another site's tile item: on site B it
/// is no item at all, whatever they hold. On site A's own host the tile
/// screens ask for `administer site tiles`, so its holder sees A's tile item
/// there and a holder of `administer site` alone does not.
#[test]
fn a_site_owner_never_gets_another_sites_tile_item() {
    run_test(async {
        let app = host_app();
        let a = own_site("bg15n-a").await;
        let b = own_site("bg15n-b").await;
        let marker = stamp();
        let item = a
            .within(async {
                app.state
                    .items()
                    .create(
                        create_input("basic", &marker, json!({ "body": "<p>A</p>" })),
                        &admin(),
                    )
                    .await
                    .expect("a tile item on site A")
            })
            .await;
        let owner = UserContext::authenticated(
            Uuid::now_v7(),
            vec![
                "administer site tiles".to_string(),
                "access content".to_string(),
                "administer site".to_string(),
            ],
        );
        let on_a = a
            .within(
                app.state
                    .items()
                    .load_for_view_filtered(item.id, &owner, "view"),
            )
            .await
            .unwrap();
        assert!(on_a.is_some(), "site A's manager sees it");
        let on_b = b
            .within(
                app.state
                    .items()
                    .load_for_view_filtered(item.id, &owner, "view"),
            )
            .await
            .unwrap();
        assert!(on_b.is_none(), "site B's owner got site A's tile item");
        for (perms, sees) in [
            (vec!["administer site tiles", "access content"], true),
            (vec!["administer site", "access content"], false),
            (vec!["access content", "view any content"], false),
        ] {
            let viewer = UserContext::authenticated(
                Uuid::now_v7(),
                perms.iter().map(|p| (*p).to_string()).collect(),
            );
            let read = a
                .within(
                    app.state
                        .items()
                        .load_for_view_filtered(item.id, &viewer, "view"),
                )
                .await
                .unwrap();
            assert_eq!(read.is_some(), sees, "on site A's host, {perms:?}");
            let may_create = a
                .within(app.state.items().may_create_type("basic", &viewer))
                .await
                .unwrap();
            assert_eq!(may_create, sees, "create on site A's host, {perms:?}");
        }
    });
}

/// `trovato generate --tiles N` writes N tile items, one of each type in
/// turn, the same rows for the same seed.
#[test]
fn generate_writes_the_same_tile_items_for_one_seed() {
    run_test(async {
        let mut sets = Vec::new();
        for name in ["bg15n_gen_a", "bg15n_gen_b"] {
            let db = trovato_test_utils::ScratchDb::create(name).await;
            let pool = db.pool();
            trovato_kernel::db::run_migrations(pool)
                .await
                .expect("migrate");
            sqlx::query(
                "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
                 VALUES ('blog', 'Blog', '', true, 'Title', 'core', '{\"fields\": []}')",
            )
            .execute(pool)
            .await
            .expect("the blog type");
            let options = trovato_kernel::generate::GenerateOptions {
                items: 2,
                comments: 0,
                tags: 2,
                users: 2,
                media: 0,
                menu_links: 0,
                tiles: 17,
                seed: 9,
                batch: 5,
                parallel: 2,
            };
            trovato_kernel::generate::generate(pool, &options, "bg15n-password-0", |_| {})
                .await
                .expect("generate");
            let rows: Vec<(Uuid, String, String, Value, i16, i16)> = sqlx::query_as(
                // Without the tiles of the standard menus, which the install places.
                "SELECT id, type, title, fields, status, kind FROM item \
                 WHERE kind = 6 AND id NOT IN (SELECT tile_id FROM tile_placement) ORDER BY id",
            )
            .fetch_all(pool)
            .await
            .unwrap();
            let revisions: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM item i JOIN item_revision r ON r.id = i.current_revision_id \
                 WHERE i.kind = 6 AND r.item_id = i.id \
                   AND i.id NOT IN (SELECT tile_id FROM tile_placement)",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(revisions, 17);
            sets.push(rows);
        }
        assert_eq!(sets[0].len(), 17);
        assert_eq!(sets[0], sets[1], "one seed, one site");
        let types: std::collections::BTreeSet<&str> =
            sets[0].iter().map(|r| r.1.as_str()).collect();
        assert_eq!(types.len(), 8, "{types:?}");
        assert!(sets[0].iter().all(|r| r.4 == 1));
    });
}

/// `html` with the two values a form gets afresh each time it is drawn, its
/// CSRF token and its build id, blanked: two draws of one login tile differ
/// in these alone, so the comparison of a login tile is of everything else.
fn per_render(html: &str) -> String {
    let fresh = regex::Regex::new(r#"name="(_token|_form_build_id)" value="[^"]*""#).unwrap();
    fresh
        .replace_all(html, r#"name="$1" value="""#)
        .into_owned()
}

/// A site's own tile type on the text renderer draws as itself: its class is
/// `tile--{type}`, its template would be `elements/tile--{type}.html`, and
/// its own fields go along to that template as `tile.fields`.
#[test]
fn a_tile_type_of_the_sites_own_draws_as_itself() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let name = format!("promo_{}", &marker[marker.len() - 12..]);
        let settings = json!({
            "has_page": false,
            "tile": { "renderer": "text" },
            "fields": [
                { "field_name": "body", "field_type": "TextLong", "label": "Body",
                  "required": false, "cardinality": 1, "settings": { "tile_value": "text_format" } },
                { "field_name": "tagline", "field_type": { "Text": { "max_length": 64 } },
                  "label": "Tagline", "required": false, "cardinality": 1, "settings": {} }
            ]
        });
        {
            let (pool, registry, name) = (
                app.db.clone(),
                std::sync::Arc::clone(app.state.content_types()),
                name.clone(),
            );
            defer_cleanup(move || async move {
                registry.invalidate(&name);
                let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                    .bind(&name)
                    .execute(&pool)
                    .await;
                let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                    .bind(&name)
                    .execute(&pool)
                    .await;
            });
        }
        trovato_kernel::models::ItemType::create(
            &app.db,
            trovato_kernel::models::CreateItemType {
                type_name: name.clone(),
                label: name.clone(),
                description: None,
                has_title: Some(true),
                title_label: Some("Title".to_string()),
                plugin: "core".to_string(),
                settings: Some(settings.clone()),
                kind: "tile".to_string(),
            },
        )
        .await
        .expect("a tile type of the site's own");
        app.state
            .content_types()
            .replace(&name, &name, None, settings)
            .await
            .expect("register it");
        let item = tile_item(
            app,
            &name,
            &marker,
            json!({ "body": { "value": "<p>Promo body</p>", "format": "filtered_html" }, "tagline": "Big news" }),
        )
        .await;
        let viewer = admin();
        let page = Page {
            viewer: &viewer,
            path: "/",
            headings: None,
            route_args: None,
        };
        let legacy = legacy_tile(
            Uuid::now_v7(),
            "bg15n_promo",
            &marker,
            "custom_html",
            json!({}),
        );
        let (_, drawn) = draw_both(app, &page, &legacy, &item).await;
        let drawn = drawn.expect("the promo tile draws");
        assert!(
            drawn.starts_with(&format!(
                "<div class=\"tile tile--{name} tile--bg15n_promo\" id=\"tile-bg15n_promo\">"
            )),
            "{drawn}"
        );
        assert!(drawn.contains("<p>Promo body</p>"), "{drawn}");

        // A type that names no renderer the kernel has is refused.
        let refused = trovato_kernel::models::ItemType::create(
            &app.db,
            trovato_kernel::models::CreateItemType {
                type_name: format!("{name}x"),
                label: name.clone(),
                description: None,
                has_title: Some(true),
                title_label: Some("Title".to_string()),
                plugin: "core".to_string(),
                settings: Some(json!({ "fields": [], "tile": { "renderer": "nope" } })),
                kind: "tile".to_string(),
            },
        )
        .await;
        assert!(
            refused.is_err(),
            "a tile type with no known renderer was made"
        );
    });
}
