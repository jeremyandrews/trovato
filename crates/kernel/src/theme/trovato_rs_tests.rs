//! trovato.rs's own theme (`themes/trovato_rs`), a child of Manuale offered to
//! one site: it loads with its palette and the docs tiles, its front page
//! prints each field once and as markup, and each of the site's listings has
//! one `h1`, with the theme's words in the page's language.

// Paths in full and names of its own, and no line of another file: the flake
// gate selects every test that names a changed file's imports and helpers, and
// `json` or `render` is most of the kernel's.

/// The repository.
fn trovato_rs_checkout() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// One engine for the file, since one takes seconds to load, with the theme
/// chosen by the default site.
static TROVATO_RS_ENGINE: std::sync::LazyLock<super::ThemeEngine> =
    std::sync::LazyLock::new(|| {
        let stock = trovato_rs_checkout().join("templates");
        let (mut themes, _) =
            super::registry::discover_with_refusals(&[trovato_rs_checkout().join("themes")]);
        themes.retain(|t| ["manuale", "trovato_rs"].contains(&t.machine_name.as_str()));
        let engine =
            super::ThemeEngine::new(std::slice::from_ref(&stock), None, Default::default())
                .unwrap()
                .with_themes(themes, std::slice::from_ref(&stock), None);
        let tenant_id = crate::models::tenant::DEFAULT_TENANT_ID;
        let rows = [
            ("theme_default", serde_json::json!("trovato_rs")),
            ("themes_extra", serde_json::json!(["trovato_rs"])),
        ]
        .map(|(key, value)| super::choice::ThemeRow {
            tenant_id,
            key: key.to_string(),
            value,
        });
        let map = super::choice::build_map(&engine.themes(), &rows);
        assert_eq!(map.site(tenant_id).theme, "trovato_rs", "not refused");
        engine.set_map(map);
        engine
    });

/// `template` drawn by the theme, inside a request's render scope (outside
/// one every render is stock).
fn trovato_rs_draw(template: &str, context: serde_json::Value) -> String {
    let context = tera::Context::from_value(context).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(super::scope_request("/", async {
            TROVATO_RS_ENGINE.tera().render(template, &context).unwrap()
        }))
}

/// Discovery refuses a palette that breaks a rule, so loading is passing.
#[test]
fn trovato_rs_is_a_child_of_manuale_offered_to_nobody_by_itself() {
    let (themes, refused) =
        super::registry::discover_with_refusals(&[trovato_rs_checkout().join("themes")]);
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

fn trovato_rs_front(language: &str) -> String {
    trovato_rs_draw(
        "elements/item--front_page.html",
        serde_json::json!({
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
        let page = trovato_rs_front(language);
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
            let page = trovato_rs_draw(
                &format!("gather/query--{query}.html"),
                serde_json::json!({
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
    let page = trovato_rs_draw(
        "elements/item--docs.html",
        serde_json::json!({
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
