#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A list with its map (B628, `docs/design/display.md`, "A list with its
//! map"): the `map` spread numbers its cards, ties each group's cards to a
//! map of their own, and says nothing of a place the viewer may not see.
//!
//! Every test registers its own gather over places of types it makes, whose
//! titles carry a unique marker, and reads the page back. Both are removed
//! when the test ends.
//!
//! Requires Postgres + Redis (the shared `TestApp`); the plugin page also
//! the fixture `.wasm` built into `plugins/test_plugin_api/`
//! (`./scripts/ci-build-plugins.sh`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::content::field_limits::FieldLimits;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

fn stamp() -> String {
    format!("m{}", Uuid::now_v7().simple())
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A place type of this test's own: a latitude, a longitude and a town.
/// With `limited`, an anonymous visitor may not see the latitude.
async fn place_type(app: &TestApp, limited: bool) -> String {
    let name = format!("b628_{}", &Uuid::now_v7().simple().to_string()[20..]);
    app.cleanup_content_type_on_exit(&name);
    let fields = vec![
        FieldDefinition::new("field_lat", FieldType::Float),
        FieldDefinition::new("field_lon", FieldType::Float),
        FieldDefinition::new("field_town", FieldType::Text { max_length: None }),
    ];
    let types = app.state.content_types();
    types
        .create(
            &name,
            "Map list probe",
            None,
            serde_json::json!({ "fields": serde_json::to_value(&fields).unwrap() }),
        )
        .await
        .expect("create the place type");
    if limited {
        let view = FieldLimits {
            view: true,
            edit: false,
        };
        types
            .set_field_limits(&name, &[("field_lat".into(), view)])
            .await
            .expect("limit the latitude");
    }
    name
}

/// A published place, removed when the test ends.
async fn place(app: &TestApp, item_type: &str, title: &str, fields: serde_json::Value) {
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
        .expect("create the place")
        .id;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM url_alias WHERE source = '/item/' || $1::text",
            "DELETE FROM item WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
}

fn at(lat: f64, lon: f64, town: &str) -> serde_json::Value {
    serde_json::json!({ "field_lat": lat, "field_lon": lon, "field_town": town })
}

/// A gather drawn through the `map` spread over the items whose title
/// carries `marker`, by title, `more` merged into its display.
async fn gather(app: &TestApp, marker: &str, more: serde_json::Value) -> String {
    let query_id = format!("map_{marker}");
    let mut display = serde_json::json!({
        "format": "list",
        "items_per_page": 20,
        "spread": { "name": "map", "settings": {
            "place_field": "field_lat", "longitude_field": "field_lon",
        } },
        "row": { "lens": "compact" },
    });
    for (key, value) in more.as_object().unwrap() {
        display[key] = value.clone();
    }
    let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(serde_json::json!({
        "query_id": query_id,
        "label": "Places <nearby>",
        "definition": {
            "base_table": "item",
            "filters": [{
                "exposed": false, "field": "title", "operator": "contains", "value": marker,
            }],
            "sorts": [{ "field": "title", "direction": "asc", "nulls": null }],
            "stage_aware": true,
        },
        "display": display,
        "plugin": "core"
    }))
    .expect("gather deserializes");
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register gather");
    let state = app.state.clone();
    let id = query_id.clone();
    defer_cleanup(move || async move {
        let _ = state.gather().delete_query(&id).await;
    });
    query_id
}

/// An anonymous page, `/` read as a browser reads it.
async fn get(app: &TestApp, path: &str) -> String {
    let response = app
        .request(Request::get(path).body(Body::empty()).unwrap())
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {path}");
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

/// One card as the page writes it.
#[derive(Debug, PartialEq)]
struct Card {
    /// `data-number`, what its pin shows.
    pin: Option<String>,
    /// The number printed on the card.
    printed: Option<String>,
    /// `data-lat,data-lon`.
    at: Option<String>,
    /// Whether it has a "Show on map" button.
    show: bool,
    /// Whether it has a directions menu.
    directions: bool,
}

/// The text between `from` and the next `to` in `html`.
fn between(html: &str, from: &str, to: &str) -> Option<String> {
    let start = html.find(from)? + from.len();
    let end = html[start..].find(to)? + start;
    Some(html[start..end].to_string())
}

/// The lists of a page, each the name of its map and its cards.
fn lists(html: &str) -> Vec<(String, Vec<Card>)> {
    html.split("data-map-list=\"\">")
        .skip(1)
        .map(|list| {
            let name = between(list, "aria-label=\"", "\"").unwrap_or_default();
            let cards = list
                .split("<li class=\"map-list__card\"")
                .skip(1)
                .map(|card| {
                    let tag = &card[..card.find('>').unwrap()];
                    let lat = between(tag, "data-lat=\"", "\"");
                    let lon = between(tag, "data-lon=\"", "\"");
                    Card {
                        pin: between(tag, "data-number=\"", "\""),
                        printed: between(card, "data-row-number=\"\">", "<"),
                        at: lat.zip(lon).map(|(a, b)| format!("{a},{b}")),
                        show: card.contains("data-map-show"),
                        directions: card.contains("data-behaviour=\"open_in_maps\""),
                    }
                })
                .collect();
            (name, cards)
        })
        .collect()
}

fn card(number: u32, at: &str) -> Card {
    Card {
        pin: Some(number.to_string()),
        printed: Some(number.to_string()),
        at: Some(at.to_string()),
        show: true,
        directions: true,
    }
}

/// Each card's printed number is its pin's, in list order; the page carries
/// the map module and may load tiles; nothing is inline; and before script
/// runs no map or "Show on map" is offered.
#[test]
fn cards_and_pins_carry_the_same_numbers() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let kind = place_type(app, false).await;
        for (n, lat) in [(1, 43.1), (2, 43.2), (3, 43.3)] {
            place(
                app,
                &kind,
                &format!("Place {n} {marker}"),
                at(lat, 11.5, ""),
            )
            .await;
        }
        let id = gather(app, &marker, serde_json::json!({})).await;
        let html = get(app, &format!("/gather/{id}")).await;
        assert_eq!(
            lists(&html),
            [(
                "Map: Places &lt;nearby&gt;".to_string(),
                vec![
                    card(1, "43.1,11.5"),
                    card(2, "43.2,11.5"),
                    card(3, "43.3,11.5")
                ]
            )]
        );
        for needle in [
            "src=\"/static/js/behaviours/map.js?v=",
            "data-trovato-map-tiles",
            "https://www.google.com/maps/dir/?api=1&amp;destination=43.1,11.5&amp;travelmode=driving",
        ] {
            assert!(html.contains(needle), "{needle} missing");
        }
        let from = html.find("data-map-list=\"\">").unwrap();
        let drawn = &html[from..html.find("</main>").unwrap()];
        assert!(!drawn.contains("style=\""), "no inline style: {drawn}");
        assert!(!drawn.contains("<script"), "no inline script: {drawn}");
        // Without script: the map box and every "Show on map" are hidden.
        let map = between(drawn, "<div class=\"map ", ">").expect("a map box");
        assert!(map.ends_with(" hidden=\"\""), "{map}");
        assert_eq!(
            drawn.matches("data-map-show=\"\" hidden=\"\">").count(),
            3,
            "{drawn}"
        );
    });
}

