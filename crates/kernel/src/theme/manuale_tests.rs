//! Manuale (`themes/manuale`), the project and documentation theme: it loads
//! whole within its font budget, its front page leaves out every block whose
//! source is empty, a docs page holds the tree, the contents and the pager
//! once each, and a project's own theme can extend it
//! (`tests/fixtures/bg46c_themes/manuale_child`).

use serde_json::{Value, json};

use super::bolina_tests::{draw, root};
use super::registry::{ThemeInfo, discover_with_refusals};
use super::settings::{FeaturedImages, FontId, HeaderStyle, PostList, Sidebar, Signature, font_kb};

fn theme(name: &str) -> ThemeInfo {
    let (themes, refused) = discover_with_refusals(&[
        root().join("themes"),
        root().join("crates/kernel/tests/fixtures/bg46c_themes"),
    ]);
    assert!(refused.is_empty(), "{refused:?}");
    themes
        .into_iter()
        .find(|t| t.machine_name == name)
        .unwrap_or_else(|| panic!("{name} is discovered"))
}

fn palettes(theme: &ThemeInfo) -> Vec<&str> {
    let palettes = theme.schema.palettes.iter();
    palettes.map(|p| p.id.as_str()).collect()
}

/// Discovery refuses a palette that breaks a rule, so loading is passing.
#[test]
fn manuale_loads_with_its_options_fonts_and_docs_tiles() {
    let manuale = theme("manuale");
    assert_eq!(palettes(&manuale), ["lavagna", "quaderno", "officina"]);
    let schema = &manuale.schema;
    assert_eq!(schema.signature.map(Signature::as_str), Some("project"));
    let options = &schema.options;
    assert_eq!(
        options.post_list,
        [PostList::Cards, PostList::Dense, PostList::Titles]
    );
    assert_eq!(
        options.header_style,
        [HeaderStyle::Compact, HeaderStyle::Plain]
    );
    assert_eq!(
        options.sidebar,
        [Sidebar::Left, Sidebar::Right, Sidebar::None]
    );
    assert_eq!(
        options.featured_images,
        [FeaturedImages::On, FeaturedImages::Off]
    );
    let d = &schema.defaults;
    assert_eq!(d.palette.as_deref(), Some("lavagna"));
    assert_eq!(d.sidebar, Some(Sidebar::Left));
    assert_eq!(d.featured_images, Some(FeaturedImages::Off));
    assert_eq!(schema.font_code, Some(FontId::JetbrainsMono));
    assert!(font_kb(d.font_heading, d.font_body, schema.font_code) <= schema.font_budget_kb);

    let tiles: Vec<_> = manuale
        .tiles
        .iter()
        // The standard menus' are every theme's (menus_tests).
        .filter(|t| crate::services::standard_menus::of_tile(&t.machine_name).is_none())
        .map(|t| (t.region.as_str(), t.tile_type.as_str(), &t.config))
        .collect();
    let docs = |display: &str| json!({ "menu_name": "docs", "display": display });
    assert_eq!(
        tiles,
        [
            ("sidebar", "menu", &docs("docs_tree")),
            ("sidebar_second", "menu", &docs("page_contents")),
            ("content_bottom", "menu", &docs("docs_pager")),
            ("header", "language_switcher", &json!({})),
        ]
    );
}

fn link(title: &str, path: &str) -> Value {
    json!({ "title": title, "path": path, "active": false, "children": [] })
}

fn landing() -> Value {
    json!({
        "site_name": "Canapo",
        "site_slogan": "One file for every task",
        "main_menu_owned": true,
        "menus_by_name": { "main": [
            link("Get started", "/start"), link("Documentation", "/docs"), link("Source", "/source"),
        ] },
        "docs_cards": [
            { "title": "Installing", "href": "/docs/installing", "summary": "One binary." },
            { "title": "Reference", "href": "/docs/reference", "summary": null },
        ],
        "content": "<div class=\"front-listing\">posts</div>",
    })
}

/// Each block of the front page goes when its source does, the others stay.
#[test]
fn the_landing_leaves_out_each_empty_block() {
    let blocks = [
        ("site_slogan", json!(""), "project__slogan"),
        ("menus_by_name", json!({ "main": [] }), "project__start"),
        ("docs_cards", json!([]), "project__docs"),
        ("content", json!(""), "project__news"),
    ];
    let front = |context| draw("manuale", json!({}), "page--front.html", context);
    let full = front(landing());
    for (_, _, class) in &blocks {
        assert_eq!(
            full.matches(&format!("class=\"{class}\"")).count(),
            1,
            "{class}"
        );
    }
    assert!(full.contains("<h1 class=\"project__name\">Canapo</h1>"));
    assert_eq!(full.matches("class=\"project__button").count(), 2);
    assert_eq!(full.matches("class=\"project__card-summary\"").count(), 1);

    for (key, empty, class) in &blocks {
        let mut context = landing();
        context[*key] = empty.clone();
        let page = front(context);
        for (_, _, other) in &blocks {
            assert_eq!(
                page.contains(&format!("class=\"{other}\"")),
                other != class,
                "{other} with no {key}"
            );
        }
    }
    let mut one = landing();
    one["menus_by_name"]["main"] = json!([link("Get started", "/start")]);
    assert_eq!(front(one).matches("class=\"project__button").count(), 1);
}

