#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A gather is drawn through a spread (`docs/design/display.md`, section 4).
//!
//! Each test registers its own gather over conferences whose titles carry a
//! unique marker, drives its page (or a tile, or the wrapper template alone)
//! and reads the markup back. Three of them pin display bugs at their root:
//!
//! - bug 3, a `grid` gather fell back to a raw table: the `media_browser`
//!   gather's display, read from its migration and drawn here over
//!   conferences, is a grid of cards;
//! - bug 4, "Unformatted" could not be saved: the builder's save of it is
//!   read as the `list` spread (the type layer has its own unit test);
//! - bug 5, a header and footer were never printed: the wrapper template
//!   prints them, and so does a page.
//!
//! Every gather, tile and item a test makes is removed when it ends.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::models::{CreateItem, SiteConfig};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// A unique marker for this test's titles and gather ids; prefixed so it
/// never parses as a UUID.
fn stamp() -> String {
    format!("s{}", Uuid::now_v7().simple())
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A published conference titled `title` with `fields`, removed when the
/// test ends.
async fn conference(app: &TestApp, title: &str, fields: serde_json::Value) -> Uuid {
    app.ensure_conference_type().await;
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(common::with_conference_dates(fields)),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("spread test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create conference")
        .id;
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
    id
}

/// Register a conference gather over titles containing `marker`, sorted by
/// title, with `definition` merged into its definition and `display` as its
/// display. Removed when the test ends.
async fn gather(
    app: &TestApp,
    marker: &str,
    definition: serde_json::Value,
    display: serde_json::Value,
) -> String {
    let query_id = format!("spread_{marker}");
    let mut base = serde_json::json!({
        "base_table": "item",
        "item_type": "conference",
        "filters": [{
            "exposed": false,
            "field": "title",
            "operator": "contains",
            "value": marker,
        }],
        "sorts": [{ "field": "title", "direction": "asc", "nulls": null }],
        "stage_aware": true,
    });
    if let (Some(base), Some(more)) = (base.as_object_mut(), definition.as_object()) {
        for (key, value) in more {
            base.insert(key.clone(), value.clone());
        }
    }
    let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(serde_json::json!({
        "query_id": query_id,
        "label": format!("Spread gather {marker}"),
        "definition": base,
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
    let cleanup_id = query_id.clone();
    defer_cleanup(move || async move {
        let _ = state.gather().delete_query(&cleanup_id).await;
    });
    query_id
}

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

/// The gather's own wrapper up to the sidebar or the end of the page's
/// main content, whichever comes first: another test's tile may be drawn
/// in the sidebar.
fn main_part<'a>(html: &'a str, query_id: &str) -> &'a str {
    let drawn = wrapper(html, query_id);
    let end = ["<aside", "</main>"]
        .iter()
        .filter_map(|marker| drawn.find(marker))
        .min()
        .unwrap_or(drawn.len());
    &drawn[..end]
}

/// One tile's markup, from `start` to the next tile or the end of the
/// sidebar: another test's tile may be drawn in the same sidebar.
fn tile_part(html: &str, start: usize) -> &str {
    let rest = &html[start..];
    let end = ["id=\"tile-", "</aside>"]
        .iter()
        .filter_map(|marker| rest[1..].find(marker).map(|i| i + 1))
        .min()
        .unwrap_or(rest.len());
    &rest[..end]
}

/// The markup of the gather's own wrapper on a page.
fn wrapper<'a>(html: &'a str, query_id: &str) -> &'a str {
    let start = html
        .find(&format!("gather-query--{query_id} "))
        .unwrap_or_else(|| panic!("no wrapper for {query_id}:\n{html}"));
    &html[start..]
}

/// The `media_browser` gather's definition and display, read from the
/// migration that ships it, so the test follows the gather as it is.
fn media_browser() -> (serde_json::Value, serde_json::Value) {
    let sql = include_str!("../../../plugins/trovato_media/migrations/001_gather_queries.sql");
    let from = sql
        .find("'media_browser'")
        .expect("the media_browser gather");
    let mut literals = sql[from..].split("'::jsonb").map(|part| {
        let start = part.rfind("'{").expect("a JSON literal") + 1;
        serde_json::from_str::<serde_json::Value>(&part[start..]).expect("JSON")
    });
    let definition = literals.next().expect("its definition");
    let display = literals.next().expect("its display");
    (definition, display)
}

/// **Bug 3, closed.** The `media_browser` gather's display (a `grid` over
/// items, no fields, 24 a page, a full pager, empty text), read from its
/// migration, is drawn as the `grid` spread with each row through the
/// `card` lens; nothing falls back to a table of raw columns. Its rows here
/// are conferences: a media item needs the media plugin, whose type and
/// files are beside the point of how the grid is drawn.
#[test]
fn a_grid_gather_is_drawn_as_a_grid_of_cards() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        for n in 1..=3 {
            conference(
                app,
                &format!("Grid conf {marker} {n}"),
                serde_json::json!({}),
            )
            .await;
        }
        let (definition, display) = media_browser();
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({ "fields": definition["fields"] }),
            display,
        )
        .await;

        let html = get(app, &format!("/gather/{query_id}")).await;
        let drawn = main_part(&html, &query_id);

        assert!(
            drawn.contains("spread--grid"),
            "the grid spread drew it:\n{drawn}"
        );
        assert!(
            drawn.contains("spread-grid--cols-1") && drawn.contains("spread-grid--md-cols-2"),
            "the grid's columns arrive as classes:\n{drawn}"
        );
        assert!(!drawn.contains("<table"), "no fallback table:\n{drawn}");
        assert_eq!(
            drawn.matches("spread-grid__cell").count(),
            3,
            "one cell a row:\n{drawn}"
        );
        assert!(
            drawn.contains("card"),
            "each row through the card lens:\n{drawn}"
        );
        for n in 1..=3 {
            assert!(
                drawn.contains(&format!("Grid conf {marker} {n}")),
                "{drawn}"
            );
        }
        assert!(
            html.contains("/static/css/spreads/grid.css"),
            "the grid's stylesheet is on the page"
        );
        assert!(
            !drawn.contains("style=\""),
            "a spread draws no inline style:\n{drawn}"
        );
    });
}

/// **Bug 5, closed at the template layer.** The shipped wrapper prints the
/// header and footer the plan hands it.
#[test]
fn the_wrapper_template_prints_the_header_and_footer() {
    let root = common::project_root();
    let read = |path: &str| {
        let path = root.join(path);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"))
    };
    let mut tera = tera::Tera::default();
    tera.register_function("t", trovato_kernel::i18n::TranslateFunction::new(None));
    tera.add_raw_templates(vec![
        ("gather/spread.html", read("templates/gather/spread.html")),
        ("gather/pager.html", read("templates/gather/pager.html")),
    ])
    .expect("the shipped templates parse");
    let mut context = tera::Context::new();
    context.insert(
        "display",
        &serde_json::json!({
            "spread": "list",
            "gather": "q",
            "rows_id": "q-rows",
            "row_count": 1,
            "header_html": "<p>The <strong>header</strong></p>",
            "footer_html": "<p>The footer</p>",
            "empty": false,
            "pager": { "kind": "none", "show": 0 },
        }),
    );
    context.insert(
        "query",
        &serde_json::json!({ "query_id": "q", "label": "Q" }),
    );
    context.insert("spread_html", "<ul><li>row</li></ul>");
    context.insert("exposed_filter_form", "");
    let html = tera
        .render("gather/spread.html", &context)
        .expect("renders");
    assert!(
        html.contains(
            "<div class=\"gather-query__header\"><p>The <strong>header</strong></p></div>"
        ),
        "the header is printed, filtered html as it is:\n{html}"
    );
    assert!(
        html.contains("<div class=\"gather-query__footer\"><p>The footer</p></div>"),
        "the footer is printed:\n{html}"
    );
    let header = html.find("gather-query__header").unwrap();
    let rows = html.find("<li>row</li>").unwrap();
    let footer = html.find("gather-query__footer").unwrap();
    assert!(
        header < rows && rows < footer,
        "header, rows, footer:\n{html}"
    );
}

