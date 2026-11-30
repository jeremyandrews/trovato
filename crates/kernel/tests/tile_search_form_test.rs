#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B343: a `custom_html` tile keeps a plain GET search form in the
//! `full_html` format, and the built-in `search_form` tile.
//!
//! B85b put every `custom_html` tile body through its text format's
//! sanitizer, and every named ammonia policy, `full_html` included, strips
//! `<form>`, `<input>`, `<button>`, `<label>` and `<select>`. A site migrated
//! onto the kernel whose imported "search" block is a plain HTML form (as a
//! Drupal block, or any hand-written search box) then rendered empty, with no
//! per-tile template override a migrated site could be expected to know
//! about. `full_html`'s allowlist now keeps a simple GET search form, so that
//! migrated content renders unchanged; every other format still strips one,
//! and a form in a less trusted shape (an off-site `action`, an event
//! handler, a `javascript:` URL, a `password`/`file`/`hidden` input) still
//! loses the part a reader could abuse even in `full_html`; a `POST` form is
//! kept but made inert, so it submits nothing.
//!
//! The second half of this file tests the other way B343 lets a site get a
//! search box: the built-in `search_form` tile, which needs no HTML or text
//! format at all.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::models::{CreateItem, CreateUrlAlias, UrlAlias};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

fn stamp() -> String {
    format!("m{}", Uuid::now_v7().simple())
}

/// A GET search form, the shape an imported "search" block writes: a form to
/// `/search`, a labelled text input named `q`, and a Search button.
const SEARCH_FORM_BODY: &str = r#"<form action="/search" method="get"><label for="edit-keys">Search</label><input type="text" name="keys" id="edit-keys"><button type="submit">Search</button></form>"#;

/// A `custom_html` tile in the sidebar, `body` in `format`. Removed when the
/// test ends.
async fn custom_html_tile(app: &TestApp, machine_name: &str, body: &str, format: &str) -> Uuid {
    let tile = Tile::create(
        &app.db,
        CreateTile {
            machine_name: machine_name.to_string(),
            label: format!("Tile {machine_name}"),
            region: Some("sidebar".to_string()),
            tile_type: Some("custom_html".to_string()),
            config: Some(serde_json::json!({
                "body": body,
                "format": format,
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
    id
}

/// A page that draws the sidebar: an empty gather's own page. The front page
/// and the account pages replace the content block the sidebar is drawn in,
/// so a sidebar tile never shows on `/`.
async fn sidebar_page(app: &TestApp) -> String {
    let marker = stamp();
    let query_id = format!("b343_page_{marker}");
    let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(serde_json::json!({
        "query_id": query_id,
        "label": format!("B343 page {marker}"),
        "definition": {
            "base_table": "item",
            "filters": [{
                "exposed": false,
                "field": "title",
                "operator": "contains",
                "value": format!("nosuchtitle{marker}"),
            }],
            "stage_aware": true,
        },
        "display": { "format": "table", "items_per_page": 20 },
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
    format!("/gather/{query_id}")
}

async fn get(app: &TestApp, path: &str) -> String {
    let response = app
        .request(Request::get(path).body(Body::empty()).unwrap())
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {path}");
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// The markup of the tile `machine_name`: up to the next tile, or the end of
/// the sidebar.
fn tile_html<'a>(html: &'a str, machine_name: &str) -> &'a str {
    let start = html
        .find(&format!("id=\"tile-{machine_name}\""))
        .unwrap_or_else(|| panic!("no tile {machine_name} in:\n{html}"));
    let rest = &html[start..];
    let next_tile = rest[1..].find("id=\"tile-").map(|i| i + 1);
    let end = next_tile
        .or_else(|| rest.find("</aside>"))
        .unwrap_or(rest.len());
    &rest[..end]
}

/// The trimmed text of the first `<label>` in `html`.
fn label_text(html: &str) -> Option<String> {
    let start = html.find("<label")?;
    let open_end = start + html[start..].find('>')? + 1;
    let close = open_end + html[open_end..].find("</label>")?;
    Some(html[open_end..close].trim().to_string())
}

/// The value of `attribute` on the first tag `from` (such as `"<form"`) in
/// `html`, read from that tag alone.
fn attribute_after<'a>(html: &'a str, from: &str, attribute: &str) -> Option<&'a str> {
    let rest = &html[html.find(from)?..];
    // Only the tag itself: up to its closing `>`.
    let rest = &rest[..rest.find('>')?];
    let needle = format!(" {attribute}=\"");
    let start = rest.find(&needle)? + needle.len();
    let end = start + rest[start..].find('"')?;
    Some(&rest[start..end])
}

/// `attribute_after` reads the named tag's own attributes only: an attribute
/// the tag lacks is not borrowed from the next element.
#[test]
fn attribute_after_reads_only_the_named_tag() {
    let html = r#"<form id="f"><input aria-labelledby="x" id="i">"#;
    assert_eq!(attribute_after(html, "<form", "aria-labelledby"), None);
    assert_eq!(attribute_after(html, "<form", "id"), Some("f"));
    assert_eq!(attribute_after(html, "<input", "id"), Some("i"));
}

/// A plain GET search form, pasted into a `full_html` tile, used to render
/// with no form at all: `full_html`'s allowlist stripped `<form>`, `<input>`,
/// `<button>` and `<label>` exactly like every other named policy.
#[test]
fn full_html_keeps_a_plain_get_search_form_intact() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let machine = format!("b343_full_{}", stamp());
        custom_html_tile(app, &machine, SEARCH_FORM_BODY, "full_html").await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);

        assert!(tile.contains("<form"), "the form survives: {tile}");
        assert!(tile.contains(r#"action="/search""#), "{tile}");
        assert!(tile.contains(r#"method="get""#), "{tile}");
        assert!(
            tile.contains(r#"<label for="edit-keys">Search</label>"#),
            "{tile}"
        );
        assert!(
            tile.contains(r#"<input type="text" name="keys" id="edit-keys">"#),
            "{tile}"
        );
        assert!(
            tile.contains(r#"<button type="submit">Search</button>"#),
            "{tile}"
        );
    });
}

/// Every other format still strips the same form: `full_html` alone gained an
/// exception, nothing else in the sanitizer changed.
#[test]
fn filtered_html_still_strips_the_search_form() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let machine = format!("b343_filtered_{}", stamp());
        custom_html_tile(app, &machine, SEARCH_FORM_BODY, "filtered_html").await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);

        assert!(!tile.contains("<form"), "{tile}");
        assert!(!tile.contains("<input"), "{tile}");
        assert!(!tile.contains("<button"), "{tile}");
        assert!(!tile.contains("<label"), "{tile}");
    });
}

/// A `POST` form is made inert: its `method` becomes `dialog`, which outside a
/// `<dialog>` submits nothing. Dropping `method` instead would turn it into a
/// GET form and put the values meant for a request body into a URL.
#[test]
fn full_html_makes_a_post_form_inert() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let machine = format!("b343_getonly_{}", stamp());
        let body = r#"<form action="/search" method="post"><input type="text" name="keys"></form>"#;
        custom_html_tile(app, &machine, body, "full_html").await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);

        assert!(tile.contains("<form"), "{tile}");
        assert!(!tile.contains("post"), "{tile}");
        assert_eq!(
            attribute_after(tile, "<form", "method"),
            Some("dialog"),
            "{tile}"
        );
    });
}