/// A docs page of `theme` as the tiles fill its regions.
fn docs_page(theme: &str, settings: Value) -> String {
    let tile = |display: &str, context: Value| {
        let body = draw(
            theme,
            settings.clone(),
            &format!("elements/tile--{display}.html"),
            context,
        );
        // The box the kernel puts around every tile.
        format!("<div class=\"tile tile--{display} tile--docs\" id=\"tile-docs\">{body}</div>")
    };
    let page = json!({ "title": "Installing", "href": "/docs/installing", "current": true, "open": true, "children": [] });
    let regions = json!({
        "sidebar": tile("docs_tree", json!({ "tree": [page] })),
        "sidebar_second": tile("page_contents", json!({ "headings": [{ "level": 2, "id": "cargo", "text": "With Cargo" }] })),
        "content_bottom": tile("docs_pager", json!({ "prev": page, "next": page })),
    });
    draw(
        theme,
        settings,
        "page.html",
        json!({
            "site_name": "Canapo",
            "content": "<article>The page</article>",
            "regions": regions,
            "region_list": super::regions::standard(),
        }),
    )
}

/// Whatever the sidebar setting, the tree is a closed disclosure before the
/// body and the contents one after it, which the sheet unfolds into columns
/// where they stand beside the text.
#[test]
fn a_docs_page_holds_the_tree_the_contents_and_the_pager_once_each() {
    for sidebar in ["left", "right", "none"] {
        let html = docs_page("manuale", json!({ "sidebar": sidebar }));
        assert!(
            html.contains(&format!("theme-sidebar--{sidebar}")),
            "{html}"
        );
        let at = |needle: &str| {
            assert_eq!(html.matches(needle).count(), 1, "{needle} in {html}");
            html.find(needle).unwrap()
        };
        let tree = at("<nav class=\"docs-tree\" aria-label=\"Documentation\">");
        let contents = at("<nav class=\"page-contents\" aria-label=\"On this page\">");
        let pager = at("aria-label=\"Previous and next page\"");
        let body = at("<article>The page</article>");
        assert!(tree < body && body < pager && pager < contents);
        for summary in ["Documentation", "On this page"] {
            let summary = at(&format!(
                "<summary class=\"docs-fold__summary\">{summary}</summary>"
            ));
            assert!(
                html[..summary]
                    .trim_end()
                    .ends_with("<details class=\"docs-fold\">")
            );
        }
        let labels: Vec<&str> = html
            .split("aria-label=\"")
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap())
            .collect();
        let unique: std::collections::BTreeSet<_> = labels.iter().collect();
        assert_eq!(labels.len(), unique.len(), "{labels:?}");
    }
}

/// Only a sidebar that holds the docs tree tile comes before the body,
/// whatever markup a theme's own template gives the tree or another tile has.
#[test]
fn only_the_docs_tree_tile_puts_the_sidebar_before_the_content() {
    for (tile, before) in [
        (
            r#"<div class="tile tile--docs_tree tile--a" id="tile-a"><nav class="docs-tree mine">"#,
            true,
        ),
        (
            r#"<div class="tile tile--custom_html tile--docs_tree" id="tile-docs_tree"><nav class="docs-tree">"#,
            false,
        ),
    ] {
        let sidebar = format!("{tile}A tile</nav></div>");
        let html = draw(
            "manuale",
            json!({}),
            "page.html",
            json!({
                "content": "<article>The page</article>",
                "regions": { "sidebar": sidebar },
            }),
        );
        assert_eq!(html.matches("A tile").count(), 1);
        assert_eq!(
            html.find("A tile") < html.find("<article>"),
            before,
            "{tile}"
        );
    }
}

#[test]
fn a_project_site_can_be_a_child_of_manuale() {
    let (child, manuale) = (theme("manuale_child"), theme("manuale"));
    assert_eq!(child.base, "manuale");
    assert!(child.extra_only);
    assert_eq!(
        palettes(&child),
        ["lavagna", "quaderno", "officina", "canapa"]
    );
    assert_eq!(child.schema.options, manuale.schema.options);
    assert_eq!(child.schema.signature, manuale.schema.signature);

    let html = docs_page("manuale_child", json!({}));
    for (what, shows) in [
        ("the docs tree", "<nav class=\"docs-tree\""),
        ("its own wordmark", "canapa-wordmark"),
        ("Manuale's sheet", "/static/themes/manuale/css/manuale.css"),
    ] {
        assert!(html.contains(shows), "the child renders {what}: {html}");
    }
    let front = draw("manuale_child", json!({}), "page--front.html", landing());
    assert!(front.contains("class=\"project__docs\""), "{front}");
}
