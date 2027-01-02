#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Locanda, the local venue base theme (B244a): it loads whole, its colours
//! and fonts pass, its front page leaves out every block whose source is
//! empty, the address links carry the address and nothing else, the book
//! slot shows twice under two names, and a venue's own theme can extend it
//! (`tests/fixtures/b244a_themes/locanda_child`).
//!
//! Renders through the theme engine alone: no database, no Redis.

use std::path::PathBuf;
use std::sync::Arc;

use proptest::prelude::*;
use serde_json::{Value, json};
use trovato_kernel::metrics::Metrics;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::theme::colour::{Oklch, contrast};
use trovato_kernel::theme::regions::STANDARD;
use trovato_kernel::theme::registry::{self, ThemeInfo};
use trovato_kernel::theme::settings::{FontId, HeaderStyle, ThemeSettings, font_kb};
use trovato_kernel::theme::venue::Venue;
use trovato_kernel::theme::{ActiveThemes, ThemeEngine, scope_request_for};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn discover() -> (Vec<ThemeInfo>, Vec<(ThemeInfo, String)>) {
    registry::discover_with_refusals(&[
        root().join("themes"),
        root().join("crates/kernel/tests/fixtures/b244a_themes"),
    ])
}

fn theme(name: &str) -> ThemeInfo {
    let (themes, refused) = discover();
    assert!(
        refused
            .iter()
            .all(|(t, _)| !t.machine_name.starts_with("locanda")),
        "{refused:?}"
    );
    themes
        .into_iter()
        .find(|t| t.machine_name == name)
        .unwrap_or_else(|| panic!("{name} is discovered"))
}

fn engine(active: &str) -> ThemeEngine {
    let templates = root().join("templates");
    let (themes, _) = discover();
    let engine = ThemeEngine::new(
        std::slice::from_ref(&templates),
        None,
        Arc::new(Metrics::new()),
    )
    .unwrap()
    .with_themes(themes, &[templates], None);
    engine.set_active(ActiveThemes {
        default: active.to_string(),
        admin: "stock".to_string(),
    });
    engine
}

/// One engine for every case of the property test.
static LOCANDA: std::sync::LazyLock<ThemeEngine> = std::sync::LazyLock::new(|| engine("locanda"));

fn venue() -> Value {
    json!({
        "facts": "Six rooms, breakfast from 7:30",
        "address": "Podere Le Fontanelle\nStrada di Vagliagli 12\n53019 Castelnuovo Berardenga SI",
        "phone": "+39 0577 000 000",
        "hours": [{ "days": "Monday to Saturday", "time": "8:00 to 20:00" }],
        "book": { "url": "/book", "label": "Book a stay" },
    })
}

fn hero() -> Value {
    json!({ "url": "/files/demo/venue-01.jpg", "alt": "A farmhouse among cypresses" })
}

/// A page as the kernel renders it for `path`, with `venue` as the site
/// variable reads, the front page's lead photo `hero`, and `regions` as the
/// tiles fill them.
async fn render(
    engine: &ThemeEngine,
    path: &str,
    venue: Option<&Value>,
    hero: Option<Value>,
    regions: Value,
) -> String {
    let mut context = tera::Context::new();
    context.insert("site_name", "Le Fontanelle");
    context.insert("site_slogan", "A farm stay among the olives");
    context.insert("user_authenticated", &false);
    context.insert("language_prefix", "");
    context.insert("active_language", "en");
    context.insert("regions", &regions);
    if let Some(venue) = venue.and_then(|v| Venue::read(v, "en", "en")) {
        context.insert("venue", &venue);
    }
    if let Some(hero) = hero {
        context.insert("front_hero", &hero);
    }
    let content = "<div class=\"front-listing\"><p>News</p></div>";
    scope_request_for(path, DEFAULT_TENANT_ID, async {
        engine
            .render_page(path, "Home", content, &mut context)
            .unwrap()
    })
    .await
    .replace("&#x2F;", "/")
}

fn price_and_gallery() -> Value {
    json!({ "content_top": "<dl class=\"price\"><dt>Room</dt></dl>" })
}

