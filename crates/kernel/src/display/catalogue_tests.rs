//! Every look of the catalogue, planned and drawn: for each, a value of a
//! type it accepts, what the plan prepares from it and what its template
//! (or the kernel) draws, with the stock templates and no database.

#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]

use std::collections::HashMap;

use serde_json::{Value, json};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use super::lens::{LensConfig, ResolvedLens};
use super::plan::{
    Author, Context, DisplayInput, ItemData, ItemMeta, Support, Term, TrailStep, TraversalPath,
};
use super::*;
use crate::theme::ThemeEngine;

const IMAGE: &str = "0193a5a0-0001-7000-8000-00000000000a";
const IMAGE_2: &str = "0193a5a0-0001-7000-8000-00000000000b";
const VIDEO: &str = "0193a5a0-0001-7000-8000-00000000000c";
const CAPTIONS: &str = "0193a5a0-0001-7000-8000-00000000000d";
const PDF: &str = "0193a5a0-0001-7000-8000-00000000000e";
const AUDIO: &str = "0193a5a0-0001-7000-8000-00000000000f";
const REMOTE: &str = "0193a5a0-0001-7000-8000-000000000010";
const DECORATIVE: &str = "0193a5a0-0001-7000-8000-000000000011";
const TARGET: &str = "0193a5a0-0001-7000-8000-0000000000aa";
const TERM: &str = "0193a5a0-0001-7000-8000-0000000000bb";
const ITEM: &str = "0193a5a0-0001-7000-8000-000000000001";

/// The looks the kernel draws whose output needs the page's other machinery
/// (plugin field kinds, nested lenses, block and page builder rendering,
/// compound sub-fields). Each is drawn in `full` byte for byte as before
/// lenses, which `item_render_parity_test` proves over every seeded item;
/// `reference_lens` is planned in `tests.rs` too.
const DRAWN_ELSEWHERE: &[&str] = &[
    "plugin_kind",
    "record_reference_template",
    "reference_lens",
    "blocks",
    "page_builder",
    "compound",
];

fn uuid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap()
}

fn engine() -> ThemeEngine {
    let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
    ThemeEngine::new(&[templates], None, Default::default()).unwrap()
}

fn support() -> Support {
    let file = |id: &str, mime: &str, name: &str, extra: Value| {
        let mut f = json!({
            "id": id, "url": format!("/files/{name}"), "mime": mime,
            "filename": name, "size": 2048,
        });
        if let (Some(f), Some(extra)) = (f.as_object_mut(), extra.as_object()) {
            f.extend(extra.clone());
        }
        (uuid(id), f)
    };
    let mut support = Support {
        files: HashMap::from([
            file(
                IMAGE,
                "image/jpeg",
                "harbour.jpg",
                json!({ "alt": "Boats at dawn", "width": 1200, "height": 800 }),
            ),
            file(IMAGE_2, "image/png", "gulls.png", json!({})),
            file(VIDEO, "video/mp4", "tide.mp4", json!({})),
            file(CAPTIONS, "text/vtt", "tide.vtt", json!({})),
            file(
                PDF,
                "application/pdf",
                "chart.pdf",
                json!({ "name": "Tide <chart>" }),
            ),
            file(
                AUDIO,
                "audio/mpeg",
                "talk.mp3",
                json!({ "name": "Talk", "transcript": { "value": "Low <tide>", "format": "plain_text" } }),
            ),
            file(
                DECORATIVE,
                "image/png",
                "sand.png",
                json!({ "alt": "", "source": "image" }),
            ),
            (
                uuid(REMOTE),
                json!({
                    "id": REMOTE, "url": "https://video.example/v", "mime": null,
                    "filename": null, "size": null, "name": "Far tide",
                }),
            ),
        ]),
        ..Support::default()
    };
    support.items.insert(
        uuid(TARGET),
        ItemData {
            id: Some(uuid(TARGET)),
            item_type: "page".into(),
            title: "The lighthouse".into(),
            fields: json!({}),
            definitions: Vec::new(),
            meta: ItemMeta {
                url: Some("/lighthouse".into()),
                ..ItemMeta::default()
            },
        },
    );
    support.terms.insert(
        uuid(TERM),
        Term {
            label: "Boats".into(),
            url: Some("/tags/boats".into()),
            trail: vec![
                TrailStep {
                    label: "Harbour".into(),
                    url: Some("/tags/harbour".into()),
                },
                TrailStep {
                    label: "Boats".into(),
                    url: Some("/tags/boats".into()),
                },
            ],
        },
    );
    support
}

/// One look drawing one field.
struct Case {
    look: &'static str,
    /// The field's name: `f`, or a pseudo field's.
    field: &'static str,
    /// The field's type; `None` for a pseudo field.
    ty: Option<FieldType>,
    value: Value,
    settings: Value,
    /// Other stored fields, and their types, a setting names.
    siblings: Vec<(&'static str, FieldType, Value)>,
    /// What the prepared values hold, as serialized JSON.
    plan: &'static [&'static str],
    /// What the drawn field holds.
    html: &'static [&'static str],
    /// What it must not hold.
    absent: &'static [&'static str],
}

fn case(look: &'static str, ty: FieldType, value: Value) -> Case {
    Case {
        look,
        field: "f",
        ty: Some(ty),
        value,
        settings: json!({}),
        siblings: Vec::new(),
        plan: &[],
        html: &[],
        absent: &[],
    }
}

fn pseudo(look: &'static str, field: &'static str) -> Case {
    Case {
        field,
        ty: None,
        ..case(look, FieldType::Text { max_length: None }, Value::Null)
    }
}

impl Case {
    fn settings(mut self, settings: Value) -> Self {
        self.settings = settings;
        self
    }
    fn plan(mut self, plan: &'static [&'static str]) -> Self {
        self.plan = plan;
        self
    }
    fn html(mut self, html: &'static [&'static str]) -> Self {
        self.html = html;
        self
    }
    fn absent(mut self, absent: &'static [&'static str]) -> Self {
        self.absent = absent;
        self
    }
    fn sibling(mut self, name: &'static str, ty: FieldType, value: Value) -> Self {
        self.siblings.push((name, ty, value));
        self
    }
}

fn text() -> FieldType {
    FieldType::Text { max_length: None }
}

fn long(value: &str) -> Value {
    json!({ "value": value, "format": "filtered_html" })
}