/// An `action` on another origin is dropped from a stored tile body. Every
/// other shape the policy refuses (protocol-relative, script schemes, a tab
/// smuggled into the path) is covered by the sanitizer's own unit tests;
/// this checks the tile path applies that policy at all.
#[test]
fn full_html_strips_an_off_site_form_action() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let machine = format!("b343_offsite_{}", stamp());
        let body =
            r#"<form action="https://evil.example/search"><input type="text" name="q"></form>"#;
        custom_html_tile(app, &machine, body, "full_html").await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);
        assert!(tile.contains("<form"), "{tile}");
        assert!(!tile.contains("evil.example"), "{tile}");
    });
}

/// An event handler on a form or its fields is removed like anywhere else in
/// `full_html`.
#[test]
fn full_html_strips_an_event_handler_from_a_form() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let machine = format!("b343_handler_{}", stamp());
        let body = r#"<form action="/search" onsubmit="evil()"><input type="text" name="q" onfocus="evil()"></form>"#;
        custom_html_tile(app, &machine, body, "full_html").await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);
        assert!(!tile.contains("onsubmit"), "{tile}");
        assert!(!tile.contains("onfocus"), "{tile}");
        assert!(!tile.contains("evil"), "{tile}");
    });
}

/// An input whose type is not on the allowed list loses its type, so the
/// browser treats it as a plain text box, rather than keeping a password,
/// file picker or hidden field a pasted body should not get.
#[test]
fn full_html_strips_a_disallowed_input_type() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        for (index, bad_type) in ["password", "file", "hidden"].into_iter().enumerate() {
            let machine = format!("b343_intype_{index}_{}", stamp());
            let body = format!(r#"<input type="{bad_type}" name="q">"#);
            custom_html_tile(app, &machine, &body, "full_html").await;

            let html = get(app, &page).await;
            let tile = tile_html(&html, &machine);
            assert!(!tile.contains(bad_type), "{bad_type}: {tile}");
        }
    });
}