/// **Bug 5, closed on a page.** A display's header and footer go through the
/// `filtered_html` format with their tokens filled, escaped first.
#[test]
fn a_gather_page_prints_its_header_and_footer() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        conference(
            app,
            &format!("Header conf {marker} 1"),
            serde_json::json!({}),
        )
        .await;
        conference(
            app,
            &format!("Header conf {marker} 2"),
            serde_json::json!({}),
        )
        .await;
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 10,
                "header": "<p>Found <em>{total}</em> <script>alert(1)</script></p>",
                "footer": "<p>That is all.</p>",
                "wrapper": { "title": "All {total} of them" }
            }),
        )
        .await;

        let html = get(app, &format!("/gather/{query_id}")).await;
        let drawn = main_part(&html, &query_id);
        assert!(
            drawn.contains("gather-query__header") && drawn.contains("<em>2</em>"),
            "the header is printed with its token filled:\n{drawn}"
        );
        assert!(
            !drawn.contains("<script>alert(1)</script>"),
            "the header goes through filtered_html:\n{drawn}"
        );
        assert!(
            drawn.contains("gather-query__footer") && drawn.contains("That is all."),
            "the footer is printed:\n{drawn}"
        );
        assert!(
            drawn.contains("All 2 of them"),
            "the title's token is filled:\n{drawn}"
        );
    });
}

/// The empty text when nothing matches; nothing at all when the wrapper says
/// to hide an empty result.
#[test]
fn an_empty_result_shows_its_text_or_hides() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        let shown = gather(
            app,
            &format!("{marker}a"),
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 10,
                "empty_text": "Nothing yet, check back."
            }),
        )
        .await;
        let html = get(app, &format!("/gather/{shown}")).await;
        assert!(
            wrapper(&html, &shown).contains("Nothing yet, check back."),
            "the empty text:\n{html}"
        );

        let hidden = gather(
            app,
            &format!("{marker}b"),
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 10,
                "spread": { "name": "list" },
                "wrapper": { "hide_empty": true }
            }),
        )
        .await;
        let html = get(app, &format!("/gather/{hidden}")).await;
        assert!(
            !html.contains(&format!("gather-query--{hidden} ")),
            "a hidden empty result draws no wrapper:\n{html}"
        );
    });
}

/// A `table` spread's columns are the gather's fields; a sortable heading is
/// a real link to the exposed sort, and the sorted one carries `aria-sort`.
#[test]
fn a_table_spread_links_its_sortable_headings() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        conference(
            app,
            &format!("Table conf {marker} B"),
            serde_json::json!({ "field_city": { "value": "Lucca" } }),
        )
        .await;
        conference(
            app,
            &format!("Table conf {marker} A"),
            serde_json::json!({ "field_city": { "value": "Pisa" } }),
        )
        .await;
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({
                "fields": [
                    { "field_name": "title", "label": "Conference" },
                    { "field_name": "fields.field_city", "label": "City" }
                ]
            }),
            serde_json::json!({
                "format": "table",
                "items_per_page": 10,
                "spread": { "name": "table", "settings": { "caption": "Conferences", "stack_below": "md" } },
                "exposed_sorts": [{ "field": "title", "label": "Conference" }]
            }),
        )
        .await;

        let html = get(app, &format!("/gather/{query_id}")).await;
        let drawn = main_part(&html, &query_id);
        assert!(
            drawn.contains("spread--table") && drawn.contains("spread-table--stack-md"),
            "{drawn}"
        );
        assert!(
            drawn.contains("Conferences</caption>"),
            "the caption:\n{drawn}"
        );
        assert!(
            drawn.contains("aria-sort=\"ascending\""),
            "the gather's sort marks its column:\n{drawn}"
        );
        assert!(
            drawn.contains("sort=title&amp;order=desc") || drawn.contains("sort=title&order=desc"),
            "the sorted heading links to the other direction:\n{drawn}"
        );
        assert!(
            drawn.contains("data-label=\"City\""),
            "a cell carries its label:\n{drawn}"
        );
        let a = drawn.find(&format!("Table conf {marker} A")).unwrap();
        let b = drawn.find(&format!("Table conf {marker} B")).unwrap();
        assert!(a < b, "sorted by title");

        // The exposed sort, chosen, reverses the rows.
        let html = get(app, &format!("/gather/{query_id}?sort=title&order=desc")).await;
        let drawn = main_part(&html, &query_id);
        let a = drawn.find(&format!("Table conf {marker} A")).unwrap();
        let b = drawn.find(&format!("Table conf {marker} B")).unwrap();
        assert!(b < a, "the chosen sort wins:\n{drawn}");
        assert!(drawn.contains("aria-sort=\"descending\""), "{drawn}");
    });
}

/// A list grouped by the year of a date field draws one heading a year, in
/// the rows' order, one level under the gather's `h2` title.
#[test]
fn a_list_grouped_by_year_heads_each_year() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        for (n, date) in [(1, "2024-03-01"), (2, "2024-09-01"), (3, "2025-02-01")] {
            conference(
                app,
                &format!("Year conf {marker} {n}"),
                serde_json::json!({ "field_start_date": { "value": date } }),
            )
            .await;
        }
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 10,
                "spread": { "name": "list" },
                "row": { "lens": "summary" },
                "wrapper": { "grouping": [{ "field": "fields.field_start_date", "transform": "year" }] }
            }),
        )
        .await;

        let html = get(app, &format!("/gather/{query_id}")).await;
        let drawn = main_part(&html, &query_id);
        let y2024 = drawn
            .find(">2024</h3>")
            .unwrap_or_else(|| panic!("a 2024 heading:\n{drawn}"));
        let y2025 = drawn
            .find(">2025</h3>")
            .unwrap_or_else(|| panic!("a 2025 heading:\n{drawn}"));
        let two = drawn.find(&format!("Year conf {marker} 2")).unwrap();
        let three = drawn.find(&format!("Year conf {marker} 3")).unwrap();
        assert!(y2024 < two && two < y2025 && y2025 < three, "{drawn}");
        assert_eq!(drawn.matches(">2024</h3>").count(), 1, "one heading a year");
    });
}