fn look_cases() -> Vec<Case> {
    let body = "<p>The harbour at <strong>dawn</strong> is quiet.</p><p>Second paragraph.</p>";
    vec![
        // Text.
        case("text_plain", text(), json!("Fish & <chips>")).html(&["Fish &amp; &lt;chips&gt;"]),
        case("text_formatted", FieldType::TextLong, long(body))
            .html(&["<strong>dawn</strong>", "Second paragraph."]),
        case("text_trimmed", text(), json!("one two three four five"))
            .settings(json!({ "length": 2, "unit": "words", "ellipsis": "…" }))
            .plan(&["one two…"])
            .html(&["one two…"])
            .absent(&["three"]),
        case("text_linked", text(), json!("Go <home>"))
            .plan(&["\"href\":\"/harbour\""])
            .html(&["<a href=\"/harbour\">Go &lt;home&gt;<span class=\"visually-hidden\">: Item 0193</span></a>"]),
        case("text_trimmed_formatted", FieldType::TextLong, long(body))
            .settings(json!({ "length": 4, "unit": "words" }))
            .html(&["<p>The harbour at <strong>dawn</strong>…</p>"])
            .absent(&["Second"]),
        case("text_summary_or_trimmed", FieldType::TextLong, long(body))
            .settings(json!({ "summary_field": "s", "length": 3, "unit": "words", "plain": true }))
            .sibling("s", text(), json!("A <b>short</b> summary"))
            // Plain text: the stored summary's tags stripped, as feeds read it.
            .html(&["A short summary"])
            .absent(&["harbour", "<b>", "&lt;b"]),
        case("text_summary_or_trimmed", FieldType::TextLong, long(body))
            .settings(json!({ "length": 3, "unit": "words", "plain": true, "ellipsis": "..." }))
            .html(&["The harbour at..."])
            .absent(&["<strong>", "Second"]),
        // Numbers.
        // An integer beyond a float's 53 bits keeps every digit.
        case(
            "number",
            FieldType::Integer,
            json!(9_007_199_254_740_993_u64),
        )
        .plan(&["9,007,199,254,740,993"])
        .html(&["9,007,199,254,740,993"]),
        case("number", FieldType::Float, json!(1234567.891))
            .settings(json!({ "scale": 2, "prefix": "~", "suffix": " kg" }))
            .plan(&["~1,234,567.89 kg"])
            .html(&["~1,234,567.89 kg"]),
        case("number_compact", FieldType::Integer, json!(1_260_000))
            .plan(&["1.3M"])
            .html(&["1.3M"]),
        case("percent", FieldType::Float, json!(0.256))
            .settings(json!({ "scale": 1 }))
            .plan(&["25.6%"])
            .html(&["25.6%"]),
        case("currency", FieldType::Float, json!(1234.5))
            .settings(json!({ "currency": "EUR" }))
            .plan(&["€1,234.50"])
            .html(&["€1,234.50"]),
        // Booleans.
        case("boolean_label", FieldType::Boolean, json!(true))
            .settings(json!({ "true_label": "Open", "false_label": "Closed" }))
            .html(&["Open"]),
        case("boolean_icon", FieldType::Boolean, json!(false)).html(&["No"]),
        case("boolean_if_true", FieldType::Boolean, json!(false))
            .plan(&["[]"])
            .absent(&["No", "Yes"]),
        // Dates. 2030-01-15T12:00:00Z.
        case("date", FieldType::Date, json!(1_894_708_800))
            .settings(json!({ "preset": "long" }))
            .html(&["<time datetime=\"2030-01-15T12:00:00Z\">January 15, 2030</time>"]),
        case("date_custom", FieldType::Date, json!(1_894_708_800))
            .settings(json!({ "pattern": "DD/MM/YYYY" }))
            .html(&["15/01/2030"]),
        case(
            "date_relative",
            FieldType::Date,
            json!(1_894_708_800 - 3 * 86_400),
        )
        .settings(json!({ "granularity": "days" }))
        .plan(&["\"count\":3", "\"unit\":\"days\""])
        .html(&["3 days ago"]),
        case("date_iso", FieldType::Date, json!(1_894_708_800)).html(&["2030-01-15T12:00:00Z"]),
        case("date_range", FieldType::Date, json!(1_894_708_800))
            .settings(json!({ "end_field": "end", "preset": "medium" }))
            .sibling("end", FieldType::Date, json!(1_894_708_800 + 2 * 86_400))
            .html(&["Jan 15, 2030", "Jan 17, 2030"]),
        case("date_badge", FieldType::Date, json!(1_894_708_800))
            .plan(&["\"day\":15", "\"month\":\"Jan\""])
            .html(&["15", "Jan", "2030"]),
        case(
            "datetime",
            FieldType::DateTime,
            json!({ "value": "2030-01-15T22:00", "zone": "America/New_York", "utc": "2030-01-16T03:00:00Z" }),
        )
        .html(&["Tuesday 15 January 2030, 22:00 EST", "datetime=\"2030-01-16T03:00:00Z\""]),
        // Contact.
        case(
            "contact_link",
            FieldType::Telephone,
            json!({ "value": "+41 44 123 45 67" }),
        )
        .html(&["href=\"tel:+41441234567\""]),
        case(
            "contact_link",
            FieldType::Email,
            json!("harbour@example.com"),
        )
        .html(&["href=\"mailto:harbour@example.com\""]),
        case(
            "contact_plain",
            FieldType::Email,
            json!("harbour@example.com"),
        )
        .html(&["harbour@example.com"])
        .absent(&["mailto:"]),
        // Links.
        case(
            "link",
            FieldType::Link,
            json!({ "uri": "https://example.com/tides", "title": "Tides" }),
        )
        .settings(json!({ "nofollow": true, "new_tab": "always" }))
        .html(&[
            "href=\"https://example.com/tides\"",
            "nofollow",
            "target=\"_blank\"",
            "Tides",
        ]),
        case(
            "link_button",
            FieldType::Link,
            json!({ "uri": "https://example.com/tides", "title": "Tides" }),
        )
        .html(&["href=\"https://example.com/tides\"", "Tides"]),
        case(
            "link_url",
            FieldType::Link,
            json!({ "uri": "https://example.com/tides", "title": "Tides" }),
        )
        .html(&["https://example.com/tides"])
        .absent(&["<a "]),
        case(
            "link_url",
            FieldType::Link,
            json!({ "uri": "javascript:alert(1)" }),
        )
        .settings(json!({ "linked": true }))
        .absent(&["href=\"javascript"]),
        // Lists.
        case("list_label", FieldType::List, json!("red")).html(&["Red"]),
        case("list_key", FieldType::List, json!("red"))
            .html(&["red"])
            .absent(&["Red"]),
        case("list_chips", FieldType::List, json!(["red", "blue"]))
            .settings(json!({}))
            .html(&["Red", "Blue", "chip"]),
        // Files.
        case("file_link", FieldType::File, json!(PDF))
            .html(&["href=\"/files/chart.pdf\"", "chart.pdf"]),
        case("file_table", FieldType::File, json!([PDF, IMAGE]))
            .plan(&["2.0 KB"])
            .html(&["<table", "chart.pdf", "harbour.jpg", "application/pdf"]),
        case("media_player", FieldType::File, json!([VIDEO, CAPTIONS]))
            .settings(json!({ "autoplay": true, "muted": true }))
            .html(&[
                "<video",
                "src=\"/files/tide.mp4\"",
                "<track",
                "/files/tide.vtt",
                "muted",
                "autoplay",
            ]),
        case("image", FieldType::File, json!(IMAGE))
            .settings(json!({ "link": "lightbox", "loading": "eager" }))
            .html(&[
                "src=\"/files/harbour.jpg\"",
                "alt=\"Boats at dawn\"",
                "loading=\"eager\"",
                "width=\"1200\"",
                "data-behaviour=\"lightbox\"",
            ]),
        case("image", FieldType::File, json!(IMAGE_2))
            .settings(json!({ "caption_field": "c" }))
            .sibling("c", text(), json!("Gulls & <em>terns</em>"))
            .html(&["alt=\"\"", "<figcaption>Gulls &amp; terns</figcaption>"]),
        // Without alt text an image is decorative, unless it is a link's
        // only content: the link is then named by the item's title.
        case("image", FieldType::File, json!(IMAGE_2))
            .settings(json!({ "link": "item" }))
            .html(&["alt=\"Item "])
            .absent(&["visually-hidden"]),
        // With one, the link to the item is named by the title as well, so
        // two items showing one photo are two names.
        case("image", FieldType::File, json!(IMAGE))
            .settings(json!({ "link": "item" }))
            .html(&["alt=\"Boats at dawn\"", "<span class=\"visually-hidden\">: Item 0193</span></a>"]),
        case("image", FieldType::File, json!(PDF))
            .plan(&["[]"])
            .absent(&["<img"]),
        // Lazy outside a hero lens unless it is the page's first image
        // (`docs/design/display.md`, "Performance rules").
        case("image_background", FieldType::File, json!(IMAGE))
            .html(&["alt=\"\"", "Boats at dawn", "loading=\"lazy\""])
            .absent(&["fetchpriority"]),
        case("image_url", FieldType::File, json!(IMAGE))
            .html(&["/files/harbour.jpg"])
            .absent(&["<img"]),
        case("image_carousel", FieldType::File, json!([IMAGE, IMAGE_2])).html(&[
            "data-behaviour=\"carousel\"",
            "harbour.jpg",
            "gulls.png",
        ]),
        case("image_gallery", FieldType::File, json!([IMAGE, IMAGE_2])).html(&[
            "data-behaviour=\"lightbox\"",
            "harbour.jpg",
            "gulls.png",
        ]),
        // References.
        case(
            "reference_label",
            FieldType::RecordReference("page".into()),
            json!(TARGET),
        )
        .settings(json!({ "link": false }))
        .html(&["The lighthouse"])
        .absent(&["<a "]),
        case(
            "reference_id",
            FieldType::RecordReference("page".into()),
            json!(TARGET),
        )
        .html(&[TARGET]),
        case(
            "reference_chips",
            FieldType::RecordReference("page".into()),
            json!(TARGET),
        )
        .html(&["href=\"/lighthouse\"", "The lighthouse", "chip"]),
        // Categories.
        case(
            "category_label",
            FieldType::CategoryReference("tags".into()),
            json!(TERM),
        )
        .html(&["Boats"])
        .absent(&["<a "]),
        case(
            "category_link",
            FieldType::CategoryReference("tags".into()),
            json!(TERM),
        )
        .html(&["href=\"/tags/boats\"", "Boats"]),
        case(
            "category_chip",
            FieldType::CategoryReference("tags".into()),
            json!(TERM),
        )
        .html(&["chip", "Boats"]),
        case(
            "category_trail",
            FieldType::CategoryReference("tags".into()),
            json!(TERM),
        )
        .html(&["href=\"/tags/harbour\"", "Harbour", "Boats"]),
        // The item's own data.
        pseudo("title", "title")
            .settings(json!({ "heading_level": 3, "link": true }))
            .html(&["<h3 class=\"lens__title\"><a href=\"/harbour\">The &lt;harbour&gt;</a></h3>"]),
        pseudo("author", "author").html(&["by", "href=\"/user/ann\"", "Ann"]),
        pseudo("read_more", "read_more")
            .settings(json!({ "text": "Continue" }))
            .html(&["href=\"/harbour\"", "Continue", "visually-hidden"]),
        pseudo("excerpt", "excerpt").html(&["<mark>harbour</mark> at dawn"]),
    ]
}

