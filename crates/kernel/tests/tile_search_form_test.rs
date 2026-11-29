#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A `custom_html` tile keeps a plain GET search form in the `full_html`
//! format (B343).
//!
//! B85b put every `custom_html` tile body through its text format's
//! sanitizer, and every named ammonia policy — `full_html` included — strips
//! `<form>`, `<input>`, `<button>`, `<label>` and `<select>`. A site migrated
//! onto the kernel whose imported "search" block is a plain HTML form (as a
//! Drupal block, or any hand-written search box) then rendered empty, with no
//! per-tile template override a migrated site could be expected to know
//! about. `full_html`'s allowlist now keeps a simple GET search form, so that
//! migrated content renders unchanged; every other format still strips one,
//! and a form in a less trusted shape (`POST`, an off-site `action`, an event
//! handler, a `javascript:` URL, a `password`/`file`/`hidden` input) still
//! loses the part a reader could abuse even in `full_html`.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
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

/// The red case (B343): a plain GET search form, pasted into a `full_html`
/// tile, used to render with no form at all — `full_html`'s allowlist
/// stripped `<form>`, `<input>`, `<button>` and `<label>` exactly like every
/// other named policy. This is the test the task shows failing on `main`.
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

/// A `POST` form keeps its fields but loses `method`, so a browser falls back
/// to the one method this policy allows: GET.
#[test]
fn full_html_strips_method_post_from_a_form() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        let machine = format!("b343_getonly_{}", stamp());
        let body =
            r#"<form action="/search" method="post"><input type="text" name="keys"></form>"#;
        custom_html_tile(app, &machine, body, "full_html").await;

        let html = get(app, &page).await;
        let tile = tile_html(&html, &machine);

        assert!(tile.contains("<form"), "{tile}");
        assert!(!tile.contains("post"), "{tile}");
    });
}

/// An `action` that does not resolve to this site's own origin is dropped:
/// the sanitizer has no request context to compare an absolute URL against.
#[test]
fn full_html_strips_an_off_site_form_action() {
    run_test(async {
        let app = shared_app().await;
        let page = sidebar_page(app).await;
        for (label, action) in [
            ("https", "https://evil.example/search"),
            ("http", "http://evil.example/search"),
            ("protocol_relative", "//evil.example/search"),
            ("javascript", "javascript:alert(1)"),
        ] {
            let machine = format!("b343_offsite_{label}_{}", stamp());
            let body = format!(r#"<form action="{action}"><input type="text" name="q"></form>"#);
            custom_html_tile(app, &machine, &body, "full_html").await;

            let html = get(app, &page).await;
            let tile = tile_html(&html, &machine);
            assert!(!tile.contains("evil.example"), "{label}: {tile}");
            assert!(!tile.contains("javascript:"), "{label}: {tile}");
        }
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

/// An input whose type is not on the allowed list loses its type — the
/// browser then treats it as a plain text box — rather than keeping a
/// password, file picker or hidden field a pasted body should not get.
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