/// A `load_more` pager is a real link to the next page, marked for the
/// behaviour, which loads only its module.
#[test]
fn a_load_more_pager_links_the_next_page() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        for n in 1..=3 {
            conference(
                app,
                &format!("More conf {marker} {n}"),
                serde_json::json!({}),
            )
            .await;
        }
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 2,
                "spread": { "name": "list" },
                "wrapper": { "pager": "load_more", "summary": true }
            }),
        )
        .await;

        let html = get(app, &format!("/gather/{query_id}")).await;
        let drawn = main_part(&html, &query_id);
        assert!(drawn.contains("data-behaviour=\"load_more\""), "{drawn}");
        assert!(drawn.contains("page=2"), "the next page:\n{drawn}");
        assert!(
            drawn.contains("Showing 1 to 2 of 3"),
            "the summary:\n{drawn}"
        );
        assert!(
            drawn.contains("data-to=\"2\"")
                && drawn.contains("data-template=\"Showing {from} to {to} of {total}\""),
            "what the behaviour recounts the summary from:\n{drawn}"
        );
        assert!(
            html.contains("type=\"module\"") && html.contains("load-more.js"),
            "the behaviour's module is on the page"
        );
        assert_eq!(html.matches("load-more.js").count(), 1, "once a page");
    });
}

/// The first rows lens leads the gather: page one draws its first row
/// through it, page two draws every row through the row lens.
#[test]
fn the_first_rows_lens_leads_only_the_first_page() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        for n in 1..=4 {
            conference(
                app,
                &format!("Lead conf {marker} {n}"),
                serde_json::json!({}),
            )
            .await;
        }
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 2,
                "spread": { "name": "list" },
                "row": { "lens": "summary", "first": { "count": 1, "lens": "card" } },
                "wrapper": { "pager": "full" }
            }),
        )
        .await;

        let html = get(app, &format!("/gather/{query_id}")).await;
        let first = main_part(&html, &query_id);
        assert_eq!(first.matches("lens--card ").count(), 1, "{first}");
        assert_eq!(first.matches("lens--summary ").count(), 1, "{first}");

        let html = get(app, &format!("/gather/{query_id}?page=2")).await;
        let second = main_part(&html, &query_id);
        assert!(
            second.contains(&format!("Lead conf {marker} 3")),
            "page two:\n{second}"
        );
        assert_eq!(second.matches("lens--card ").count(), 0, "{second}");
        assert_eq!(second.matches("lens--summary ").count(), 2, "{second}");
    });
}

/// A gather tile drawn through the spread its config names, whatever the
/// gather's own display.
#[test]
fn a_tile_draws_its_gather_through_the_spread_it_names() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        for n in 1..=4 {
            conference(
                app,
                &format!("Tile conf {marker} {n}"),
                serde_json::json!({}),
            )
            .await;
        }
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({ "format": "table", "items_per_page": 20 }),
        )
        .await;
        // The page the sidebar is drawn on: an empty gather's own page.
        let page = gather(
            app,
            &format!("nosuchtitle{marker}"),
            serde_json::json!({}),
            serde_json::json!({ "format": "list", "items_per_page": 10 }),
        )
        .await;
        let machine_name = format!("spread_tile_{marker}");
        let tile = Tile::create(
            &app.db,
            CreateTile {
                machine_name: machine_name.clone(),
                label: format!("Tile {machine_name}"),
                region: Some("sidebar".to_string()),
                tile_type: Some("gather_query".to_string()),
                config: Some(serde_json::json!({
                    "query_id": query_id,
                    "items": 3,
                    "spread": { "name": "grid", "settings": { "columns": { "base": 3 } } },
                })),
                visibility: Some(serde_json::json!({})),
                weight: Some(0),
                status: Some(1),
                plugin: None,
                stage_id: Some(LIVE_STAGE_ID),
            },
        )
        .await
        .expect("create tile");
        let pool = app.db.clone();
        let id = tile.id;
        defer_cleanup(move || async move {
            let _ = Tile::delete(&pool, id).await;
        });

        let html = get(app, &format!("/gather/{page}")).await;
        let start = html
            .find(&format!("id=\"tile-{machine_name}\""))
            .unwrap_or_else(|| panic!("no tile:\n{html}"));
        let drawn = tile_part(&html, start);
        assert!(
            drawn.contains("spread--grid") && drawn.contains("spread-grid--cols-3"),
            "{drawn}"
        );
        assert!(
            !drawn[..drawn.find("</aside>").unwrap_or(drawn.len())].contains("<table"),
            "{drawn}"
        );
        assert_eq!(
            drawn.matches("spread-grid__cell").count(),
            3,
            "the tile's three rows:\n{drawn}"
        );
        assert!(
            html.contains("/static/css/spreads/grid.css"),
            "the tile's spread brings its stylesheet"
        );
    });
}

/// A page builder gather reference runs its gather with the reference's
/// limit as the page size, and draws those rows through the gather's spread.
#[test]
fn a_page_builder_reference_fetches_only_its_limit_and_draws_its_spread() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        for n in 1..=5 {
            conference(
                app,
                &format!("Ref conf {marker} {n}"),
                serde_json::json!({}),
            )
            .await;
        }
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 20,
                "spread": { "name": "grid" },
                "row": { "lens": "card" }
            }),
        )
        .await;

        let reference = trovato_kernel::routes::helpers::resolve_gather_reference(
            &app.state,
            &admin(),
            &query_id,
            2,
        )
        .await
        .expect("the reference resolves");
        let (value, stylesheets) = (reference.value, reference.stylesheets);
        assert_eq!(value["total"], 5, "{value}");
        assert_eq!(value["rows"].as_array().map(Vec::len), Some(2), "{value}");
        let html = value["html"].as_str().expect("html");
        assert_eq!(html.matches("spread-grid__cell").count(), 2, "{html}");
        assert!(html.contains(&format!("Ref conf {marker} 1")), "{html}");
        assert!(!html.contains(&format!("Ref conf {marker} 3")), "{html}");
        assert!(
            stylesheets.iter().any(|s| s.ends_with("spreads/grid.css")),
            "{stylesheets:?}"
        );
    });
}

/// A page builder gather reference carries the modules its rows need: rows
/// whose title is trimmed behind a "Show more" button attach that
/// behaviour's script to the page.
#[test]
fn a_page_builder_reference_carries_its_rows_scripts() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        conference(
            app,
            &format!("Scripted reference conference {marker}"),
            serde_json::json!({}),
        )
        .await;
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 10,
                "spread": { "name": "list" },
                "row": { "fields": [{
                    "field": "title",
                    "look": "text_trimmed",
                    "settings": { "length": 5, "show_more": true }
                }] }
            }),
        )
        .await;

        let reference = trovato_kernel::routes::helpers::resolve_gather_reference(
            &app.state,
            &admin(),
            &query_id,
            5,
        )
        .await
        .expect("the reference resolves");
        let html = reference.value["html"].as_str().expect("html");
        assert!(html.contains("data-behaviour=\"show_more\""), "{html}");
        assert!(
            reference
                .scripts
                .iter()
                .any(|s| s.ends_with("show-more.js")),
            "{:?}",
            reference.scripts
        );
    });
}

