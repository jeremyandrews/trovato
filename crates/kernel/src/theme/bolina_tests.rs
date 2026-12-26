//! Bolina (`themes/bolina`), the logbook theme: it loads whole within its
//! font budget, and its log row and latest position strip draw each cell an
//! entry has and leave out the ones it lacks.

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use serde_json::json;

use super::choice::{ThemeRow, build_map};
use super::registry::discover_with_refusals;
use super::settings::{FeaturedImages, HeaderStyle, PostList, Sidebar, font_kb};
use super::{ThemeEngine, scope_request};
use crate::models::tenant::DEFAULT_TENANT_ID;

pub(super) fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The engine every draw shares, since one takes seconds to load, with only
/// the themes drawn here.
static ENGINE: LazyLock<Mutex<ThemeEngine>> = LazyLock::new(|| {
    let stock = root().join("templates");
    let (mut themes, _) = discover_with_refusals(&[
        root().join("themes"),
        root().join("crates/kernel/tests/fixtures/bg46c_themes"),
    ]);
    themes.retain(|t| {
        ["bolina", "cronaca", "manuale", "manuale_child"].contains(&t.machine_name.as_str())
    });
    let engine = ThemeEngine::new(std::slice::from_ref(&stock), None, Default::default())
        .unwrap()
        .with_themes(themes, std::slice::from_ref(&stock), None);
    Mutex::new(engine)
});

/// `template` drawn by Bolina.
fn render(template: &str, context: serde_json::Value) -> String {
    draw("bolina", json!({}), template, context)
}

/// `template` drawn by `theme` with `settings` saved over its defaults,
/// inside a request's render scope (outside one every render is stock).
pub(super) fn draw(
    theme: &str,
    settings: serde_json::Value,
    template: &str,
    context: serde_json::Value,
) -> String {
    // A draw that failed left the engine whole.
    let engine = ENGINE.lock().unwrap_or_else(PoisonError::into_inner);
    draw_with(&engine, theme, settings, template, context)
}

/// [`draw`] by an engine of the caller's.
pub(super) fn draw_with(
    engine: &ThemeEngine,
    theme: &str,
    settings: serde_json::Value,
    template: &str,
    context: serde_json::Value,
) -> String {
    let rows = [
        ("theme_default".to_string(), json!(theme)),
        ("themes_extra".to_string(), json!([theme])),
        (
            format!("theme_settings.{theme}"),
            json!({ "v": 1, "values": settings }),
        ),
    ]
    .map(|(key, value)| ThemeRow {
        tenant_id: DEFAULT_TENANT_ID,
        key,
        value,
    });
    let map = build_map(&engine.themes(), &rows);
    assert_eq!(map.site(DEFAULT_TENANT_ID).theme, theme, "not refused");
    engine.set_map(map);
    let context = tera::Context::from_value(context).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(scope_request("/", async {
            engine.tera().render(template, &context).unwrap()
        }))
        .replace("&#x2F;", "/")
}

fn log() -> serde_json::Value {
    json!({
        "date": "2025-05-03",
        "weekday": "Saturday",
        "day": "May 3, 2025",
        "place": "Marina di Pisa, Tuscany",
        "conditions": "NW 8 kn, slight sea",
        "map_url": "https://www.openstreetmap.org/?mlat=43.6741&mlon=10.2733",
    })
}

#[test]
fn bolina_loads_with_its_options_palettes_and_font_budget() {
    let (themes, refused) = discover_with_refusals(&[root().join("themes")]);
    assert!(refused.is_empty(), "{refused:?}");
    let bolina = themes
        .iter()
        .find(|t| t.machine_name == "bolina")
        .expect("themes/bolina");
    let schema = &bolina.schema;
    let palettes: Vec<&str> = schema.palettes.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(palettes, ["bonaccia", "maestrale", "tramonto"]);
    let options = &schema.options;
    assert_eq!(
        options.post_list,
        [PostList::Log, PostList::Cards, PostList::Full]
    );
    assert_eq!(
        options.header_style,
        [HeaderStyle::Plain, HeaderStyle::Photo]
    );
    assert_eq!(options.sidebar, [Sidebar::None, Sidebar::Right]);
    assert_eq!(
        options.featured_images,
        [FeaturedImages::On, FeaturedImages::Off]
    );
    let d = &schema.defaults;
    let kb = font_kb(d.font_heading, d.font_body, schema.font_code);
    assert!(
        kb > 0 && kb <= schema.font_budget_kb,
        "{kb} KB against {}",
        schema.font_budget_kb
    );
}

#[test]
fn the_log_row_draws_its_cells_and_leaves_out_a_missing_one() {
    let row = |log: serde_json::Value| {
        render(
            "lens/summary.html",
            json!({
                "item": { "type": "demo_post", "title": "Leaving Marina di Pisa", "url": "/item/1" },
                "display": { "lens": { "layout": "stack", "regions": [
                    { "name": "main", "items": [
                        { "kind": "field", "field": { "html": "<h2 class=\"lens__title\">Leaving Marina di Pisa</h2>" } },
                    ] },
                ] } },
                "log": log,
            }),
        )
    };
    let html = row(log());
    let cells = [
        "datetime=\"2025-05-03\"",
        "Saturday",
        "May 3, 2025",
        "Marina di Pisa, Tuscany",
        "NW 8 kn, slight sea",
    ];
    let mut at = 0;
    for cell in cells {
        at += html[at..]
            .find(cell)
            .unwrap_or_else(|| panic!("{cell} after byte {at}: {html}"));
    }
    assert!(html.contains("Leaving Marina di Pisa</h2>"), "{html}");

    let html = row(json!({ "date": "2025-05-03", "weekday": "Saturday", "day": "May 3, 2025" }));
    assert!(html.contains("May 3, 2025"), "{html}");
    assert!(
        !html.contains("log-entry__place"),
        "no empty place cell: {html}"
    );
    assert!(
        !html.contains("log-entry__conditions"),
        "no empty conditions cell: {html}"
    );

    let html = row(json!({}));
    assert!(
        !html.contains("log-entry__data"),
        "no empty data line: {html}"
    );
}

#[test]
fn the_strip_shows_the_newest_entry_with_its_photo_first() {
    let strip = |image: Option<&str>| {
        render(
            "elements/latest-entry.html",
            json!({ "latest": {
                "title": "Home, and the list of things to fix",
                "url": "/item/2",
                "log": log(),
                "image": image,
            } }),
        )
    };
    let photo =
        "<figure class=\"look-image\"><img src=\"/files/a.jpg\" alt=\"The quay at dawn\"></figure>";
    let html = strip(Some(photo));
    let at = |needle: &str| {
        html.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {html}"))
    };
    assert!(
        at("latest-entry__photo") < at("latest-entry__text"),
        "photo at the inline start: {html}"
    );
    assert!(at("alt=\"The quay at dawn\"") < at("latest-entry__text"));
    at("href=\"/item/2\">Home, and the list of things to fix</a>");
    at("Marina di Pisa, Tuscany");
    at("datetime=\"2025-05-03\"");

    let html = strip(None);
    assert!(
        !html.contains("latest-entry__photo"),
        "no empty photo slot: {html}"
    );
    assert!(html.contains("latest-entry__text"), "{html}");
}