#[test]
fn locanda_loads_with_its_palettes_fonts_and_regions() {
    let locanda = theme("locanda");
    let schema = &locanda.schema;
    let palettes: Vec<&str> = schema.palettes.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(palettes, ["pietrasanta", "cotto", "oliveto"]);
    for palette in &schema.palettes {
        palette.check().unwrap();
    }
    assert_eq!(
        schema.options.header_style,
        [HeaderStyle::Photo, HeaderStyle::Plain]
    );
    assert_eq!(schema.defaults.header_style, Some(HeaderStyle::Photo));
    assert!(
        schema.lifts_lead_photo(&schema.defaults),
        "its front page draws the lead photo"
    );
    assert_eq!(schema.defaults.font_heading, FontId::PublicSans);
    for serif in [FontId::Fraunces, FontId::SystemSerif] {
        let chosen = ThemeSettings::validate(schema, &json!({ "font_heading": serif.as_str() }));
        assert!(chosen.is_ok(), "{} headings: {chosen:?}", serif.as_str());
        assert!(font_kb(serif, FontId::PublicSans, None) <= schema.font_budget_kb);
    }
    for (name, _, _) in STANDARD {
        assert!(locanda.regions.iter().any(|r| r.name == *name), "{name}");
    }
}

#[test]
fn white_headline_keeps_seven_to_one_on_the_hero_ground() {
    let css =
        std::fs::read_to_string(root().join("themes/locanda/static/css/locanda.css")).unwrap();
    let declared = css
        .split("--locanda-hero-ground:")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .expect("locanda.css declares --locanda-hero-ground");
    let ground = Oklch::parse(declared.trim()).expect("an oklch() value");
    let ratio = contrast([1.0, 1.0, 1.0], ground.to_linear());
    assert!(ratio >= 7.0, "white on the hero ground is {ratio:.2}:1");
}

/// Each block of the front page, and what it needs: without its source it
/// is left out, never drawn empty, and the others stay.
#[tokio::test]
async fn the_front_page_leaves_out_each_empty_block() {
    let engine = engine("locanda");
    let blocks = [
        ("hero photo", "locanda-hero__photo"),
        ("facts", "locanda-facts"),
        ("hours", "locanda-hours"),
        ("address", "locanda-address"),
        ("price list and gallery", "region--content_top"),
        ("book", "locanda-book"),
    ];
    let full = render(
        &engine,
        "/front",
        Some(&venue()),
        Some(hero()),
        price_and_gallery(),
    )
    .await;
    for (name, class) in blocks {
        assert!(full.contains(class), "{name} shows when it has a source");
    }
    assert!(
        !full.contains("locanda-hero--band"),
        "a photo, not the band"
    );

    for (emptied, class) in blocks {
        let mut venue = venue();
        let mut hero = Some(hero());
        let mut regions = price_and_gallery();
        match emptied {
            "hero photo" => hero = None,
            "facts" => venue["facts"] = json!(""),
            "hours" => venue["hours"] = json!([]),
            "address" => venue["address"] = json!("  "),
            "price list and gallery" => regions = json!({}),
            _ => venue["book"] = json!({ "url": "" }),
        }
        let page = render(&engine, "/front", Some(&venue), hero, regions).await;
        assert!(!page.contains(class), "no {emptied}, no {class}");
        for (other, other_class) in blocks.iter().filter(|(n, _)| *n != emptied) {
            assert!(
                page.contains(other_class),
                "{other} stays without {emptied}"
            );
        }
        if emptied == "hero photo" {
            assert!(
                page.contains("locanda-hero--band"),
                "the palette band instead"
            );
            assert!(
                !page.contains("<img class=\"locanda-hero"),
                "never a broken image"
            );
        }
    }

    let bare = render(&engine, "/front", None, None, json!({})).await;
    for class in [
        "locanda-facts",
        "locanda-hours",
        "locanda-address",
        "locanda-book",
        "locanda-bar",
    ] {
        assert!(!bare.contains(class), "no venue variable, no {class}");
    }
}