/// A lens draws each row from the whole item: a gather whose field list
/// names only the title (no `id`) is still drawn through its lens, not
/// replaced by fields rows.
#[test]
fn a_lens_spread_draws_whole_items_whatever_the_field_list() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        for n in 1..=2 {
            conference(
                app,
                &format!("Projected conf {marker} {n}"),
                serde_json::json!({}),
            )
            .await;
        }
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({ "fields": [{ "field_name": "title", "label": "Title" }] }),
            serde_json::json!({
                "format": "grid",
                "items_per_page": 10,
                "spread": { "name": "grid" },
                "row": { "lens": "card" }
            }),
        )
        .await;

        let html = get(app, &format!("/gather/{query_id}")).await;
        let drawn = main_part(&html, &query_id);
        assert_eq!(drawn.matches("lens--card ").count(), 2, "{drawn}");
        assert!(
            drawn.contains(&format!("Projected conf {marker} 1")),
            "{drawn}"
        );
    });
}

/// A tile in a sidebar, over `config`, on an empty gather's page; removed
/// when the test ends. Returns the page and the tile's markup onward.
async fn tile_page(app: &TestApp, marker: &str, config: serde_json::Value) -> (String, usize) {
    let page = gather(
        app,
        &format!("nosuchtitle{marker}"),
        serde_json::json!({}),
        serde_json::json!({ "format": "list", "items_per_page": 10 }),
    )
    .await;
    let machine_name = format!("spread_tile_{marker}");
    let tile = Tile::create(
        &app.db,
        CreateTile {
            machine_name: machine_name.clone(),
            label: format!("Tile {machine_name}"),
            region: Some("sidebar".to_string()),
            tile_type: Some("gather_query".to_string()),
            config: Some(config),
            visibility: Some(serde_json::json!({})),
            weight: Some(0),
            status: Some(1),
            plugin: None,
            stage_id: Some(LIVE_STAGE_ID),
        },
    )
    .await
    .expect("create tile");
    let pool = app.db.clone();
    let id = tile.id;
    defer_cleanup(move || async move {
        let _ = Tile::delete(&pool, id).await;
    });
    let html = get(app, &format!("/gather/{page}")).await;
    let start = html
        .find(&format!("id=\"tile-{machine_name}\""))
        .unwrap_or_else(|| panic!("no tile:\n{html}"));
    (html, start)
}

/// A tile over a gather stored only as a `grid` format draws the grid, as
/// the gather's own page does.
#[test]
fn a_tile_over_a_grid_format_draws_the_grid() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        for n in 1..=2 {
            conference(
                app,
                &format!("Format tile conf {marker} {n}"),
                serde_json::json!({}),
            )
            .await;
        }
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({ "format": "grid", "items_per_page": 20 }),
        )
        .await;
        let (html, start) = tile_page(
            app,
            &marker,
            serde_json::json!({ "query_id": query_id, "items": 2 }),
        )
        .await;
        let drawn = tile_part(&html, start);
        assert!(drawn.contains("spread--grid"), "{drawn}");
        assert_eq!(drawn.matches("spread-grid__cell").count(), 2, "{drawn}");
    });
}

/// A table drawn in a tile links its sortable headings to the gather's own
/// page, sorted, not to the page the tile is on.
#[test]
fn a_table_tile_links_its_sorts_to_the_gather_page() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        conference(
            app,
            &format!("Sorted tile conf {marker}"),
            serde_json::json!({}),
        )
        .await;
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({ "fields": [{ "field_name": "title", "label": "Conference" }] }),
            serde_json::json!({
                "format": "table",
                "items_per_page": 20,
                "spread": { "name": "table" },
                "exposed_sorts": [{ "field": "title", "label": "Conference" }]
            }),
        )
        .await;
        let (html, start) = tile_page(
            app,
            &marker,
            serde_json::json!({ "query_id": query_id, "items": 2 }),
        )
        .await;
        let drawn = tile_part(&html, start);
        assert!(
            drawn.contains(&format!(
                "href=\"/gather/{query_id}?sort=title&amp;order=desc\""
            )),
            "{drawn}"
        );
    });
}

/// The `script` tags of a page that are not a same origin file: none may be
/// inline (the policy's `script-src 'self'`).
fn inline_scripts(html: &str) -> usize {
    html.match_indices("<script")
        .filter(|(at, _)| {
            let tag_end = html[*at..].find('>').map_or(html.len(), |e| at + e);
            !html[*at..tag_end].contains(" src=\"/")
        })
        .count()
}

/// B478f: a carousel is a scroll snap row of labelled slides that works
/// without script: a focusable, labelled track, each slide a group named
/// "N of M", the settings for the `carousel` behaviour in data attributes
/// and the labels it adds translated, and no control in the markup (the
/// behaviour adds them). Its stylesheet and the kernel `carousel` module are
/// on the page; no script is inline and no style attribute is written.
#[test]
fn a_carousel_is_a_scroll_snap_row_of_labelled_slides() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        for n in 1..=3 {
            conference(
                app,
                &format!("Carousel conf {marker} {n}"),
                serde_json::json!({ "field_city": format!("City {n}") }),
            )
            .await;
        }
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 10,
                "spread": { "name": "carousel", "settings": {
                    "per_view": { "base": 1, "lg": 2 },
                    "autoplay": true,
                    "dots": true,
                } },
                "row": { "lens": "card" },
            }),
        )
        .await;
        let html = get(app, &format!("/gather/{query_id}")).await;
        let drawn = main_part(&html, &query_id);

        assert!(
            drawn.contains("<section class=\"spread spread--carousel spread-carousel--per-view-1 spread-carousel--lg-per-view-2\""),
            "{drawn}"
        );
        assert!(
            drawn.contains(&format!("aria-label=\"Spread gather {marker}\"")),
            "the carousel is named by its title:\n{drawn}"
        );
        assert!(
            drawn.contains(
                "data-behaviour=\"carousel\" data-spread=\"carousel\" data-loop=\"true\""
            ),
            "loops by default:\n{drawn}"
        );
        assert!(
            drawn.contains(
                "data-autoplay=\"true\" data-interval=\"5000\" data-pause-button=\"true\""
            ),
            "autoplay forces the pause button:\n{drawn}"
        );
        assert!(drawn.contains("data-dots=\"true\""), "{drawn}");
        assert!(drawn.contains("data-per-view-max=\"2\""), "{drawn}");
        for label in [
            "data-label-previous=\"Previous slide\"",
            "data-label-next=\"Next slide\"",
            "data-label-stop=\"Stop slide rotation\"",
            "data-label-start=\"Start slide rotation\"",
            "data-label-status=\"Slide {index} of {total}\"",
        ] {
            assert!(drawn.contains(label), "{label}:\n{drawn}");
        }
        assert!(
            drawn.contains(&format!(
                "class=\"spread__rows spread-carousel__track\" id=\"spread-rows-{query_id}\" tabindex=\"0\" role=\"group\" aria-label=\"Slides\""
            )),
            "the track scrolls by keyboard without script:\n{drawn}"
        );
        for n in 1..=3 {
            assert!(
                drawn.contains(&format!(
                    "role=\"group\" aria-roledescription=\"slide\" aria-label=\"{n} of 3\""
                )),
                "slide {n}:\n{drawn}"
            );
            assert!(drawn.contains(&format!("Carousel conf {marker} {n}")));
        }
        assert!(
            !drawn.contains("<button"),
            "no control without script:\n{drawn}"
        );
        assert!(!drawn.contains("style=\""), "no inline style:\n{drawn}");
        assert!(html.contains("/static/css/spreads/carousel.css"));
        assert!(
            html.contains("<script type=\"module\" src=\"/static/js/behaviours/carousel.js?v=")
        );
        assert_eq!(inline_scripts(&html), 0, "no inline script:\n{html}");
        assert!(
            !html.contains("gallery.css")
                && !html.contains("lightbox.js")
                && !html.contains("tabs.js"),
            "only the carousel's assets"
        );
    });
}