/// The `media_figure` look's cases.
fn media_cases() -> Vec<Case> {
    vec![
        // A media item's figure: the item's alt text, a formatted caption,
        // and the credit in its own span; no label, no alt text as words.
        case("media_figure", FieldType::File, json!(IMAGE))
            .settings(json!({ "alt_field": "a", "caption_field": "c", "credit_field": "cr" }))
            .sibling("a", text(), json!("Item alt"))
            .sibling("c", text(), json!("Gulls"))
            .sibling("cr", text(), json!("Ann <b>"))
            .html(&[
                "<figure class=\"media\">",
                "alt=\"Item alt\"",
                "<figcaption>",
                "Gulls",
                "<span class=\"media__credit\">Ann &lt;b&gt;</span>",
            ])
            .absent(&["Boats at dawn", "field__label"]),
        case("media_figure", FieldType::File, json!(IMAGE))
            .settings(json!({ "alt_field": "a" }))
            .sibling("a", text(), json!("  "))
            .html(&["alt=\"Boats at dawn\""])
            .absent(&["<figcaption"]),
        // A media item by what it holds; one that is not there is skipped.
        case("media", FieldType::Media, json!([IMAGE, TARGET, IMAGE_2]))
            .html(&[
                "harbour.jpg",
                "alt=\"Boats at dawn\"",
                "gulls.png",
                "alt=\"\"",
            ])
            .absent(&["<a ", TARGET]),
        case("media", FieldType::Media, json!(PDF))
            .html(&[
                "href=\"/files/chart.pdf\"",
                "type=\"application/pdf\"",
                "Tide &lt;chart&gt;</a>",
                "(2.0 KB)",
            ])
            .absent(&["<img"]),
        case("media", FieldType::Media, json!(AUDIO)).html(&[
            "<audio",
            "Transcript of Talk",
            "Low &lt;tide&gt;",
            "id=\"transcript-",
        ]),
        case("media", FieldType::Media, json!(REMOTE))
            .html(&["<a href=\"https://video.example/v\">Far tide</a>"])
            .absent(&["<video", "field__file-size"]),
        // A decorative one stays decorative in a link, which the title names.
        case("media", FieldType::Media, json!(DECORATIVE))
            .settings(json!({ "link": "item" }))
            .html(&[
                "alt=\"\"",
                "<span class=\"visually-hidden\">Item 0193</span></a>",
            ]),
        case("media", FieldType::Media, json!(DECORATIVE))
            .settings(json!({ "link": "file" }))
            .html(&[
                "alt=\"\"",
                "<span class=\"visually-hidden\">Item 0193</span></a>",
            ]),
        case("image", FieldType::Media, json!(DECORATIVE))
            .settings(json!({ "link": "lightbox" }))
            .html(&[
                "alt=\"\"",
                "<span class=\"visually-hidden\">Item 0193</span></a>",
            ]),
        case("image_gallery", FieldType::Media, json!(DECORATIVE)).html(&[
            "alt=\"\"",
            "<span class=\"visually-hidden\">Item 0193</span></a>",
        ]),
        case("image_carousel", FieldType::Media, json!(DECORATIVE)).html(&[
            "alt=\"\"",
            "<span class=\"visually-hidden\">Item 0193</span></a>",
        ]),
        case("image_gallery", FieldType::Media, json!([IMAGE, REMOTE]))
            .html(&["harbour.jpg"])
            .absent(&["video.example"]),
        case("file_table", FieldType::Media, json!([PDF, REMOTE]))
            .html(&["chart.pdf"])
            .absent(&["video.example"]),
        case("media_figure", FieldType::File, json!(PDF))
            .html(&["href=\"/files/chart.pdf\"", "chart.pdf", "(2.0 KB)"])
            .absent(&["<img", "<figure"]),
    ]
}