/// An `action` that is an absolute URL on the site's own origin (`SITE_URL`)
/// is kept, written as the site path it names, so the form still reaches the
/// search route rather than losing its action and submitting to whatever page
/// it happens to be on. A migrated block often carries its old absolute URL.
#[test]
fn full_html_keeps_an_absolute_same_origin_action_as_a_site_path() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let origin = app
            .state
            .runtime()
            .site_url
            .trim_end_matches('/')
            .to_string();
        let machine = format!("b343_sameorigin_{}", stamp());
        let body = format!(
            r#"<form action="{origin}/search?x=1" method="get"><input type="text" name="q"></form>"#
        );
        custom_html_tile(app, &machine, &body, "full_html").await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);
        assert!(tile.contains(r#"action="/search?x=1""#), "{origin}: {tile}");
        assert!(!tile.contains(&origin), "written as a site path: {tile}");
    });
}

/// `aria-labelledby` and `aria-describedby` survive on a form, its input and
/// its button in `full_html`, so a form labelled by a heading elsewhere in
/// the tile keeps its accessible name.
#[test]
fn full_html_keeps_aria_labelledby_and_describedby_on_a_form() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let machine = format!("b343_aria_{}", stamp());
        let body = r#"<h4 id="find-head">Find</h4><p id="find-help">Words</p><form action="/search" aria-labelledby="find-head" aria-describedby="find-help"><input type="search" name="q" aria-labelledby="find-head" aria-describedby="find-help"><button type="submit" aria-describedby="find-help">Go</button></form>"#;
        custom_html_tile(app, &machine, body, "full_html").await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);
        for tag in ["<form", "<input"] {
            assert_eq!(
                attribute_after(tile, tag, "aria-labelledby"),
                Some("find-head"),
                "{tag}: {tile}"
            );
            assert_eq!(
                attribute_after(tile, tag, "aria-describedby"),
                Some("find-help"),
                "{tag}: {tile}"
            );
        }
        assert_eq!(
            attribute_after(tile, "<button", "aria-describedby"),
            Some("find-help"),
            "{tile}"
        );
    });
}

// -------------------------------------------------------------------------
// The `search_form` tile itself (B343)
// -------------------------------------------------------------------------

/// Advisory-lock key guarding this file's item-type seeding (search_form
/// tile tests only; the sanitizer tests above need no item type).
const TYPE_SEED_LOCK: i64 = 0x_B343_0000_0001;

const ITEM_TYPE: &str = "b343_search_form_tile_test";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn ensure_item_type(app: &TestApp) {
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");

    let settings = serde_json::json!({ "fields": [] });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'B343 Search Form Tile Test', 'Fixture type for the search form tile', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .expect("seed item type");
    tx.commit().await.expect("commit type seed");

    app.state
        .content_types()
        .replace(
            ITEM_TYPE,
            "B343 Search Form Tile Test",
            Some("Fixture type for the search form tile"),
            settings,
        )
        .await
        .ok();
}

/// A published item, with an alias for each of `languages`. Removed when the
/// test ends.
async fn page(app: &TestApp, slug: &str, languages: &[&str]) -> String {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: format!("Page {slug}"),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("search form tile test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;

    let alias = format!("/{slug}");
    for language in languages {
        UrlAlias::create(
            &app.db,
            CreateUrlAlias {
                source: format!("/item/{id}"),
                alias: alias.clone(),
                language: Some(language.to_string()),
                stage_id: Some(LIVE_STAGE_ID),
            },
        )
        .await
        .expect("create alias");
    }

    let pool = app.db.clone();
    let state = app.state.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = state.items().delete(id, &admin()).await;
    });

    alias
}

/// A `search_form` tile in the sidebar, with `config`. Removed when the test
/// ends.
async fn search_form_tile(app: &TestApp, machine_name: &str, config: serde_json::Value) -> Uuid {
    let tile = Tile::create(
        &app.db,
        CreateTile {
            machine_name: machine_name.to_string(),
            // Not "Search": the tile's heading must not supply the word a
            // fallback test looks for.
            label: "Sidebar finder".to_string(),
            region: Some("sidebar".to_string()),
            tile_type: Some("search_form".to_string()),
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
    id
}

/// A `search_form` tile renders a labelled GET form to `/search`, its field's
/// title and placeholder from the tile's config.
#[test]
fn search_form_tile_renders_a_labelled_get_form_to_search() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let machine = format!("b343_tile_{}", stamp());
        search_form_tile(
            app,
            &machine,
            serde_json::json!({ "label": "Find it", "placeholder": "Type here..." }),
        )
        .await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);
        assert!(tile.contains("<form"), "{tile}");
        assert!(tile.contains(r#"action="/search""#), "{tile}");
        assert!(tile.contains(r#"method="get""#), "{tile}");
        assert!(tile.contains("Find it"), "{tile}");
        assert!(tile.contains("Type here..."), "{tile}");
    });
}

/// With no `label` or `placeholder` set, the tile falls back to "Search" and
/// "Search...".
#[test]
fn search_form_tile_falls_back_to_search_with_a_blank_config() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let machine = format!("b343_tile_blank_{}", stamp());
        search_form_tile(app, &machine, serde_json::json!({})).await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);
        assert_eq!(label_text(tile).as_deref(), Some("Search"), "{tile}");
        assert!(tile.contains(r#"placeholder="Search…""#), "{tile}");
    });
}