/// B478f: an accordion and tabs draw each row under a heading at the chosen
/// level, the heading read from the chosen field (else the title): with no
/// script they are headed sections, every panel shown. The kernel
/// `accordion` and `tabs` modules, and only they, are attached.
#[test]
fn accordion_and_tabs_draw_headed_sections_from_the_chosen_field() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        conference(
            app,
            &format!("Sections conf {marker} 1"),
            serde_json::json!({ "field_city": "Lucca" }),
        )
        .await;
        conference(
            app,
            &format!("Sections conf {marker} 2"),
            serde_json::json!({}),
        )
        .await;
        let accordion = gather(
            app,
            &format!("{marker}_a"),
            serde_json::json!({ "filters": [{
                "exposed": false, "field": "title", "operator": "contains", "value": marker,
            }] }),
            serde_json::json!({
                "format": "list",
                "spread": { "name": "accordion", "settings": {
                    "heading_field": "field_city", "open": "one",
                } },
                "row": { "lens": "summary" },
            }),
        )
        .await;
        let html = get(app, &format!("/gather/{accordion}")).await;
        let drawn = main_part(&html, &accordion);
        assert!(
            drawn.contains("data-behaviour=\"accordion\" data-spread=\"accordion\" data-rows-list=\"\" data-open=\"one\" data-first-open=\"true\""),
            "{drawn}"
        );
        // Under the gather page's h2 title: the row headings are h3.
        assert!(
            drawn.contains("<h3 class=\"spread-accordion__heading\">Lucca</h3>"),
            "the chosen field heads its row:\n{drawn}"
        );
        assert!(
            drawn.contains(&format!(
                "<h3 class=\"spread-accordion__heading\">Sections conf {marker} 2</h3>"
            )),
            "a row without the field is headed by its title:\n{drawn}"
        );
        assert_eq!(
            drawn.matches("class=\"spread-accordion__panel\"").count(),
            2
        );
        assert!(
            !drawn.contains("<button") && !drawn.contains(" hidden"),
            "every panel shown, no control, without script:\n{drawn}"
        );
        // A row's own heading sits below its accordion heading.
        assert!(drawn.contains("<h4 class=\"lens__title\">"), "{drawn}");
        assert!(html.contains("/static/js/behaviours/accordion.js"));
        assert!(!html.contains("/static/js/behaviours/tabs.js"));
        assert_eq!(inline_scripts(&html), 0);

        let tabs = gather(
            app,
            &format!("{marker}_t"),
            serde_json::json!({ "filters": [{
                "exposed": false, "field": "title", "operator": "contains", "value": marker,
            }] }),
            serde_json::json!({
                "format": "list",
                "spread": { "name": "tabs", "settings": {
                    "label_field": "field_city", "orientation": "vertical",
                    "activation": "automatic", "accordion_below": "lg",
                } },
                "row": { "lens": "summary" },
            }),
        )
        .await;
        let html = get(app, &format!("/gather/{tabs}")).await;
        let drawn = main_part(&html, &tabs);
        assert!(
            drawn.contains("spread-tabs--vertical\""),
            "orientation is a class:\n{drawn}"
        );
        assert!(
            drawn.contains("data-behaviour=\"tabs\" data-spread=\"tabs\" data-orientation=\"vertical\" data-activation=\"automatic\" data-accordion-below=\"1024\""),
            "{drawn}"
        );
        assert_eq!(
            drawn
                .matches("<section class=\"spread-tabs__section\">")
                .count(),
            2
        );
        assert!(
            drawn.contains("<h3 class=\"spread-tabs__heading\">Lucca</h3>"),
            "{drawn}"
        );
        assert!(
            !drawn.contains("role=\"tab"),
            "tabs are made by the behaviour:\n{drawn}"
        );
        assert!(html.contains("/static/js/behaviours/tabs.js"));
        assert!(html.contains("/static/css/spreads/tabs.css"));
        assert_eq!(inline_scripts(&html), 0);
    });
}

/// B478f: a gallery's row with no image is drawn through its lens, inside
/// the set the `lightbox` behaviour enhances, with its translated labels.
/// A row with an image is a thumbnail linking to the file (the unit tests
/// of `display::spread_render` read the row's image; a conference has no
/// image field).
#[test]
fn a_gallery_row_without_an_image_is_drawn_through_its_lens() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        conference(
            app,
            &format!("Gallery conf {marker} 1"),
            serde_json::json!({}),
        )
        .await;
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "spread": { "name": "gallery", "settings": { "columns": { "base": 3 } } },
            }),
        )
        .await;
        let html = get(app, &format!("/gather/{query_id}")).await;
        let drawn = main_part(&html, &query_id);
        assert!(
            drawn.contains("data-behaviour=\"lightbox\" data-lightbox-set=\"\" data-loop=\"true\""),
            "{drawn}"
        );
        assert!(drawn.contains("data-label-close=\"Close\""), "{drawn}");
        assert!(drawn.contains("spread-gallery--cols-3"), "{drawn}");
        assert!(
            drawn.contains(
                "spread-gallery__cell spread-gallery__cell--text\"><article class=\"lens lens--card"
            ),
            "the row through the card lens:\n{drawn}"
        );
        assert!(!drawn.contains("data-lightbox-item"), "{drawn}");
        assert!(html.contains("/static/js/behaviours/lightbox.js"));
        assert!(html.contains("/static/css/spreads/gallery.css"));
        assert_eq!(inline_scripts(&html), 0);
    });
}

/// B547: a gallery names its lightbox sequence and group label mode, and
/// says the group label the dialog shows: on the spread its name, on each
/// group's list its innermost group heading, both from the plan. A gallery
/// with neither setting keeps today's: its own sequence, no group label.
#[test]
fn a_gallery_says_its_lightbox_sequence_and_group_labels() {
    run_test(async {
        let app = shared_app().await;
        let (marker, other) = (stamp(), stamp());
        for m in [&marker, &other] {
            for (n, city) in [(1, "Lucca"), (2, "Pisa")] {
                conference(
                    app,
                    &format!("Sequence conf {m} {n}"),
                    serde_json::json!({ "field_city": city }),
                )
                .await;
            }
        }
        let plain = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({ "format": "list", "spread": { "name": "gallery" } }),
        )
        .await;
        let html = get(app, &format!("/gather/{plain}")).await;
        let drawn = main_part(&html, &plain);
        assert!(
            drawn.contains("data-sequence=\"self\" data-group-label=\"none\""),
            "{drawn}"
        );

        let paged = gather(
            app,
            &other,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "spread": { "name": "gallery", "settings": {
                    "label": "Cities & towns", "sequence": "page", "group_label": "group",
                } },
                "wrapper": { "grouping": [{ "field": "fields.field_city" }] },
            }),
        )
        .await;
        let html = get(app, &format!("/gather/{paged}")).await;
        let drawn = main_part(&html, &paged);
        assert!(
            drawn.contains("data-sequence=\"page\" data-group-label=\"group\" data-lightbox-group=\"Cities &amp; towns\""),
            "{drawn}"
        );
        for city in ["Lucca", "Pisa"] {
            assert!(
                drawn.contains(&format!("data-lightbox-group=\"{city}\">")),
                "the {city} group's list:\n{drawn}"
            );
        }
        assert_eq!(inline_scripts(&html), 0);
    });
}