/// Plan and draw `case` in the `summary` lens.
fn run(case: &Case, theme: &ThemeEngine) -> (String, String) {
    let mut definitions = Vec::new();
    let mut fields = serde_json::Map::new();
    if let Some(ty) = &case.ty {
        let mut def = FieldDefinition::new(case.field, ty.clone()).label("F");
        if matches!(ty, FieldType::List) {
            def = def.allowed_values(&[("red", "Red"), ("blue", "Blue")]);
        }
        definitions.push(def);
        fields.insert(case.field.into(), case.value.clone());
    }
    for (name, ty, value) in &case.siblings {
        definitions.push(FieldDefinition::new(name, ty.clone()));
        fields.insert((*name).into(), value.clone());
    }
    let item = ItemData {
        id: Some(uuid(ITEM)),
        item_type: "t".into(),
        title: if case.ty.is_none() {
            "The <harbour>".into()
        } else {
            "Item 0193".into()
        },
        fields: Value::Object(fields),
        definitions,
        meta: ItemMeta {
            url: Some("/harbour".into()),
            created: Some(1_894_708_800),
            changed: Some(1_894_708_800),
            author: Some(Author {
                name: "Ann".into(),
                url: Some("/user/ann".into()),
            }),
            type_label: Some("Post".into()),
            excerpt: Some("<mark>harbour</mark> at dawn".into()),
            comment: false,
        },
    };
    let config: LensConfig = serde_json::from_value(json!({
        "fields": [{ "field": case.field, "look": case.look, "settings": case.settings, "label": "hidden" }]
    }))
    .unwrap();
    let lens = ResolvedLens {
        lens: lens::SUMMARY.into(),
        config,
        generated: false,
        version: 1,
    };
    let visibility = plan::FieldVisibility::of_filtered(&item.fields);
    let support = support();
    let context = Context {
        now: 1_894_708_800,
        ..Context::default()
    };
    let mut tree = plan::plan_display(&DisplayInput {
        item: &item,
        lens: &lens,
        visibility: &visibility,
        locale: "en",
        support: &support,
        context: &context,
        path: TraversalPath::starting_at(item.id),
    });
    let node = tree.lens.fields().find(|f| f.field == case.field);
    let planned = node
        .map(|n| serde_json::to_string(&n.values).unwrap())
        .unwrap_or_default();
    draw::draw(&mut tree, theme);
    // Tera escapes `/` as `&#x2F;`, which a browser reads as `/`.
    let html = tree
        .lens
        .fields()
        .find(|f| f.field == case.field)
        .map(|n| n.html.replace("&#x2F;", "/"))
        .unwrap_or_default();
    (planned, html)
}

