#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and the gallery and the card lens draw the image a File field names.
#![allow(deprecated)]
//! BG194: a gather listing, or an item drawn as a card, placed on a page
//! builder page works there as it does on its own page.
//!
//! The kernel draws a referenced listing (its spread, its behaviours'
//! `data-` attributes, its buttons) and an item card (its lens, its looks)
//! before the page builder draws the component holding it. That markup is
//! the kernel's own and reaches the page as drawn; what an editor typed or a
//! component's template wrote is still cleaned as it always was.
//!
//! Each test makes its own types (a place type with a latitude and a
//! longitude, a photo type with an image, a page type with a page builder
//! field), its own items, gathers, lenses and tiles, and removes them when
//! it ends.
//!
//! Requires Postgres and Redis.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::models::{CreateItem, ItemType};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(TestApp::new()))
            .join()
            .expect("app init thread panicked")
    })
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A private use character, the kind a marker is made of, and something an
/// editor can type.
const MARK: char = '\u{E001}';

/// An 8 by 8 PNG.
fn small_png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([x as u8 * 30, y as u8 * 30, 90]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// One test's types, named for it alone, removed (with their items) when it
/// ends.
struct Site {
    marker: String,
    place_type: String,
    photo_type: String,
    page_type: String,
}

impl Site {
    async fn new() -> Self {
        let app = app();
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let marker = format!("bg194{sfx}");
        let place_type = format!("bg194_place_{sfx}");
        let photo_type = format!("bg194_photo_{sfx}");
        let page_type = format!("bg194_page_{sfx}");
        {
            let db = app.db.clone();
            let types = [page_type.clone(), photo_type.clone(), place_type.clone()];
            let state = app.state.clone();
            defer_cleanup(move || async move {
                for t in &types {
                    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = $1")
                        .bind(t)
                        .fetch_all(&db)
                        .await
                        .unwrap_or_default();
                    for id in ids {
                        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                            .bind(format!("/item/{id}"))
                            .execute(&db)
                            .await;
                    }
                    let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                        .bind(t)
                        .execute(&db)
                        .await;
                    let _ = ItemType::delete(&db, t).await;
                    state.content_types().invalidate(t);
                }
            });
        }
        use trovato_sdk::types::{FieldDefinition, FieldType};
        let place_fields = vec![
            FieldDefinition::new("field_lat", FieldType::Float),
            FieldDefinition::new("field_lon", FieldType::Float),
        ];
        let photo_fields =
            vec![FieldDefinition::new("field_image", FieldType::File).label("Image")];
        let page_fields =
            vec![FieldDefinition::new("field_layout", FieldType::PageBuilder).label("Layout")];
        let types = app.state.content_types();
        for (name, fields) in [
            (&place_type, place_fields),
            (&photo_type, photo_fields),
            (&page_type, page_fields),
        ] {
            types
                .create(
                    name,
                    "BG194 type",
                    None,
                    json!({ "fields": serde_json::to_value(&fields).unwrap() }),
                )
                .await
                .expect("create type");
        }
        Self {
            marker,
            place_type,
            photo_type,
            page_type,
        }
    }

    /// A published place titled `<marker> <name>`, at `lat`, `lon`.
    async fn place(&self, name: &str, lat: f64, lon: f64) -> Uuid {
        create(
            &self.place_type,
            &format!("{} {name}", self.marker),
            json!({ "field_lat": lat, "field_lon": lon }),
            1,
        )
        .await
        .expect("a place saves")
    }

    /// A published photo titled `<marker> <name>`.
    async fn photo(&self, name: &str) -> Uuid {
        let file = image_file(&format!("bg194-{name}.png")).await;
        create(
            &self.photo_type,
            &format!("{} {name}", self.marker),
            json!({ "field_image": file.to_string() }),
            1,
        )
        .await
        .expect("a photo saves")
    }

    /// A published page holding `layout`.
    async fn page(&self, layout: Value) -> Uuid {
        create(
            &self.page_type,
            &format!("{} page", self.marker),
            json!({ "field_layout": layout }),
            1,
        )
        .await
        .expect("the page saves")
    }

    /// A gather over this site's items of `item_type` whose title holds
    /// `filter`, by title, drawn through `spread`, `more` merged into its
    /// definition; registered, and removed when the test ends.
    async fn gather(
        &self,
        name: &str,
        item_type: &str,
        filter: &str,
        spread: Value,
        more: Value,
    ) -> String {
        let query_id = format!("bg194_{name}_{}", &self.marker[5..]);
        let mut definition = json!({
            "base_table": "item",
            "item_type": item_type,
            "filters": [{ "exposed": false, "field": "title", "operator": "contains",
                          "value": filter }],
            "sorts": [{ "field": "title", "direction": "asc", "nulls": null }],
            "stage_aware": true,
        });
        for (key, value) in more.as_object().unwrap() {
            definition[key] = value.clone();
        }
        let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(json!({
            "query_id": query_id,
            "label": format!("BG194 {name}"),
            "definition": definition,
            "display": { "format": "list", "items_per_page": 20, "spread": spread,
                         "row": { "lens": "compact" } },
            "plugin": "core"
        }))
        .expect("the gather deserializes");
        app()
            .state
            .gather()
            .register_query(query)
            .await
            .expect("the gather registers");
        let state = app().state.clone();
        let id = query_id.clone();
        defer_cleanup(move || async move {
            let _ = state.gather().delete_query(&id).await;
        });
        query_id
    }

    /// A map gather over this site's places whose title holds `filter`.
    async fn map_gather(&self, name: &str, filter: &str) -> String {
        self.gather(
            name,
            &self.place_type.clone(),
            filter,
            json!({ "name": "map", "settings": {
                "place_field": "field_lat", "longitude_field": "field_lon" } }),
            json!({}),
        )
        .await
    }
}

async fn create(item_type: &str, title: &str, fields: Value, status: i16) -> anyhow::Result<Uuid> {
    let item = app()
        .state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await?;
    Ok(item.id)
}

/// An image file, removed when the test ends.
async fn image_file(name: &str) -> Uuid {
    let up = app()
        .state
        .files()
        .upload(Uuid::nil(), name, "image/png", &small_png())
        .await
        .expect("the image uploads");
    let id = up.id;
    let store = app().state.files().clone();
    defer_cleanup(move || async move {
        let _ = store.delete(id).await;
    });
    id
}

/// A Card Grid with `props`.
fn card_grid(props: Value) -> Value {
    let mut all = json!({ "id": format!("CardGrid-{}", Uuid::now_v7().simple()) });
    for (k, v) in props.as_object().unwrap() {
        all[k] = v.clone();
    }
    json!({ "type": "CardGrid", "props": all })
}

/// A Card Grid listing `gather`.
fn listing(gather: &str) -> Value {
    card_grid(json!({ "listing": gather }))
}

fn layout(components: Vec<Value>) -> Value {
    json!({ "root": { "title": "BG194" }, "content": components })
}

/// `path` as the viewer with `cookies` (empty: anonymous) reads it, with
/// the slashes Tera escapes read back.
async fn get(path: &str, cookies: &str) -> String {
    let response = app()
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {path}");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

async fn view(id: Uuid) -> String {
    get(&format!("/item/{id}"), "").await
}

/// `html` with every `id="…"` left out, and every attribute naming one, so
/// two drawings that differ only in their ids compare equal.
fn without_ids(html: &str) -> String {
    let re = regex::Regex::new(r#"\s(id|aria-controls|aria-labelledby|aria-describedby)="[^"]*""#)
        .unwrap();
    re.replace_all(html, "").into_owned()
}

/// Every map list of a page (its map, its cards, their buttons and pins),
/// ids left out.
fn map_lists(html: &str) -> Vec<String> {
    let open = "<div class=\"map-list\" data-map-list";
    html.match_indices(open)
        .map(|(at, _)| {
            let rest = &html[at..];
            let end = rest.find("</ol>").expect("the card list ends") + "</ol>".len();
            without_ids(&rest[..end])
        })
        .collect()
}

/// Every `id` the page's markup gives, in order.
fn ids(html: &str) -> Vec<String> {
    let re = regex::Regex::new(r#"\sid="([^"]*)""#).unwrap();
    re.captures_iter(html).map(|c| c[1].to_string()).collect()
}

/// The ids that occur more than once.
fn repeated(ids: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<String> = ids
        .iter()
        .filter(|id| !seen.insert(id.as_str()))
        .cloned()
        .collect();
    out.dedup();
    out
}

/// The page builder field's markup on an item page.
fn layout_part(html: &str) -> &str {
    let at = html
        .find("field--page-builder")
        .expect("the page builder field is drawn");
    &html[at..]
}

// =============================================================================
// Verification 1: the map
// =============================================================================

/// A map listing on a landing page has the map element, the "Show on map"
/// buttons and the pins its own page has, and the page links the map's
/// stylesheet and module.
#[test]
fn a_map_listing_on_a_landing_page_keeps_its_map_buttons_and_pins() {
    run_test(async {
        let site = Site::new().await;
        site.place("Alpha", 45.46, 9.19).await;
        site.place("Bravo", 41.90, 12.50).await;
        site.place("Charlie", 43.77, 11.25).await;
        let gather = site.map_gather("map", &site.marker).await;
        let page = site.page(layout(vec![listing(&gather)])).await;

        let own = map_lists(&get(&format!("/gather/{gather}"), "").await);
        assert_eq!(own.len(), 1, "the gather's own page draws one map list");
        assert!(own[0].contains("data-behaviour=\"map\""), "{}", own[0]);

        let html = view(page).await;
        let placed = map_lists(&html);
        assert_eq!(
            placed, own,
            "the listing is drawn as on its own page: {html}"
        );
        assert_eq!(
            placed[0].matches("data-map-show").count(),
            3,
            "{}",
            placed[0]
        );
        assert_eq!(placed[0].matches("data-lat=").count(), 3, "{}", placed[0]);
        assert!(
            html.contains("css/spreads/map.css"),
            "the map's sheet: {html}"
        );
        assert!(
            html.contains("behaviours/map.js"),
            "the map's module: {html}"
        );
    });
}

/// The same inside a zone of another component: a Columns holding the Card
/// Grid, and a Section Wrapper holding that.
#[test]
fn a_map_listing_in_a_zone_keeps_its_map() {
    run_test(async {
        let site = Site::new().await;
        site.place("Alpha", 45.46, 9.19).await;
        site.place("Bravo", 41.90, 12.50).await;
        let gather = site.map_gather("zone", &site.marker).await;
        let columns = json!({ "type": "Columns", "props": { "layout": "1/2+1/2" },
            "zones": { "zone-0": [listing(&gather)], "zone-1": [] } });
        let page = site
            .page(layout(vec![
                json!({ "type": "SectionWrapper", "props": {},
                        "zones": { "content": [columns.clone()] } }),
                columns,
            ]))
            .await;

        let own = map_lists(&get(&format!("/gather/{gather}"), "").await);
        let html = view(page).await;
        let placed = map_lists(&html);
        assert_eq!(placed.len(), 2, "both zones draw the map: {html}");
        for list in &placed {
            assert_eq!(list, &own[0], "{html}");
        }
        assert!(html.contains("behaviours/map.js"), "{html}");
    });
}

/// Two listings on one page, and one listing twice: each map is drawn as on
/// its own page, and no id is given twice.
#[test]
fn two_listings_and_one_listing_twice_each_keep_their_map_and_unique_ids() {
    run_test(async {
        let site = Site::new().await;
        site.place("north Alpha", 45.46, 9.19).await;
        site.place("north Bravo", 46.07, 11.12).await;
        site.place("south Charlie", 40.85, 14.27).await;
        let north = site.map_gather("north", "north").await;
        let south = site.map_gather("south", "south").await;
        let page = site
            .page(layout(vec![
                listing(&north),
                listing(&south),
                listing(&north),
            ]))
            .await;

        let own_north = map_lists(&get(&format!("/gather/{north}"), "").await);
        let own_south = map_lists(&get(&format!("/gather/{south}"), "").await);
        let html = view(page).await;
        let placed = map_lists(&html);
        assert_eq!(
            placed,
            vec![
                own_north[0].clone(),
                own_south[0].clone(),
                own_north[0].clone()
            ],
            "{html}"
        );
        let part = layout_part(&html);
        let given = ids(part);
        assert!(!given.is_empty(), "the listings carry ids: {part}");
        assert_eq!(repeated(&given), Vec::<String>::new(), "{part}");
    });
}

/// The editor's preview draws the map too, and answers the map's
/// stylesheet and module.
#[test]
fn the_preview_draws_the_map_and_links_its_module() {
    run_test(async {
        let site = Site::new().await;
        site.place("Alpha", 45.46, 9.19).await;
        let gather = site.map_gather("preview", &site.marker).await;
        let (_, cookies) =
            common::user_holding(app(), "bg194pv", &["access content", "use page builder"]).await;
        let own = map_lists(&get(&format!("/gather/{gather}"), "").await);
        for body in [
            json!({ "component": listing(&gather) }),
            json!({ "components": [listing(&gather)] }),
        ] {
            let response = app()
                .request_with_cookies(
                    Request::post("/api/v1/page-builder/preview")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                    &cookies,
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let answer: Value = serde_json::from_slice(&bytes).unwrap();
            let result = answer.get("results").map_or(&answer, |results| &results[0]);
            let html = result["html"].as_str().unwrap_or_default();
            assert_eq!(map_lists(html), own, "{answer}");
            let sheets = result["stylesheets"].to_string();
            let scripts = result["scripts"].to_string();
            assert!(sheets.contains("css/spreads/map.css"), "{answer}");
            assert!(scripts.contains("behaviours/map.js"), "{answer}");
        }
    });
}

// =============================================================================
// Verification 2: the gallery and item cards
// =============================================================================

/// The start tag of the element holding `attribute`, ids left out.
fn start_tag_with(html: &str, attribute: &str) -> Option<String> {
    let at = html.find(attribute)?;
    let start = html[..at].rfind('<')?;
    let end = html[at..].find('>')? + at + 1;
    Some(without_ids(&html[start..end]))
}

/// A gallery listing keeps what the photo viewer needs: the set with its
/// labels, and a link for each picture.
#[test]
fn a_gallery_listing_keeps_what_the_photo_viewer_needs() {
    run_test(async {
        let site = Site::new().await;
        site.photo("one").await;
        site.photo("two").await;
        let gather = site
            .gather(
                "gallery",
                &site.photo_type.clone(),
                &site.marker,
                json!({ "name": "gallery", "settings": { "image_field": "field_image" } }),
                json!({}),
            )
            .await;
        let page = site.page(layout(vec![listing(&gather)])).await;

        let own = get(&format!("/gather/{gather}"), "").await;
        let html = view(page).await;
        let set = start_tag_with(&own, "data-lightbox-set").expect("the own page's set");
        assert!(set.contains("data-behaviour=\"lightbox\""), "{set}");
        assert_eq!(
            start_tag_with(layout_part(&html), "data-lightbox-set"),
            Some(set),
            "{html}"
        );
        assert_eq!(
            layout_part(&html).matches("data-lightbox-item").count(),
            2,
            "{html}"
        );
        assert!(html.contains("behaviours/lightbox.js"), "{html}");
    });
}

/// An item drawn as a card through a lens whose image opens in the photo
/// viewer keeps the link the viewer reads.
#[test]
fn an_item_card_keeps_what_the_photo_viewer_needs() {
    run_test(async {
        let site = Site::new().await;
        let photo = site.photo("card").await;
        let definitions = app()
            .state
            .content_types()
            .get(&site.photo_type)
            .expect("the photo type")
            .fields;
        let mut lens = trovato_kernel::display::lens::LensConfig::default();
        let mut settings = serde_json::Map::new();
        settings.insert("link".into(), json!("lightbox"));
        lens.fields
            .push(trovato_kernel::display::lens::LensField::new(
                "field_image",
                Some("image"),
                settings,
                trovato_kernel::display::lens::LabelPosition::Hidden,
            ));
        trovato_kernel::display::store::save(
            &app().db,
            &site.photo_type,
            "card",
            &lens,
            &definitions,
        )
        .await
        .expect("the lens saves")
        .expect("the lens is valid");
        {
            let (db, item_type) = (app().db.clone(), site.photo_type.clone());
            defer_cleanup(move || async move {
                let _ = trovato_kernel::display::store::delete(&db, &item_type, "card").await;
            });
        }
        let page = site
            .page(layout(vec![card_grid(json!({
                "lens": "card", "cards": [{ "item": photo.to_string() }] }))]))
            .await;
        let html = view(page).await;
        let card = layout_part(&html);
        let link = start_tag_with(card, "data-behaviour=\"lightbox\"")
            .unwrap_or_else(|| panic!("the card's picture opens in the viewer: {card}"));
        for wanted in ["data-label-close=", "data-label-next=", "href=\"/"] {
            assert!(link.contains(wanted), "{wanted}: {link}");
        }
        assert!(html.contains("behaviours/lightbox.js"), "{html}");
    });
}

// =============================================================================
// Verification 3: safety
// =============================================================================

/// What an editor might type, each a way to put markup the page builder
/// does not allow on the page: a script, an event handler, a behaviour and a
/// hand written marker.
fn payload() -> String {
    format!(
        "<script>alert('bg194')</script><a href=\"/x\" onclick=\"go()\">x</a>\
         <div data-behaviour=\"map\" data-lat=\"1\">m</div>\
         {MARK}00000000000000000000000000000000-0{MARK}{MARK}forged{MARK}"
    )
}

/// `kind`'s value carrying [`payload`], for a field of that kind.
fn probe(kind: &str, fields: Option<&Value>) -> Option<Value> {
    let p = payload();
    Some(match kind {
        "reference" => return None,
        "link" => json!({ "url": p, "label": p, "new_tab": true }),
        "image" => json!({ "src": p, "alt": p }),
        "list" => {
            let mut entry = serde_json::Map::new();
            for field in fields?.as_array()? {
                let kind = field["type"].as_str()?;
                if let Some(value) = probe(kind, field.get("fields")) {
                    entry.insert(field["name"].as_str()?.to_string(), value);
                }
            }
            json!([Value::Object(entry)])
        }
        _ => Value::String(p),
    })
}

/// Every component the registry knows, every field holding [`payload`] (a
/// Card Grid's listing the real `gather`), and each zone holding a Card
/// Grid with the listing and a Text block with the payload.
fn poisoned_page(gather: &str) -> Value {
    let registry = app().state.theme().components().api_response();
    let mut content = Vec::new();
    for component in registry["data"].as_array().expect("the components") {
        let name = component["type_name"].as_str().unwrap();
        let mut props = serde_json::Map::new();
        for field in component["fields"].as_array().into_iter().flatten() {
            let kind = field["type"].as_str().unwrap_or_default();
            if let Some(value) = probe(kind, field.get("fields")) {
                props.insert(field["name"].as_str().unwrap().to_string(), value);
            }
        }
        if name == "CardGrid" {
            props.insert("listing".into(), json!(gather));
        }
        let mut zones = serde_json::Map::new();
        for zone in component["zone_names"].as_array().into_iter().flatten() {
            zones.insert(
                zone.as_str().unwrap().to_string(),
                json!([
                    listing(gather),
                    { "type": "TextBlock", "props": { "content": payload() } },
                ]),
            );
        }
        content.push(json!({ "type": name, "props": props, "zones": zones }));
    }
    layout(content)
}

/// What an editor typed into any field, of any component, at any depth,
/// never brings a script, an event handler, a behaviour or a marker to the
/// page, while the listing beside it keeps its own.
#[test]
fn what_an_editor_types_never_reaches_the_page_as_markup() {
    run_test(async {
        let site = Site::new().await;
        site.place("Alpha", 45.46, 9.19).await;
        let gather = site.map_gather("poison", &site.marker).await;
        let page = poisoned_page(&gather);
        let viewer = UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);
        let prepared = trovato_kernel::routes::helpers::prepare_page_builder_field(
            &app().state,
            &viewer,
            &page,
            trovato_kernel::routes::helpers::PageItem::default(),
        )
        .await
        .expect("the page reads");
        let rendered = trovato_kernel::routes::helpers::draw_page_builder_field(
            &app().state,
            &viewer,
            &prepared,
        )
        .expect("the page renders");
        let html = rendered.html;
        // What an editor typed may show as text; none of it is markup.
        let in_a_tag =
            |attribute: &str| regex::Regex::new(&format!(r"<[A-Za-z][^<>]*\s{attribute}")).unwrap();
        assert!(!html.contains("<script"), "{html}");
        assert!(!in_a_tag("onclick").is_match(&html), "{html}");
        assert!(!html.contains("alert('bg194')</script>"), "{html}");
        assert!(!html.contains(MARK), "no marker reaches the page: {html}");
        assert!(!html.contains('\u{E000}'), "{html}");
        // Only the listings' own maps: one per Card Grid holding it.
        let grids = html.matches("pb-cards__listing").count();
        assert!(
            grids >= 2,
            "the listing is drawn at the top and in a zone: {html}"
        );
        assert_eq!(
            in_a_tag("data-behaviour=\"map\"").find_iter(&html).count(),
            grids,
            "{html}"
        );
        assert_eq!(
            in_a_tag("data-lat=").find_iter(&html).count(),
            grids,
            "{html}"
        );
    });
}

/// A listing the viewer may not run, and an item the viewer may not view,
/// are not on the page, and leave no marker behind.
#[test]
fn a_listing_the_viewer_may_not_see_is_not_there() {
    run_test(async {
        let site = Site::new().await;
        site.place("Secret", 45.46, 9.19).await;
        let photo = site.photo("hidden").await;
        sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
            .bind(photo)
            .execute(&app().db)
            .await
            .unwrap();
        let gather = site
            .gather(
                "secret",
                &site.place_type.clone(),
                &site.marker,
                json!({ "name": "map", "settings": {
                    "place_field": "field_lat", "longitude_field": "field_lon" } }),
                json!({ "access": { "permission": "administer site" } }),
            )
            .await;
        let page = site
            .page(layout(vec![card_grid(json!({
                "listing": gather, "cards": [{ "item": photo.to_string() }] }))]))
            .await;
        // A stored page is read again: the cached one would be the admin's.
        let html = view(page).await;
        let part = layout_part(&html);
        assert!(!part.contains("data-behaviour"), "{part}");
        assert!(!part.contains(&format!("{} Secret", site.marker)), "{part}");
        assert!(!part.contains(&format!("{} hidden", site.marker)), "{part}");
        assert!(!part.contains(MARK), "{part}");
        assert!(!part.contains("pb-cards__listing"), "{part}");
    });
}

// =============================================================================
// Verification 4: the section menu
// =============================================================================

/// A section menu on a page holding a listing lists the page's headings,
/// and every link it draws lands on an element of the page.
#[test]
fn the_section_menu_lists_the_headings_and_every_link_lands() {
    run_test(async {
        let site = Site::new().await;
        site.place("Alpha", 45.46, 9.19).await;
        let gather = site.map_gather("menu", &site.marker).await;
        let m = &site.marker;
        let page = site
            .page(layout(vec![
                json!({ "type": "TextBlock", "props": { "content": format!("## Where {m}\n\nText.") } }),
                listing(&gather),
                json!({ "type": "TextBlock", "props": { "content": format!("## When {m}\n\nMore.") } }),
                listing(&gather),
            ]))
            .await;
        let path = format!("/item/{page}");
        let machine_name = format!("bg194_{}", Uuid::now_v7().simple());
        let tile = Tile::create(
            &app().db,
            CreateTile {
                machine_name: machine_name.clone(),
                label: "Sections".to_string(),
                region: Some("sidebar".to_string()),
                tile_type: Some("section_menu".to_string()),
                config: Some(json!({})),
                visibility: Some(json!({ "paths": [path] })),
                weight: Some(0),
                status: Some(1),
                plugin: None,
                stage_id: Some(LIVE_STAGE_ID),
            },
        )
        .await
        .expect("create tile");
        let (db, id) = (app().db.clone(), tile.id);
        defer_cleanup(move || async move {
            Tile::delete(&db, id).await.ok();
        });

        let html = get(&path, "").await;
        let at = html
            .find(&format!("id=\"tile-{machine_name}\""))
            .unwrap_or_else(|| panic!("the section menu is drawn: {html}"));
        let menu = &html[at..at + html[at..].find("</nav>").expect("the menu ends")];
        let re = regex::Regex::new(r##"href="#([^"]+)""##).unwrap();
        let links: Vec<String> = re.captures_iter(menu).map(|c| c[1].to_string()).collect();
        assert!(links.len() >= 2, "the menu lists the headings: {menu}");
        assert!(menu.contains(&format!("Where {m}")), "{menu}");
        assert!(menu.contains(&format!("When {m}")), "{menu}");
        let given = ids(&html);
        for link in &links {
            assert_eq!(
                given.iter().filter(|id| *id == link).count(),
                1,
                "#{link} lands on one element: {html}"
            );
        }
        assert_eq!(repeated(&ids(layout_part(&html))), Vec::<String>::new());
        assert_eq!(map_lists(&html).len(), 2, "{html}");
    });
}