/// A label or placeholder saved as nothing but spaces falls back like a blank
/// one, rather than drawing an empty label and an empty placeholder.
#[test]
fn search_form_tile_falls_back_to_search_when_settings_are_only_spaces() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let machine = format!("b343_tile_spaces_{}", stamp());
        search_form_tile(
            app,
            &machine,
            serde_json::json!({ "label": "   ", "placeholder": " " }),
        )
        .await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);
        assert_eq!(label_text(tile).as_deref(), Some("Search"), "{tile}");
        assert_eq!(
            attribute_after(tile, "<input", "placeholder"),
            Some("Search…"),
            "{tile}"
        );
    });
}

/// The tile's action carries the viewer's language prefix, so a page read in
/// Italian posts to `/it/search`, not `/search`.
#[test]
fn search_form_tile_prefixes_the_action_with_the_viewers_language() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let marker = stamp();
        let it_alias = page(app, &format!("b343-{marker}"), &["en", "it"]).await;
        let machine = format!("b343_tile_lang_{}", stamp());
        search_form_tile(app, &machine, serde_json::json!({})).await;

        let it_href = format!("/it{it_alias}");
        let html = get(app, &it_href).await;
        let tile = tile_html(&html, &machine);
        assert!(tile.contains(r#"action="/it/search""#), "{tile}");
    });
}

/// The tile renders nothing on the search page itself, which already shows
/// the same form.
#[test]
fn search_form_tile_is_not_shown_on_the_search_page() {
    run_test(async {
        let app = shared_app().await;
        let machine = format!("b343_tile_onsearch_{}", stamp());
        search_form_tile(app, &machine, serde_json::json!({})).await;

        let html = get(app, "/search").await;
        assert!(
            !html.contains(&format!("id=\"tile-{machine}\"")),
            "no second search box on the search page:\n{html}"
        );
    });
}

/// Two `search_form` tiles on one page each get their own form and input ids,
/// and each label points at its own tile's input, so neither label focuses
/// the other tile's box and the page has no duplicate id.
#[test]
fn two_search_form_tiles_on_one_page_have_distinct_ids() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let first = format!("b343_tile_twin_a_{}", stamp());
        let second = format!("b343_tile_twin_b_{}", stamp());
        search_form_tile(app, &first, serde_json::json!({})).await;
        search_form_tile(app, &second, serde_json::json!({})).await;

        let html = get(app, &page).await;
        let mut input_ids = Vec::new();
        let mut form_ids = Vec::new();
        for machine in [&first, &second] {
            let tile = tile_html(&html, machine);
            let input_id = attribute_after(tile, "<input", "id").expect("input id");
            let label_for = attribute_after(tile, "<label", "for").expect("label for");
            assert_eq!(label_for, input_id, "{machine}: {tile}");
            assert_eq!(
                attribute_after(tile, "<input", "name"),
                Some("q"),
                "the query parameter is unchanged: {tile}"
            );
            input_ids.push(input_id.to_string());
            form_ids.push(
                attribute_after(tile, "<form", "id")
                    .expect("form id")
                    .to_string(),
            );
        }
        assert_ne!(input_ids[0], input_ids[1], "{input_ids:?}");
        assert_ne!(form_ids[0], form_ids[1], "{form_ids:?}");
        // Every id inside either tile, the submit button's included, occurs
        // once on the whole page.
        for machine in [&first, &second] {
            let tile = tile_html(&html, machine);
            let ids: Vec<&str> = tile
                .match_indices(" id=\"")
                .filter_map(|(at, needle)| {
                    let value = &tile[at + needle.len()..];
                    value.find('"').map(|end| &value[..end])
                })
                .collect();
            assert!(ids.len() >= 3, "form, input and button ids: {ids:?}");
            for id in ids {
                assert_eq!(
                    html.matches(&format!("id=\"{id}\"")).count(),
                    1,
                    "id {id} is unique on the page"
                );
            }
        }
    });
}