/// The cases of the page wide lightbox link and the open in maps look,
/// apart from [`cases`] so a change to them is a change to these alone.
fn lightbox_and_maps_cases() -> Vec<Case> {
    vec![
        // A lightbox link carries its sequence, group label mode and caption.
        case("image", FieldType::File, json!(IMAGE))
            .settings(json!({ "link": "lightbox", "sequence": "page", "group_label": "group", "caption_field": "c" }))
            .sibling("c", text(), json!("Kitchen & garden"))
            .html(&[
                "data-sequence=\"page\"",
                "data-group-label=\"group\"",
                "data-caption=\"Kitchen &amp; garden\"",
                "data-label-close=\"Close\"",
            ]),
        // A place: a plugin point's parts, or a Float pair; the Apple link
        // always carries the destination, the start when set, and driving.
        case(
            "open_in_maps",
            FieldType::Plugin { kind: "geo:point".into() },
            json!({ "lat": 43.4187, "lon": 11.0021, "label": "Casa & Orto" }),
        )
        .settings(json!({ "origin_latitude": 43.3, "origin_longitude": 11.1, "origin_label": "The station", "openstreetmap": true }))
        .html(&[
            "data-behaviour=\"open_in_maps\"",
            "<summary class=\"look-maps__button\"><span class=\"look-maps__label\">Casa &amp; Orto</span>",
            "href=\"https://maps.apple.com/directions?source=43.3,11.1&amp;destination=43.4187,11.0021&amp;mode=driving\"",
            "href=\"https://www.google.com/maps/dir/?api=1&amp;origin=43.3,11.1&amp;destination=43.4187,11.0021&amp;travelmode=driving\"",
            "openstreetmap.org/directions",
            "Directions from The station",
            "Open in Apple Maps",
        ]),
        case("open_in_maps", FieldType::Float, json!(43.5))
            .settings(json!({ "longitude_field": "lon", "openstreetmap": false }))
            .sibling("lon", FieldType::Float, json!(11.25))
            .html(&[
                "href=\"https://maps.apple.com/directions?destination=43.5,11.25&amp;mode=driving\"",
                "href=\"https://www.google.com/maps/dir/?api=1&amp;destination=43.5,11.25&amp;travelmode=driving\"",
            ])
            .absent(&["source=", "origin=", "openstreetmap"]),
        // Without a longitude there is no place, so nothing is drawn.
        case("open_in_maps", FieldType::Float, json!(43.5))
            .plan(&["[]"])
            .absent(&["<details"]),
        // A named latitude field that holds no number is no place either:
        // the field the look is on (a distance here) never stands in.
        case("open_in_maps", FieldType::Float, json!(12))
            .settings(json!({ "latitude_field": "lat", "longitude_field": "lon" }))
            .sibling("lat", text(), json!("not a number"))
            .sibling("lon", FieldType::Float, json!(11))
            .plan(&["[]"])
            .absent(&["<details", "destination="]),
        case("open_in_maps", FieldType::Float, json!(12))
            .settings(json!({ "latitude_field": "missing", "longitude_field": "lon" }))
            .sibling("lon", FieldType::Float, json!(11))
            .plan(&["[]"])
            .absent(&["<details", "destination="]),
        // Named and present, the latitude field is read, not this one.
        case("open_in_maps", FieldType::Float, json!(12))
            .settings(json!({ "latitude_field": "lat", "longitude_field": "lon" }))
            .sibling("lat", FieldType::Float, json!(43.25))
            .sibling("lon", FieldType::Float, json!(11))
            .html(&["destination=43.25,11&amp;"]),
        // A map of every place a field holds: the region named for screen
        // readers, each place with its coordinates, its name escaped (markup
        // and quotes in it are text) and its maps menu, the same markup and
        // addresses `open_in_maps` draws.
        case(
            "map",
            FieldType::Plugin { kind: "geo:point".into() },
            json!([
                { "lat": 43.4677, "lon": 11.0432, "label": "Bar \"Il Gallo\" <b onclick=\"x()\">& Co</b>" },
                { "lat": 43.47, "lon": 11.04, "label": "Casa" },
            ]),
        )
        .settings(json!({ "height": "large", "zoom": 12 }))
        .html(&[
            "<div class=\"map map--large\" data-behaviour=\"map\" role=\"region\" aria-label=\"Map",
            "data-zoom=\"12\"",
            "data-label-zoom-in=\"Zoom in\"",
            "<ul class=\"map__places\"><li class=\"map__place\" data-lat=\"43.4677\" data-lon=\"11.0432\"><span class=\"map__name\">Bar &quot;Il Gallo&quot; &lt;b onclick=&quot;x()&quot;&gt;&amp; Co&lt;/b&gt;</span>",
            "<details class=\"look-maps\" data-behaviour=\"open_in_maps\"><summary class=\"look-maps__button\"><span class=\"look-maps__label\">Bar &quot;Il Gallo&quot;",
            "href=\"https://maps.apple.com/directions?destination=43.4677,11.0432&amp;mode=driving\"",
            "data-lat=\"43.47\" data-lon=\"11.04\"><span class=\"map__name\">Casa</span>",
        ])
        .absent(&["<b onclick", "data-number", "style="]),
        // One place from a Float pair, numbered, without the menu.
        case("map", FieldType::Float, json!(43.5))
            .settings(json!({ "longitude_field": "lon", "menu": false, "numbered": true }))
            .sibling("lon", FieldType::Float, json!(11.25))
            .html(&[
                "<div class=\"map map--medium\"",
                "data-zoom=\"15\"",
                "<ol class=\"map__places\"><li class=\"map__place\" data-lat=\"43.5\" data-lon=\"11.25\" data-number=\"1\">",
            ])
            .absent(&["<details", "maps.apple.com"]),
        // No place, no map.
        case("map", FieldType::Float, json!(43.5))
            .plan(&["[]"])
            .absent(&["data-behaviour"]),
    ]
}