/// B547: an image look's lightbox finds its group label in every spread,
/// not only the gallery, all from the plan: an accordion's and a table's
/// groups each say their innermost heading, and the tabs and the carousel
/// their name (the spread draws no group headings).
#[test]
fn every_spread_says_the_group_label_an_image_lightbox_shows() {
    run_test(async {
        let app = shared_app().await;
        for spread in ["accordion", "table", "tabs", "carousel"] {
            let named = matches!(spread, "tabs" | "carousel");
            // Only the tabs and the carousel take a `label` setting.
            let settings = if named {
                serde_json::json!({ "label": "Rooms & views" })
            } else {
                serde_json::json!({})
            };
            let marker = stamp();
            for (n, city) in [(1, "Lucca"), (2, "Pisa")] {
                conference(
                    app,
                    &format!("Group label conf {marker} {n}"),
                    serde_json::json!({ "field_city": city }),
                )
                .await;
            }
            let query_id = gather(
                app,
                &marker,
                serde_json::json!({}),
                serde_json::json!({
                    "format": "list",
                    "spread": { "name": spread, "settings": settings },
                    "wrapper": { "grouping": [{ "field": "fields.field_city" }] },
                }),
            )
            .await;
            let html = get(app, &format!("/gather/{query_id}")).await;
            let drawn = main_part(&html, &query_id);
            if named {
                let wanted = format!(
                    "data-lightbox-group=\"Rooms &amp; views\" data-behaviour=\"{spread}\""
                );
                assert!(drawn.contains(&wanted), "{spread}: its name:\n{drawn}");
            } else {
                let after = if spread == "table" {
                    ">".to_string()
                } else {
                    format!(" data-behaviour=\"{spread}\"")
                };
                for city in ["Lucca", "Pisa"] {
                    assert!(
                        drawn.contains(&format!("data-lightbox-group=\"{city}\"{after}")),
                        "{spread}: the {city} group:\n{drawn}"
                    );
                }
            }
            assert_eq!(inline_scripts(&html), 0);
        }
    });
}

// ---------------------------------------------------------------------------
// Page sizes a visitor chooses.
// ---------------------------------------------------------------------------

/// The site's cap on rows a visitor may ask for: one test changes it, the
/// others read a choice under it.
static SHOW_ALL_CAP: common::SiteLock = common::SiteLock::new("spread:gather_show_all_cap");

/// `n` conferences titled with `marker`, numbered so they sort in order.
async fn conferences(app: &TestApp, marker: &str, n: usize) {
    for i in 1..=n {
        conference(
            app,
            &format!("Sized conf {marker} {i:02}"),
            serde_json::json!({}),
        )
        .await;
    }
}

/// The numbers of the marked conferences `drawn` links, in order.
fn listed(drawn: &str, marker: &str) -> Vec<usize> {
    drawn
        .match_indices(&format!("Sized conf {marker} "))
        .filter_map(|(at, found)| drawn[at + found.len()..].get(..2)?.parse().ok())
        .fold(Vec::new(), |mut seen, n: usize| {
            if seen.last() != Some(&n) {
                seen.push(n);
            }
            seen
        })
}

/// The `(value, selected)` of every option of the page size choice.
fn size_options(drawn: &str) -> Vec<(String, bool)> {
    let at = drawn
        .find("name=\"per_page\"")
        .unwrap_or_else(|| panic!("no page size choice:\n{drawn}"));
    let select = &drawn[at..at + drawn[at..].find("</select>").expect("a select")];
    select
        .split("<option")
        .skip(1)
        .map(|option| {
            let tag = &option[..option.find('>').expect("an option")];
            let value = tag.split("value=\"").nth(1).expect("a value");
            (
                value[..value.find('"').unwrap()].to_string(),
                tag.contains("selected"),
            )
        })
        .collect()
}

/// A visitor chooses how many results a page shows from the gather's closed
/// list, through the exposed form's own request: the rows change, the pager
/// keeps the choice, "all" shows every row, and a number nobody offered is
/// the gather's own.
#[test]
fn a_visitor_chooses_how_many_results_a_page_shows() {
    run_test(async {
        SHOW_ALL_CAP.hold_shared().await;
        let app = shared_app().await;
        let marker = stamp();
        conferences(app, &marker, 12).await;
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 5,
                "spread": { "name": "list" },
                "row": { "lens": "card" },
                "pager": { "enabled": true, "style": "full", "show_count": true },
                "page_sizes": { "sizes": [10], "all": true }
            }),
        )
        .await;
        let path = format!("/gather/{query_id}");
        let page = async |query: &str| {
            let html = get(app, &format!("{path}{query}")).await;
            main_part(&html, &query_id).to_string()
        };
        let chosen = |of: &str| {
            [("5", "5"), ("10", "10"), ("all", "all")]
                .map(|(value, name)| (value.to_string(), name == of))
                .to_vec()
        };

        let own = page("").await;
        assert_eq!(listed(&own, &marker), (1..=5).collect::<Vec<_>>(), "{own}");
        assert_eq!(size_options(&own), chosen("5"), "{own}");
        assert!(own.contains("Results per page"), "{own}");
        assert!(own.contains("page=2"), "{own}");
        assert!(!own.contains("per_page=5"), "one page, one address:\n{own}");

        let ten = page("?per_page=10").await;
        assert_eq!(listed(&ten, &marker), (1..=10).collect::<Vec<_>>(), "{ten}");
        assert_eq!(size_options(&ten), chosen("10"), "{ten}");
        assert!(ten.contains("per_page=10"), "the pager keeps it:\n{ten}");
        let second = page("?per_page=10&page=2").await;
        assert_eq!(listed(&second, &marker), [11, 12], "{second}");

        let all = page("?per_page=all").await;
        assert_eq!(listed(&all, &marker), (1..=12).collect::<Vec<_>>(), "{all}");
        assert_eq!(size_options(&all), chosen("all"), "{all}");
        assert!(!all.contains("page=2"), "nothing is left to page:\n{all}");

        for unknown in ["?per_page=7", "?per_page=0", "?per_page=lots"] {
            let html = page(unknown).await;
            assert_eq!(listed(&html, &marker).len(), 5, "{unknown}:\n{html}");
            assert_eq!(size_options(&html), chosen("5"), "{unknown}:\n{html}");
            assert!(!html.contains("per_page=7"), "{unknown}:\n{html}");
        }
    });
}

/// Set the site's cap on rows a visitor may ask for, put back as it was when
/// the test ends.
async fn set_show_all_cap(app: &TestApp, cap: u32) {
    const KEY: &str = "gather_show_all_cap";
    let before = SiteConfig::get(&app.db, KEY).await.expect("read the cap");
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        match before {
            Some(value) => {
                let _ = SiteConfig::set(&pool, KEY, value).await;
            }
            None => {
                let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                    .bind(KEY)
                    .execute(&pool)
                    .await;
            }
        }
    });
    SiteConfig::set(&app.db, KEY, serde_json::json!(cap))
        .await
        .expect("set the cap");
}