/// The front page replaces stock's content block, so it must still draw
/// every standard region a site fills, the breadcrumb's included.
#[tokio::test]
async fn every_standard_region_shows_on_the_front_page() {
    let engine = &*LOCANDA;
    let mut regions = serde_json::Map::new();
    for (name, _, _) in STANDARD {
        regions.insert(
            (*name).to_string(),
            json!(format!("<p>region-marker-{name}</p>")),
        );
    }
    let page = render(
        engine,
        "/front",
        Some(&venue()),
        Some(hero()),
        Value::Object(regions),
    )
    .await;
    for (name, _, _) in STANDARD {
        // `sticky_bar` is drawn only inside the sticky bar, which the theme
        // setting `sticky_bar` turns on; it is off here.
        if *name == "sticky_bar" {
            continue;
        }
        assert!(
            page.contains(&format!("region-marker-{name}")),
            "the {name} region on the front page"
        );
    }
}

/// The farm stay demo's price list and gallery: each gather hides its tile,
/// heading and More link included, when it has nothing to list, and each
/// tile is placed on the front page only, so no other page runs its gather.
#[test]
fn the_demo_price_list_and_gallery_are_the_front_pages_and_hide_when_empty() {
    let demo = root().join("assets/demo/venue");
    // In one set with the tiles: a tile shows a gather of its own site.
    for name in ["venue_prices", "venue_gallery"] {
        let file = demo.join(format!("site/gather_query.{name}.yml"));
        let text = std::fs::read_to_string(&file).unwrap();
        let query: trovato_kernel::gather::types::GatherQuery = serde_yml::from_str(&text).unwrap();
        assert!(
            query.display.layout.wrapper.hide_empty,
            "{name} hides an empty tile"
        );
    }
    let mut tiles = 0;
    for entry in std::fs::read_dir(demo.join("site")).unwrap() {
        let entry = entry.unwrap();
        if !entry.file_name().to_string_lossy().starts_with("tile.") {
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).unwrap();
        let tile: trovato_kernel::models::tile::Tile = serde_yml::from_str(&text).unwrap();
        tiles += 1;
        assert!(
            tile.is_visible("/", &[], false, None),
            "{} on the front page",
            tile.machine_name
        );
        for path in ["/book", "/user/login", "/search", "/item/x"] {
            assert!(
                !tile.is_visible(path, &[], false, None),
                "{} not on {path}",
                tile.machine_name
            );
        }
    }
    assert_eq!(tiles, 2, "the price list's and the gallery's");
}

fn decode(href: &str) -> String {
    let query = href.split_once('=').expect("a query").1;
    urlencoding::decode(query).unwrap().into_owned()
}

/// The `href` values of the two map links in `page`.
fn map_links(page: &str) -> Vec<String> {
    [
        "https://maps.apple.com/?daddr=",
        "https://www.openstreetmap.org/search?query=",
    ]
    .iter()
    .map(|start| {
        let at = page
            .find(start)
            .unwrap_or_else(|| panic!("a link to {start}"));
        let end = page[at..].find('"').expect("a closed attribute");
        page[at..at + end].replace("&amp;", "&")
    })
    .collect()
}