/// Grouped, each group has a list and a map of its own, named for it, its
/// numbers from 1.
#[test]
fn each_group_has_its_own_numbers_and_map() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let kind = place_type(app, false).await;
        for (n, lat, town) in [
            (1, 43.1, "Siena"),
            (2, 43.2, "Lucca"),
            (3, 43.3, "Siena"),
            (4, 43.4, "Lucca"),
            (5, 43.5, "Siena"),
        ] {
            place(
                app,
                &kind,
                &format!("Place {n} {marker}"),
                at(lat, 11.0, town),
            )
            .await;
        }
        let id = gather(
            app,
            &marker,
            serde_json::json!({ "wrapper": { "grouping": [{ "field": "fields.field_town" }] } }),
        )
        .await;
        let html = get(app, &format!("/gather/{id}")).await;
        assert_eq!(
            lists(&html),
            [
                (
                    "Map: Siena".to_string(),
                    vec![card(1, "43.1,11"), card(2, "43.3,11"), card(3, "43.5,11")]
                ),
                (
                    "Map: Lucca".to_string(),
                    vec![card(1, "43.2,11"), card(2, "43.4,11")]
                ),
            ]
        );
    });
}

/// A row with no place, and one whose place this visitor may not see, keep
/// their cards and numbers and offer nothing of a map; the hidden place is
/// nowhere in the page's source, and is there for who may see it.
#[test]
fn a_missing_or_hidden_place_keeps_its_card_and_leaks_nothing() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let open = place_type(app, false).await;
        let limited = place_type(app, true).await;
        place(app, &open, &format!("Place 1 {marker}"), at(43.1, 11.5, "")).await;
        place(
            app,
            &limited,
            &format!("Place 2 {marker}"),
            at(47.654321, 8.765432, ""),
        )
        .await;
        place(
            app,
            &open,
            &format!("Place 3 {marker}"),
            serde_json::json!({}),
        )
        .await;
        place(app, &open, &format!("Place 4 {marker}"), at(43.4, 11.5, "")).await;
        let id = gather(app, &marker, serde_json::json!({})).await;
        let html = get(app, &format!("/gather/{id}")).await;
        let bare = |n: u32| Card {
            at: None,
            show: false,
            directions: false,
            ..card(n, "")
        };
        let found = lists(&html);
        assert_eq!(
            found[0].1,
            [card(1, "43.1,11.5"), bare(2), bare(3), card(4, "43.4,11.5")]
        );
        assert!(
            html.contains(&format!("Place 2 {marker}")),
            "its card stays"
        );
        for secret in ["47.65", "8.76"] {
            assert!(!html.contains(secret), "{secret} is in the page source");
        }

        let (_, cookies) = common::owned_login(app, "b628admin", true).await;
        let response = app
            .request_with_cookies(
                Request::get(format!("/gather/{id}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&bytes).replace("&#x2F;", "/");
        assert_eq!(lists(&html)[0].1[1], card(2, "47.654321,8.765432"));
    });
}