/// "All" is said only when it is true. On a list longer than the site's cap
/// the choice is the cap's own number, asking for all shows that many, and
/// the pager reaches the rest.
#[test]
fn all_is_offered_only_when_it_shows_every_row() {
    run_test(async {
        SHOW_ALL_CAP.hold().await;
        // An app of its own reads the changed cap; the shared one keeps the
        // value it has.
        shared_app().await.state.gather().site_show_all_cap().await;
        let app = &TestApp::new().await;
        set_show_all_cap(app, 8).await;
        let marker = stamp();
        conferences(app, &marker, 9).await;
        let display = serde_json::json!({
            "format": "list",
            "items_per_page": 5,
            "spread": { "name": "list" },
            "row": { "lens": "card" },
            "pager": { "enabled": true, "style": "full", "show_count": true },
            "page_sizes": { "sizes": [], "all": true }
        });
        let long = gather(
            app,
            &format!("{marker}long"),
            serde_json::json!({ "filters": [
                { "exposed": false, "field": "title", "operator": "contains", "value": marker },
            ] }),
            display.clone(),
        )
        .await;
        let path = |query: &str| format!("/gather/{long}{query}");
        let html = get(app, &path("?per_page=all")).await;
        let drawn = main_part(&html, &long);
        assert_eq!(
            size_options(drawn),
            [("5".to_string(), false), ("8".to_string(), true)],
            "{drawn}"
        );
        assert_eq!(listed(drawn, &marker).len(), 8, "{drawn}");
        assert!(drawn.contains("per_page=8"), "{drawn}");
        let html = get(app, &path("?per_page=8&page=2")).await;
        assert_eq!(listed(main_part(&html, &long), &marker), [9], "{html}");

        // Eight of them fit, so the same choice is every row again.
        let fits = gather(
            app,
            &marker,
            serde_json::json!({ "filters": [
                { "exposed": false, "field": "title", "operator": "contains", "value": marker },
                { "exposed": false, "field": "title", "operator": "not_equals",
                  "value": format!("Sized conf {marker} 09") },
            ] }),
            display,
        )
        .await;
        let html = get(app, &format!("/gather/{fits}?per_page=all")).await;
        let drawn = main_part(&html, &fits);
        assert_eq!(
            size_options(drawn),
            [("5".to_string(), false), ("all".to_string(), true)],
            "{drawn}"
        );
        assert_eq!(listed(drawn, &marker).len(), 8, "{drawn}");
    });
}

/// A gather that skips its first rows pages through all the others, whatever
/// page size a visitor asked for: page two starts where page one stopped.
#[test]
fn a_page_size_on_a_gather_with_an_offset_reaches_every_row() {
    run_test(async {
        SHOW_ALL_CAP.hold().await;
        shared_app().await.state.gather().site_show_all_cap().await;
        let app = &TestApp::new().await;
        set_show_all_cap(app, 8).await;
        let marker = stamp();
        conferences(app, &marker, 12).await;
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 5,
                "offset": 3,
                "spread": { "name": "list" },
                "row": { "lens": "card" },
                "pager": { "enabled": true, "style": "full", "show_count": true },
                "page_sizes": { "sizes": [], "all": true }
            }),
        )
        .await;
        for (size, pages) in [
            ("", vec![(4..=8), (9..=12)]),
            ("per_page=all", vec![(4..=11), (12..=12)]),
        ] {
            let mut path = format!("/gather/{query_id}?{size}");
            for (i, rows) in pages.iter().enumerate() {
                let html = get(app, &path).await;
                let drawn = main_part(&html, &query_id);
                assert_eq!(
                    listed(drawn, &marker),
                    rows.clone().collect::<Vec<_>>(),
                    "{path}:\n{drawn}"
                );
                // The next page by the link the pager prints, if there is one.
                let next = format!("page={}", i + 2);
                let link = links(drawn)
                    .into_iter()
                    .map(|(href, _)| href.replace("&amp;", "&"))
                    .find(|href| href.split(['?', '&']).any(|pair| pair == next));
                assert_eq!(link.is_some(), i + 1 < pages.len(), "{path}:\n{drawn}");
                if let Some(link) = link {
                    path = if link.starts_with('/') {
                        link
                    } else {
                        format!("/gather/{query_id}{link}")
                    };
                }
            }
        }
    });
}

/// The site's cap holds for every size on offer, the gather's own included:
/// one that shows more a page than a visitor may ask for shows the cap.
#[test]
fn a_gathers_own_size_over_the_cap_is_the_cap() {
    run_test(async {
        SHOW_ALL_CAP.hold().await;
        shared_app().await.state.gather().site_show_all_cap().await;
        let app = &TestApp::new().await;
        set_show_all_cap(app, 8).await;
        let marker = stamp();
        conferences(app, &marker, 10).await;
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 50,
                "spread": { "name": "list" },
                "row": { "lens": "card" },
                "pager": { "enabled": true, "style": "full", "show_count": true },
                "page_sizes": { "sizes": [5] }
            }),
        )
        .await;
        for query in ["", "?per_page=50"] {
            let html = get(app, &format!("/gather/{query_id}{query}")).await;
            let drawn = main_part(&html, &query_id);
            assert_eq!(
                listed(drawn, &marker),
                (1..=8).collect::<Vec<_>>(),
                "{query}:\n{drawn}"
            );
            assert_eq!(
                size_options(drawn),
                [("5".to_string(), false), ("8".to_string(), true)],
                "{query}:\n{drawn}"
            );
            assert!(drawn.contains("page=2"), "{query}:\n{drawn}");
        }
    });
}

// ---------------------------------------------------------------------------
// The two empty texts.
// ---------------------------------------------------------------------------