#[test]
fn every_look_plans_and_draws_its_value() {
    let theme = engine();
    let mut failures = Vec::new();
    for case in look_cases()
        .into_iter()
        .chain(media_cases())
        .chain(lightbox_and_maps_cases())
    {
        let (planned, html) = run(&case, &theme);
        let name = format!("{} ({:?})", case.look, case.value);
        for want in case.plan {
            if !planned.contains(want) {
                failures.push(format!("{name}: plan lacks {want:?}: {planned}"));
            }
        }
        for want in case.html {
            if !html.contains(want) {
                failures.push(format!("{name}: html lacks {want:?}: {html}"));
            }
        }
        for unwanted in case.absent {
            if html.contains(unwanted) {
                failures.push(format!("{name}: html holds {unwanted:?}: {html}"));
            }
        }
        // Every drawn look carries the field wrapper and its look class,
        // unless it drew nothing.
        if !html.is_empty()
            && super::looks::find(case.look)
                .is_some_and(|l| l.draw() == super::looks::Draw::Template)
        {
            let class = format!("field--look-{}", case.look);
            if !html.contains(&class) {
                failures.push(format!("{name}: no {class}: {html}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A table in formatted text keeps its caption through Filtered HTML and
/// scrolls inside its own box, which a keyboard can focus and a screen
/// reader names by the caption, or "Table" without one.
#[test]
fn a_formatted_table_scrolls_in_a_box_named_by_its_caption() {
    let theme = engine();
    for (body, want) in [
        (
            "<table><caption>Tides at <em>\"Gorgona\"</em></caption><tr><td>1</td></tr></table>",
            "<div class=\"table-scroll\" tabindex=\"0\" role=\"region\" aria-label=\"Tides at &quot;Gorgona&quot;\"><table><caption>",
        ),
        (
            "<table><tr><td>1</td></tr></table>",
            "<div class=\"table-scroll\" tabindex=\"0\" role=\"region\" aria-label=\"Table\"><table>",
        ),
    ] {
        let (_, html) = run(
            &case("text_formatted", FieldType::TextLong, long(body)),
            &theme,
        );
        assert!(
            html.contains(want) && html.contains("</table></div>"),
            "{html}"
        );
    }
}

#[test]
fn every_look_of_the_catalogue_has_a_case() {
    let covered: std::collections::BTreeSet<&str> = look_cases()
        .iter()
        .chain(&media_cases())
        .chain(&lightbox_and_maps_cases())
        .map(|c| c.look)
        .collect();
    let missing: Vec<&str> = super::looks::all()
        .iter()
        .map(|l| l.name())
        .filter(|name| !covered.contains(name) && !DRAWN_ELSEWHERE.contains(name))
        .collect();
    assert!(missing.is_empty(), "looks with no case: {missing:?}");
}

/// The generic settings every look takes: values cut and joined, a class,
/// the label placed, and nothing at all when empty unless asked.
#[test]
fn the_generic_settings_apply_to_every_look() {
    let theme = engine();
    let mut c = case(
        "list_key",
        FieldType::List,
        json!(["red", "blue", "green", "gold"]),
    );
    let draw = |c: &Case, extra: Value| {
        let mut config = json!({ "field": "f", "look": c.look, "label": "above" });
        if let (Some(config), Some(extra)) = (config.as_object_mut(), extra.as_object()) {
            config.extend(extra.clone());
        }
        let config: LensConfig = serde_json::from_value(json!({ "fields": [config] })).unwrap();
        let defs = vec![FieldDefinition::new("f", FieldType::List).label("Colours")];
        let item = ItemData {
            id: Some(uuid(ITEM)),
            item_type: "t".into(),
            title: "T".into(),
            fields: json!({ "f": c.value }),
            definitions: defs,
            meta: ItemMeta::default(),
        };
        let lens = ResolvedLens {
            lens: lens::SUMMARY.into(),
            config,
            generated: false,
            version: 1,
        };
        let visibility = plan::FieldVisibility::of_filtered(&item.fields);
        let support = Support::default();
        let context = Context::default();
        let mut tree = plan::plan_display(&DisplayInput {
            item: &item,
            lens: &lens,
            visibility: &visibility,
            locale: "en",
            support: &support,
            context: &context,
            path: TraversalPath::starting_at(item.id),
        });
        draw::draw(&mut tree, &theme);
        tree.lens
            .fields()
            .next()
            .map(|f| f.html.replace("&#x2F;", "/"))
            .unwrap_or_default()
    };

    let html = draw(
        &c,
        json!({ "values": { "first": 2, "offset": 1, "join": "ol" }, "class": null }),
    );
    assert!(html.contains("<ol class=\"field__items\">"), "{html}");
    assert!(html.contains("blue") && html.contains("green"), "{html}");
    assert!(!html.contains(">red<") && !html.contains("gold"), "{html}");
    assert!(html.contains("Colours"), "the label above: {html}");

    let html = draw(
        &c,
        json!({ "values": { "separator": " / " }, "label": "visually_hidden" }),
    );
    assert!(html.contains("red / blue / green / gold"), "{html}");
    assert!(html.contains("visually-hidden"), "{html}");

    c.value = json!([]);
    assert_eq!(draw(&c, json!({})), "", "empty draws nothing");
    let html = draw(&c, json!({ "hide_empty": false }));
    assert!(
        html.contains("field--look-list_key") && html.contains("Colours"),
        "{html}"
    );
}

/// A field the viewer may not see is absent from every lens: from the
/// generated default of each core lens, and from every look that reads a
/// second field through a setting (a summary, a caption, a range's end),
/// though its value is still in the item the plan is handed.
#[test]
fn a_denied_field_is_absent_from_every_lens() {
    const SECRET: &str = "zqsecretvalue";
    let theme = engine();
    let definitions = vec![
        FieldDefinition::new("field_body", FieldType::TextLong).label("Body"),
        FieldDefinition::new("field_summary", text()).label("Summary"),
        FieldDefinition::new("field_image", FieldType::File).label("Image"),
        FieldDefinition::new("field_caption", text()).label("Caption"),
        FieldDefinition::new("field_when", FieldType::Date).label("When"),
        FieldDefinition::new("field_until", FieldType::Date).label("Until"),
        FieldDefinition::new("field_notes", text()).label(SECRET),
    ];
    let fields = json!({
        "field_body": long(&format!("<p>Body {SECRET}</p>")),
        "field_summary": format!("Summary {SECRET}"),
        "field_image": IMAGE,
        "field_caption": format!("Caption {SECRET}"),
        "field_when": 1_894_708_800,
        // 1 Feb 2041: a year that appears nowhere else.
        "field_until": 2_243_376_000_i64,
        "field_notes": SECRET,
    });
    let item = ItemData {
        id: Some(uuid(ITEM)),
        item_type: "t".into(),
        title: "Visible".into(),
        fields,
        definitions: definitions.clone(),
        meta: ItemMeta {
            url: Some("/visible".into()),
            created: Some(1_894_708_800),
            ..ItemMeta::default()
        },
    };
    // Every field but the four the viewer may not see.
    let visibility = plan::FieldVisibility::allow(["field_image", "field_when"]);
    let configured: LensConfig = serde_json::from_value(json!({
        "fields": [
            { "field": "field_image", "look": "image", "settings": { "caption_field": "field_caption" } },
            { "field": "field_when", "look": "date_range", "settings": { "end_field": "field_until" } },
            { "field": "field_image", "look": "image_url" },
            { "field": "field_body", "look": "text_summary_or_trimmed", "settings": { "summary_field": "field_summary" } },
            { "field": "field_notes", "look": "text_plain" }
        ]
    }))
    .unwrap();
    let mut lenses: Vec<ResolvedLens> = lens::KERNEL_LENSES
        .iter()
        .map(|name| ResolvedLens::generated(name, &definitions))
        .collect();
    lenses.push(ResolvedLens {
        lens: lens::SUMMARY.into(),
        config: configured,
        generated: false,
        version: 1,
    });
    let support = support();
    let context = Context::default();
    for lens in &lenses {
        let mut tree = plan::plan_display(&DisplayInput {
            item: &item,
            lens,
            visibility: &visibility,
            locale: "en",
            support: &support,
            context: &context,
            path: TraversalPath::starting_at(item.id),
        });
        draw::draw(&mut tree, &theme);
        let planned = serde_json::to_string(&tree).unwrap();
        let html = tree.lens.html();
        for (what, text) in [("plan", &planned), ("html", &html)] {
            assert!(
                !text.contains(SECRET),
                "{}: {what} holds the denied value: {text}",
                lens.lens
            );
            assert!(
                !text.contains("2041"),
                "{}: {what} holds the denied end date: {text}",
                lens.lens
            );
        }
        if !lens.generated {
            // Not vacuous: what the viewer may see is drawn.
            assert!(
                html.contains("harbour.jpg") && html.contains("2030"),
                "{html}"
            );
        }
    }
}

/// A summary entry whose body the viewer may not see, or the item does not
/// hold, draws the summary field instead of vanishing; a carousel whose
/// images open a lightbox asks for the lightbox behaviour.
#[test]
fn the_summary_shows_without_its_body_and_a_carousel_asks_for_its_lightbox() {
    let theme = engine();
    let definitions = vec![
        FieldDefinition::new("field_body", FieldType::TextLong).label("Body"),
        FieldDefinition::new("field_summary", text()).label("Summary"),
        FieldDefinition::new("field_images", FieldType::File).label("Images"),
    ];
    let lens = ResolvedLens::generated(lens::SUMMARY, &definitions);
    let support = support();
    let context = Context::default();
    let draw_with = |fields: serde_json::Value, visibility: &plan::FieldVisibility| {
        let item = ItemData {
            id: Some(uuid(ITEM)),
            item_type: "t".into(),
            title: "Visible".into(),
            fields,
            definitions: definitions.clone(),
            meta: ItemMeta::default(),
        };
        let mut tree = plan::plan_display(&DisplayInput {
            item: &item,
            lens: &lens,
            visibility,
            locale: "en",
            support: &support,
            context: &context,
            path: TraversalPath::starting_at(item.id),
        });
        draw::draw(&mut tree, &theme);
        tree.lens.html()
    };
    let both = json!({ "field_body": long("<p>The body</p>"), "field_summary": "The summary" });
    let hidden_body = draw_with(both, &plan::FieldVisibility::allow(["field_summary"]));
    assert!(
        hidden_body.contains("The summary") && !hidden_body.contains("The body"),
        "{hidden_body}"
    );
    let no_body = draw_with(
        json!({ "field_summary": "The summary" }),
        &plan::FieldVisibility::allow(["field_body", "field_summary"]),
    );
    assert!(no_body.contains("The summary"), "{no_body}");

    let carousel: LensConfig = serde_json::from_value(json!({
        "fields": [{ "field": "field_images", "look": "image_carousel" }]
    }))
    .unwrap();
    let carousel = ResolvedLens {
        lens: lens::FULL.into(),
        config: carousel,
        generated: false,
        version: 1,
    };
    let item = ItemData {
        id: Some(uuid(ITEM)),
        item_type: "t".into(),
        title: "Visible".into(),
        fields: json!({ "field_images": [IMAGE, IMAGE_2] }),
        definitions: definitions.clone(),
        meta: ItemMeta::default(),
    };
    let tree = plan::plan_display(&DisplayInput {
        item: &item,
        lens: &carousel,
        visibility: &plan::FieldVisibility::allow(["field_images"]),
        locale: "en",
        support: &support,
        context: &context,
        path: TraversalPath::starting_at(item.id),
    });
    let behaviours = serde_json::to_string(&tree.behaviours).unwrap();
    assert!(
        behaviours.contains("lightbox") && behaviours.contains("carousel"),
        "{behaviours}"
    );
}

/// Planning reads the registry's lens names only for a look with a lens
/// setting, not once per field drawn.
#[test]
fn planning_reads_the_lens_names_only_for_a_lens_setting() {
    let definitions = vec![
        FieldDefinition::new("field_body", FieldType::TextLong).label("Body"),
        FieldDefinition::new("field_summary", text()).label("Summary"),
        FieldDefinition::new("field_when", FieldType::Date).label("When"),
    ];
    let item = ItemData {
        id: Some(uuid(ITEM)),
        item_type: "t".into(),
        title: "Visible".into(),
        fields: json!({
            "field_body": long("<p>The body</p>"),
            "field_summary": "The summary",
            "field_when": 1_894_708_800,
        }),
        definitions: definitions.clone(),
        meta: ItemMeta::default(),
    };
    let support = support();
    let context = Context::default();
    let visibility = plan::FieldVisibility::allow(["field_body", "field_summary", "field_when"]);
    let before = super::store::NAME_READS.with(std::cell::Cell::get);
    for name in lens::KERNEL_LENSES {
        let lens = ResolvedLens::generated(name, &definitions);
        plan::plan_display(&DisplayInput {
            item: &item,
            lens: &lens,
            visibility: &visibility,
            locale: "en",
            support: &support,
            context: &context,
            path: TraversalPath::starting_at(item.id),
        });
    }
    assert_eq!(super::store::NAME_READS.with(std::cell::Cell::get), before);
}

/// A summary row of an item with `fields`, its `field_summary` drawn.
fn summary_row(fields: Value) -> (super::tree::DisplayTree, ItemData) {
    let theme = engine();
    let definitions = vec![FieldDefinition::new("field_summary", text()).label("Summary")];
    let item = ItemData {
        id: Some(uuid(ITEM)),
        item_type: "t".into(),
        title: "Visible".into(),
        fields,
        definitions: definitions.clone(),
        meta: ItemMeta::default(),
    };
    let lens = ResolvedLens::generated(lens::SUMMARY, &definitions);
    let support = support();
    let context = Context::default();
    let mut tree = plan::plan_display(&DisplayInput {
        item: &item,
        lens: &lens,
        visibility: &plan::FieldVisibility::allow(["field_summary"]),
        locale: "en",
        support: &support,
        context: &context,
        path: TraversalPath::starting_at(item.id),
    });
    draw::draw(&mut tree, &theme);
    (tree, item)
}

/// A row whose lens template is missing, or fails, is drawn bare: its
/// fields in the lens's article, never left out of the list.
#[test]
fn a_row_without_a_working_template_is_drawn_bare() {
    let (tree, item) = summary_row(json!({ "field_summary": "The summary" }));
    let log = super::log::Log::default();
    let missing =
        super::listing::render_row(&tera::Tera::default(), &tree, &item, None, &log, None);
    let mut failing = tera::Tera::default();
    // Parses, then fails to render: the variable is undefined.
    failing
        .add_raw_template("lens/summary.html", "{{ missing.value }}")
        .unwrap();
    let failed = super::listing::render_row(&failing, &tree, &item, None, &log, None);
    for html in [missing, failed] {
        assert!(
            html.starts_with("<article class=\"lens lens--summary lens--summary--t\">"),
            "{html}"
        );
        assert!(
            html.contains("The summary") && html.contains("Visible"),
            "{html}"
        );
    }
}

/// Every theme's row template reads the row's log cells as `log`.
#[test]
fn a_row_template_reads_its_log() {
    let (tree, item) = summary_row(json!({}));
    let log = super::log::Log::of(&json!({ "field_place": "Capraia" }), None, None);
    let mut tera = tera::Tera::default();
    tera.add_raw_template("lens/summary.html", "{{ log.place }}")
        .unwrap();
    assert_eq!(
        super::listing::render_row(&tera, &tree, &item, None, &log, None),
        "Capraia"
    );
}

/// A row template reads who wrote the row's item as `author`, when as
/// `item.created` and its published comments as `item.comment_count`, for
/// a byline and a link to the thread the lens itself does not draw.
#[test]
fn a_row_template_reads_its_author_and_date() {
    let (tree, mut item) = summary_row(json!({}));
    item.meta.created = Some(1_676_147_400);
    item.meta.author = Some(plan::Author {
        name: "Marta Bellandi".into(),
        url: None,
    });
    let mut tera = tera::Tera::default();
    tera.add_raw_template(
        "lens/summary.html",
        "{{ author.name }} {{ item.created }} {{ item.comment_count }}",
    )
    .unwrap();
    assert_eq!(
        super::listing::render_row(
            &tera,
            &tree,
            &item,
            Some(3),
            &super::log::Log::default(),
            None
        ),
        "Marta Bellandi 1676147400 3"
    );
}

/// An image look naming a style draws the style's derivative only when
/// the image styles plugin serves derivatives; without it, the original.
#[test]
fn an_image_style_is_drawn_only_when_something_serves_it() {
    let theme = engine();
    let definitions = vec![FieldDefinition::new("field_image", FieldType::File).label("Image")];
    let item = ItemData {
        id: Some(uuid(ITEM)),
        item_type: "t".into(),
        title: "Visible".into(),
        fields: json!({ "field_image": IMAGE }),
        definitions: definitions.clone(),
        meta: ItemMeta::default(),
    };
    let config: LensConfig = serde_json::from_value(json!({
        "fields": [{ "field": "field_image", "look": "image", "settings": { "image_style": "thumbnail" } }]
    }))
    .unwrap();
    let lens = ResolvedLens {
        lens: lens::FULL.into(),
        config,
        generated: false,
        version: 1,
    };
    let context = Context::default();
    let drawn = |image_styles: bool| {
        let mut support = support();
        support.image_styles = image_styles;
        if let Some(file) = support.files.get_mut(&uuid(IMAGE)) {
            file["path"] = json!("2026/12/harbour.jpg");
        }
        let mut tree = plan::plan_display(&DisplayInput {
            item: &item,
            lens: &lens,
            visibility: &plan::FieldVisibility::allow(["field_image"]),
            locale: "en",
            support: &support,
            context: &context,
            path: TraversalPath::starting_at(item.id),
        });
        draw::draw(&mut tree, &theme);
        tree.lens.html().replace("&#x2F;", "/")
    };
    let without = drawn(false);
    assert!(without.contains("src=\"/files/harbour.jpg\""), "{without}");
    assert!(!without.contains("/files/styles/"), "{without}");
    let with = drawn(true);
    assert!(
        with.contains("src=\"/files/styles/thumbnail/2026/12/harbour.jpg\""),
        "{with}"
    );
}

/// **B478h.** The plan decides loading priority: with the page's first
/// image in this row, only the first image the lens draws is eager and
/// fetched first; every other image is lazy. A hero's images are always
/// eager. Each image is the set's `<picture>`, read with the `sizes` the
/// enclosing spread gave, at the original's shape.
#[test]
fn the_plan_marks_only_the_pages_first_image_eager() {
    let theme = engine();
    let definitions = vec![
        FieldDefinition::new("field_a", FieldType::File).label("A"),
        FieldDefinition::new("field_b", FieldType::File).label("B"),
    ];
    let item = ItemData {
        id: Some(uuid(ITEM)),
        item_type: "t".into(),
        title: "Visible".into(),
        fields: json!({ "field_a": IMAGE, "field_b": IMAGE }),
        definitions: definitions.clone(),
        meta: ItemMeta::default(),
    };
    let lens_named = |name: &str| ResolvedLens {
        lens: name.into(),
        config: serde_json::from_value(json!({
            "fields": [
                { "field": "field_a", "look": "image" },
                { "field": "field_b", "look": "image" },
            ]
        }))
        .unwrap(),
        generated: false,
        version: 1,
    };
    // The seeded `card` set, in the registry the plan reads.
    crate::services::image_style::replace(
        Vec::new(),
        vec![crate::services::image_set::ImageSet {
            id: Uuid::nil(),
            name: "card".into(),
            label: "Card".into(),
            widths: vec![400, 800, 1200],
            formats: vec!["avif".into(), "original".into()],
            fallback_width: 800,
            ratio: "3:2".into(),
            fit: "crop".into(),
            created: 0,
            changed: 0,
        }],
    );
    let mut support = support();
    support.image_styles = true;
    if let Some(file) = support.files.get_mut(&uuid(IMAGE)) {
        file["path"] = json!("2026/12/harbour.jpg");
        file["width"] = json!(1600);
        file["height"] = json!(1200);
    }
    let sizes = "(min-width: 768px) 50.00vw, 100vw";
    let cell = crate::display::cell_width::CellSizes::new(
        crate::display::cell_width::ContentRegion::viewport(),
        vec![
            (0, crate::display::cell_width::Fraction::FULL),
            (768, crate::display::cell_width::Fraction::one_of(2)),
        ],
    );
    let plan = |lens: &ResolvedLens, eager: bool| {
        let context = Context {
            image_sizes: Some(cell.clone()),
            eager_first_image: eager,
            ..Context::default()
        };
        plan::plan_display(&DisplayInput {
            item: &item,
            lens,
            visibility: &plan::FieldVisibility::allow(["field_a", "field_b"]),
            locale: "en",
            support: &support,
            context: &context,
            path: TraversalPath::starting_at(item.id),
        })
    };
    let first_value = |tree: &super::tree::DisplayTree, field: &str| -> Value {
        match &tree
            .lens
            .fields()
            .find(|f| f.field == field)
            .unwrap()
            .values
        {
            super::tree::Prepared::Values { values } => values[0].clone(),
            other => panic!("{other:?}"),
        }
    };

    // The plan, first: the first image eager, the second not.
    let card = lens_named(lens::CARD);
    let mut tree = plan(&card, true);
    let a = first_value(&tree, "field_a");
    let b = first_value(&tree, "field_b");
    assert_eq!(
        (a["eager"].clone(), a["high_priority"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(
        (b["eager"].clone(), b["high_priority"].clone()),
        (json!(false), json!(false))
    );
    assert_eq!(a["picture"]["sizes"], sizes);
    assert!(
        a["picture"]["src"]
            .as_str()
            .unwrap()
            .contains("/files/styles/card_800_jpeg."),
        "a card draws the card set: {a}"
    );
    // The page records the set it drew with, so saving it purges the page.
    assert!(
        tree.cache_tags.contains(&"image_set:card".to_string()),
        "{:?}",
        tree.cache_tags
    );
    // Not the first spread: nothing is eager.
    let lazy = plan(&card, false);
    assert_eq!(first_value(&lazy, "field_a")["eager"], json!(false));
    // A hero's every image is eager.
    let hero = plan(&lens_named(lens::HERO), false);
    assert_eq!(first_value(&hero, "field_a")["eager"], json!(true));
    assert_eq!(first_value(&hero, "field_b")["eager"], json!(true));

    // Then the markup it draws.
    draw::draw(&mut tree, &theme);
    let html = tree.lens.html().replace("&#x2F;", "/");
    assert_eq!(html.matches("<picture>").count(), 2, "{html}");
    assert_eq!(
        html.matches("loading=\"eager\" fetchpriority=\"high\"")
            .count(),
        1,
        "{html}"
    );
    assert_eq!(
        html.matches("loading=\"lazy\" decoding=\"async\"").count(),
        1,
        "{html}"
    );
    assert_eq!(
        html.matches(&format!("sizes=\"{sizes}\"")).count(),
        4,
        "{html}"
    );
    // A card crops to 3:2: the fallback 800 wide is 533 high.
    assert!(html.contains("width=\"800\" height=\"533\""), "{html}");
    assert!(html.contains("type=\"image/avif\""), "{html}");
}
