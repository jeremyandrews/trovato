//! trovato.rs's own theme (`themes/trovato_rs`), a child of Manuale offered to
//! one site: it loads with its palette and the docs tiles, its front page
//! prints each field once and as markup, and each of the site's listings has
//! one `h1`, with the theme's words in the page's language.

use serde_json::{Value, json};

use super::bolina_tests::{draw, root};
use super::registry::discover_with_refusals;

const FRONT_ITEM: &str = "elements/item--front_page.html";

fn render(template: &str, context: Value) -> String {
    draw("trovato_rs", json!({}), template, context)
}

/// Discovery refuses a palette that breaks a rule, so loading is passing.
#[test]
fn trovato_rs_is_a_child_of_manuale_offered_to_nobody_by_itself() {
    let (themes, refused) = discover_with_refusals(&[root().join("themes")]);
    assert!(refused.is_empty(), "{refused:?}");
    let find = |name: &str| {
        themes
            .iter()
            .find(|t| t.machine_name == name)
            .unwrap_or_else(|| panic!("{name} is discovered"))
    };
    let (theme, manuale) = (find("trovato_rs"), find("manuale"));
    assert_eq!(theme.base, "manuale");
    assert!(theme.extra_only, "no site is offered it unasked");
    assert_eq!(theme.schema.defaults.palette.as_deref(), Some("argilla"));
    let tiles = |t: &super::registry::ThemeInfo| -> Vec<String> {
        t.tiles.iter().map(|t| t.machine_name.clone()).collect()
    };
    assert_eq!(tiles(theme), tiles(manuale), "a child is given none");
}

fn front(language: &str) -> String {
    render(
        FRONT_ITEM,
        json!({
            "active_language": language,
            "item": { "id": "0193b000-0000-7000-8000-000000000001", "title": "Trovato", "type": "front_page",
                "fields": {
                    "body": { "format": "full_html", "value": "<p class=\"front-hero__lede\">The lede.</p>" },
                    "proof": { "format": "full_html", "value": "<section><a class=\"feature-card\" href=\"/why\"><h2 class=\"feature-card__title\">A card</h2></a></section><h2>The gallery</h2><div class=\"carousel\"><div class=\"carousel__track\"><figure><img src=\"/static/screenshots/a.webp\" alt=\"\" loading=\"lazy\"></figure></div></div>" },
                } },
            "children": "<div class=\"field\">Printed as a value</div>",
        }),
    )
}

#[test]
fn the_front_page_prints_each_field_once_and_as_markup() {
    for (language, button) in [("en", "Get started"), ("it", "Come iniziare")] {
        let page = front(language);
        for text in ["The lede.", "A card", "The gallery"] {
            assert_eq!(page.matches(text).count(), 1, "{text}: {page}");
        }
        assert!(page.contains("<p class=\"front-hero__lede\">"), "{page}");
        assert!(!page.contains("&lt;"), "escaped markup: {page}");
        assert!(!page.contains("full_html"), "{page}");
        assert!(!page.contains("Printed as a value"), "{page}");
        assert_eq!(page.matches("<h1").count(), 1);
        // The text format drops these; the template puts them back.
        assert_eq!(page.matches("loading=\"lazy\"").count(), 1, "{page}");
        assert!(
            page.contains("class=\"carousel__track\" tabindex=\"0\" role=\"region\" aria-label="),
            "{page}"
        );
        assert!(page.contains(&format!(">{button}</a>")), "{page}");
    }
}

#[test]
fn every_listing_page_has_one_h1_in_the_pages_language() {
    let listings = [
        ("site.news_listing", "News", "Notizie"),
        ("site.blog_listing", "Blog", "Blog"),
        ("site.blog_archive", "Archive", "Archivio"),
        ("site.docs_index", "Learn", "Impara"),
    ];
    for (query, en, it) in listings {
        for (language, title) in [("en", en), ("it", it)] {
            let page = render(
                &format!("gather/query--{query}.html"),
                json!({
                    "active_language": language,
                    "query": { "query_id": query, "label": en, "description": "", "display": {} },
                    "rows": [], "items": [], "total": 0, "page": 1, "total_pages": 0,
                    "has_prev": false, "has_next": false, "base_path": "/x",
                    "result": { "items": [], "total": 0, "page": 1, "per_page": 10, "total_pages": 0 },
                }),
            );
            assert_eq!(page.matches("<h1").count(), 1, "{query} {language}: {page}");
            let h1 = page
                .split("<h1")
                .nth(1)
                .unwrap()
                .split("</h1>")
                .next()
                .unwrap();
            assert!(h1.contains(title), "{query} {language}: {h1}");
        }
    }
}

/// A docs page keeps its section and its link to the source, and prints no
/// navigation field as a labelled value. A wide table gets a box to scroll in.
#[test]
fn a_docs_page_places_its_fields() {
    let page = render(
        "elements/item--docs.html",
        json!({
            "active_language": "it",
            "item": { "title": "Installing", "type": "docs", "fields": {
                "html": { "format": "full_html", "value": "<table><tbody><tr><td>One</td></tr></tbody></table>" },
                "section": "Start here", "section_title_it": "Per iniziare",
                "source_path": "INSTALL.md", "next_title": "The next page",
            } },
            "safe_urls": { "edit_url": "https://github.com/jeremyandrews/trovato/blob/v1/INSTALL.md" },
            "children": "<div class=\"field\">Next title: The next page</div>", "plugin_output": "",
        }),
    );
    assert!(page.contains("Per iniziare"), "{page}");
    assert!(page.contains(">Modifica su GitHub</a>"), "{page}");
    assert!(!page.contains("The next page"), "{page}");
    assert_eq!(page.matches("class=\"table-scroll\"").count(), 1);
    assert_eq!(page.matches("<table").count(), 1);
}