/// A list with nothing in it and a search that matches nothing say different
/// things, each filtered as `filtered_html`; an address that names a filter
/// with no value is no search.
#[test]
fn a_search_with_no_matches_says_so_and_an_empty_list_says_it_is_empty() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        conference(app, &format!("Empty conf {marker}"), serde_json::json!({})).await;
        let display = serde_json::json!({
            "format": "list",
            "items_per_page": 5,
            "spread": { "name": "list" },
            "row": { "lens": "card" },
            "empty_text": "No conferences <em>yet</em>.<script>x()</script>",
            "no_matches_text": "No conference <strong>matches</strong>.<script>x()</script>"
        });
        let with_filter = |marker: &str| {
            serde_json::json!({ "filters": [
                { "exposed": false, "field": "title", "operator": "contains", "value": marker },
                { "exposed": true, "field": "fields.field_city", "operator": "equals",
                  "value": null, "exposed_label": "City" },
            ] })
        };
        const NOTHING: &str = "No conferences <em>yet</em>.";
        const NO_MATCH: &str = "No conference <strong>matches</strong>.";

        let some = gather(app, &marker, with_filter(&marker), display.clone()).await;
        let html = get(app, &format!("/gather/{some}?fields.field_city=Atlantis")).await;
        let drawn = main_part(&html, &some);
        assert!(
            drawn.contains(NO_MATCH) && !drawn.contains(NOTHING),
            "{drawn}"
        );
        assert!(drawn.contains("gather-empty--filtered"), "{drawn}");
        assert!(!drawn.contains("x()"), "{drawn}");
        let html = get(app, &format!("/gather/{some}?fields.field_city=")).await;
        assert!(
            main_part(&html, &some).contains(&format!("Empty conf {marker}")),
            "{html}"
        );

        let none = gather(
            app,
            &format!("{marker}none"),
            with_filter(&format!("{marker}none")),
            display,
        )
        .await;
        // Null and an empty list are no value either: neither narrows the list.
        for query in [
            "",
            "?fields.field_city=",
            "?fields.field_city=null",
            "?fields.field_city=%5B%5D",
        ] {
            let html = get(app, &format!("/gather/{none}{query}")).await;
            let drawn = main_part(&html, &none);
            assert!(
                drawn.contains(NOTHING) && !drawn.contains(NO_MATCH),
                "{drawn}"
            );
            assert!(!drawn.contains("gather-empty--filtered"), "{drawn}");
        }

        // A gather that wrote neither still tells the two apart.
        let plain = gather(
            app,
            &format!("{marker}plain"),
            with_filter(&marker),
            serde_json::json!({ "format": "list", "items_per_page": 5, "spread": { "name": "list" } }),
        )
        .await;
        let html = get(app, &format!("/gather/{plain}?fields.field_city=Atlantis")).await;
        assert!(
            main_part(&html, &plain).contains("Nothing matches your filters."),
            "{html}"
        );
    });
}

// ---------------------------------------------------------------------------
// Links that name their item.
// ---------------------------------------------------------------------------

/// The links of `drawn`: each one's `href` and its text without tags, what a
/// screen reader reads less what is hidden from it.
fn links(drawn: &str) -> Vec<(String, String)> {
    drawn
        .split("<a ")
        .skip(1)
        .map(|part| {
            let part = &part[..part.find("</a>").expect("a closed link")];
            let (tag, inner) = part.split_once('>').expect("a link's tag");
            let href = tag.split("href=\"").nth(1).expect("an href");
            let href = href[..href.find('"').unwrap()].to_string();
            let mut text = String::new();
            let mut rest = inner.replace("<span aria-hidden=\"true\">&rarr;</span>", "");
            while let Some(open) = rest.find('<') {
                text.push_str(&rest[..open]);
                let close = rest[open..].find('>').expect("a closed tag");
                rest = rest[open + close + 1..].to_string();
            }
            text.push_str(&rest);
            (href, text.trim().to_string())
        })
        .collect()
}

/// Twenty rows, twenty "Read more" links, twenty names: each one's text ends
/// in its item's title (WCAG 2.4.4), with no `aria-label` doing it.
#[test]
fn every_read_more_in_a_list_has_its_own_name() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        conferences(app, &marker, 20).await;
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "list",
                "items_per_page": 20,
                "spread": { "name": "list" },
                "row": { "lens": "teaser" }
            }),
        )
        .await;
        let html = get(app, &format!("/gather/{query_id}")).await;
        let drawn = main_part(&html, &query_id);
        let names: Vec<String> = links(drawn)
            .into_iter()
            .map(|(_, name)| name)
            .filter(|name| name.starts_with("Read more"))
            .collect();
        assert_eq!(names.len(), 20, "one a row: {names:?}\n{drawn}");
        for (i, name) in names.iter().enumerate() {
            assert_eq!(
                *name,
                format!("Read more: Sized conf {marker} {:02}", i + 1),
                "{drawn}"
            );
        }
        assert!(!drawn.contains("aria-label=\"Read more"), "{drawn}");
    });
}

/// A card that is one link has exactly one link to its item, its title's,
/// with no link inside another; without the setting it keeps the ones its
/// lens draws.
#[test]
fn a_card_link_is_the_only_link_to_its_item() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        conferences(app, &marker, 3).await;
        let page = async |key: &str, row: serde_json::Value| {
            let query_id = gather(
                app,
                &format!("{marker}{key}"),
                serde_json::json!({ "filters": [
                    { "exposed": false, "field": "title", "operator": "contains", "value": marker },
                ] }),
                serde_json::json!({
                    "format": "grid",
                    "items_per_page": 5,
                    "spread": { "name": "grid" },
                    "row": row
                }),
            )
            .await;
            let html = get(app, &format!("/gather/{query_id}")).await;
            (
                main_part(&html, &query_id).to_string(),
                html.contains("/static/css/spreads/card-links.css"),
            )
        };

        let (plain, sheet) = page("a", serde_json::json!({ "lens": "teaser" })).await;
        assert!(!plain.contains("lens__card-link") && !sheet, "{plain}");
        assert_eq!(links(&plain).len(), 6, "title and Read more: {plain}");

        let (card, sheet) = page(
            "b",
            serde_json::json!({ "lens": "teaser", "card_link": true }),
        )
        .await;
        assert!(card.contains("spread--card-links"), "{card}");
        assert!(sheet, "its stylesheet, only on a page that uses it");
        for cell in card.split("spread-grid__cell").skip(1) {
            let found = links(cell);
            assert_eq!(found.len(), 1, "one link a card: {found:?}\n{cell}");
            assert!(
                found[0].1.starts_with("Sized conf"),
                "named by the title: {found:?}"
            );
            assert_eq!(cell.matches("lens__card-link").count(), 1, "{cell}");
            assert!(!cell.contains("Read more"), "{cell}");
        }
        assert_eq!(card.matches("spread-grid__cell").count(), 3, "{card}");

        // A lens whose title is a line of linked text is a card all the same.
        let (compact, _) = page(
            "c",
            serde_json::json!({ "lens": "compact", "card_link": true }),
        )
        .await;
        assert_eq!(compact.matches("lens__card-link").count(), 3, "{compact}");
        assert_eq!(links(&compact).len(), 3, "{compact}");
    });
}

// ---------------------------------------------------------------------------
// The width of a cell.
// ---------------------------------------------------------------------------

/// A stored `cell_width` that is not in the grammar does not break its page:
/// the gather draws, its cells read as the whole content width, and the next
/// save through the builder drops it.
#[test]
fn a_gather_with_an_unreadable_cell_width_still_draws() {
    run_test(async {
        let app = shared_app().await;
        let marker = stamp();
        conferences(app, &marker, 2).await;
        let query_id = gather(
            app,
            &marker,
            serde_json::json!({}),
            serde_json::json!({
                "format": "grid",
                "items_per_page": 5,
                "spread": { "name": "grid" },
                "row": { "lens": "card" }
            }),
        )
        .await;
        sqlx::query(
            "UPDATE site_gather_query SET display = jsonb_set(display, '{cell_width}', $2) \
             WHERE query_id = $1",
        )
        .bind(&query_id)
        .bind(serde_json::json!("calc(50vw - 1rem)"))
        .execute(&app.db)
        .await
        .expect("store the old text");
        app.state
            .gather()
            .reload_from_db()
            .await
            .expect("reload gathers");
        let html = get(app, &format!("/gather/{query_id}")).await;
        assert_eq!(
            listed(main_part(&html, &query_id), &marker),
            [1, 2],
            "{html}"
        );
    });
}