#[tokio::test]
async fn the_map_links_carry_the_address_percent_encoded() {
    let engine = engine("locanda");
    let page = render(&engine, "/about", Some(&venue()), None, json!({})).await;
    let expected = "Podere Le Fontanelle, Strada di Vagliagli 12, 53019 Castelnuovo Berardenga SI";
    for href in map_links(&page) {
        assert!(
            href.contains("Podere%20Le%20Fontanelle%2C%20Strada"),
            "{href}"
        );
        assert_eq!(decode(&href), expected);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Whatever an owner types as the address, it reaches the page as text
    /// and as a percent encoded query, never as markup, an attribute of its
    /// own or a style.
    #[test]
    fn a_hostile_address_never_leaves_its_text(
        address in "[a-zA-Z0-9 ]{1,12}[\"'<>&;:(){}/\\\\=`%#\n -~]{0,40}",
    ) {
        prop_assume!(!address.trim().is_empty());
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let engine = &*LOCANDA;
        let mut venue = venue();
        venue["address"] = json!(address);
        let page = runtime.block_on(render(engine, "/about", Some(&venue), None, json!({})));
        let lines: Vec<&str> = address.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        for href in map_links(&page) {
            prop_assert!(!href.contains(['<', '>', '\'', ' ', '\n']), "{}", href);
            prop_assert_eq!(decode(&href), lines.join(", "));
        }
        prop_assert!(!page.contains("style="));
        prop_assert!(!page.contains("<style"));
        // Tera's escaping, `/` put back as `render` does.
        let escaped: Vec<String> = lines
            .iter()
            .map(|l| {
                l.replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
                    .replace('"', "&quot;")
                    .replace('\'', "&#x27;")
            })
            .collect();
        let shown = format!("<address class=\"locanda-address__lines\">{}<br>", escaped.join("<br>"));
        prop_assert!(page.contains(&shown), "the address is its escaped text: {:?}", shown);
    }
}

/// The text of the first link whose class starts with `class`, from `from`.
fn link_text(page: &str, class: &str, from: usize) -> (String, usize) {
    let at = from
        + page[from..]
            .find(&format!("class=\"{class}"))
            .expect("the link");
    let open = at + page[at..].find('>').unwrap() + 1;
    let close = open + page[open..].find("</a>").unwrap();
    let text = page[open..close]
        .split('<')
        .map(|part| part.split_once('>').map_or(part, |(_, text)| text))
        .collect::<String>();
    (text.split_whitespace().collect::<Vec<_>>().join(" "), close)
}

#[tokio::test]
async fn the_book_slot_shows_in_the_header_and_the_phone_bar_under_two_names() {
    let engine = engine("locanda");
    for path in ["/about", "/front"] {
        let page = render(&engine, path, Some(&venue()), None, json!({})).await;
        assert_eq!(page.matches("href=\"/book\"").count(), 2, "{path}");
        let header = page.find("<header").unwrap();
        let (in_header, after) = link_text(&page, "locanda-book", header);
        assert!(
            after < page.find("</header>").unwrap(),
            "{path}: in the header"
        );
        let bar = page.find("class=\"locanda-bar").expect("the phone bar");
        let (in_bar, _) = link_text(&page, "locanda-bar__book", bar);
        assert_eq!(in_header, "Book a stay");
        assert!(in_bar.starts_with("Book a stay"), "{in_bar}");
        assert_ne!(in_header, in_bar, "{path}: two accessible names");
        assert!(page.contains("href=\"tel:+390577000000\""));
        assert!(page.contains("href=\"sms:+390577000000\""));
    }

    for url in [
        "javascript:alert(1)",
        "//elsewhere.example/book",
        "data:text/html,x",
        "",
    ] {
        let mut venue = venue();
        venue["book"]["url"] = json!(url);
        let page = render(&engine, "/about", Some(&venue), None, json!({})).await;
        assert!(!page.contains("locanda-book"), "{url:?}: no book button");
        assert!(!page.contains("locanda-bar__book"), "{url:?}: no book cell");
    }
}

#[tokio::test]
async fn a_venue_site_can_be_a_child_of_locanda() {
    let child = theme("locanda_child");
    let locanda = theme("locanda");
    assert_eq!(child.base, "locanda");
    let palettes: Vec<&str> = child
        .schema
        .palettes
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(palettes, ["pietrasanta", "cotto", "oliveto", "fienile"]);
    assert_eq!(
        child.schema.options, locanda.schema.options,
        "the options are inherited"
    );
    assert_eq!(child.schema.defaults.font_heading, FontId::Fraunces);
    assert_eq!(child.schema.defaults.palette.as_deref(), Some("fienile"));
    assert_eq!(child.regions, locanda.regions);

    let engine = engine("locanda_child");
    let page = render(&engine, "/front", Some(&venue()), Some(hero()), json!({})).await;
    for (what, shows) in [
        ("the hero photo", "locanda-hero__photo"),
        ("the hours", "locanda-hours"),
        (
            "the address links",
            "https://www.openstreetmap.org/search?query=",
        ),
        ("the book slot", "locanda-book"),
        ("its own wordmark", "fienile-wordmark"),
        ("Locanda's sheet", "/static/themes/locanda/css/locanda.css"),
    ] {
        assert!(page.contains(shows), "the child renders {what}");
    }
}