/// A gather with no place at all is its cards: no map box, no module and no
/// tile server.
#[test]
fn a_list_with_no_place_has_no_map() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let kind = place_type(app, false).await;
        place(
            app,
            &kind,
            &format!("Place 1 {marker}"),
            serde_json::json!({}),
        )
        .await;
        let id = gather(app, &marker, serde_json::json!({})).await;
        let html = get(app, &format!("/gather/{id}")).await;
        assert_eq!(lists(&html)[0].1.len(), 1, "its card");
        for needle in [
            "behaviours/map.js",
            "data-trovato-map-tiles",
            "data-behaviour=\"map\"",
        ] {
            assert!(!html.contains(needle), "{needle} present");
        }
    });
}

/// The next page of a "load more" list numbers on from the first, and marks
/// what the script joins: the section, its group and its numbered list. A
/// group's page starts from 1, since the script renumbers what it joins.
#[test]
fn a_later_page_numbers_on() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let kind = place_type(app, false).await;
        for (n, lat) in [(1, 43.1), (2, 43.2), (3, 43.3)] {
            place(
                app,
                &kind,
                &format!("Place {n} {marker}"),
                at(lat, 11.5, "Siena"),
            )
            .await;
        }
        let more = serde_json::json!({
            "items_per_page": 2, "wrapper": { "pager": "load_more" },
        });
        let id = gather(app, &marker, more).await;
        let first = get(app, &format!("/gather/{id}")).await;
        let second = get(app, &format!("/gather/{id}?page=2")).await;
        assert_eq!(lists(&first)[0].1.len(), 2);
        assert_eq!(lists(&second)[0].1, [card(3, "43.3,11.5")]);
        assert!(second.contains("start=\"3\""), "the list starts at 3");
        for html in [&first, &second] {
            assert_eq!(html.matches("data-rows-section").count(), 1);
            assert_eq!(
                html.matches("data-rows-list=\"\" data-rows-numbered=\"\"")
                    .count(),
                1
            );
        }
    });
}

/// The settings that leave numbers and directions out, and the side and
/// height, which arrive as classes.
#[test]
fn numbers_and_directions_can_be_left_out() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let kind = place_type(app, false).await;
        place(app, &kind, &format!("Place 1 {marker}"), at(43.1, 11.5, "")).await;
        let id = gather(
            app,
            &marker,
            serde_json::json!({ "spread": { "name": "map", "settings": {
                "place_field": "field_lat", "longitude_field": "field_lon",
                "numbered": false, "menu": false, "side": "start", "height": "small",
            } } }),
        )
        .await;
        let html = get(app, &format!("/gather/{id}")).await;
        assert_eq!(
            lists(&html)[0].1,
            [Card {
                pin: None,
                printed: None,
                directions: false,
                ..card(1, "43.1,11.5")
            }]
        );
        assert!(html.contains("map-lists--start"), "the side");
        assert!(html.contains("map map--small"), "the height");
    });
}
