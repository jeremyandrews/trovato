#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B336 Part 1: a search result links the item's pretty address, not `/item/{uuid}`.
//!
//! `templates/search.html` built every result's link by hand,
//! `/item/{{ result.id }}`, because `SearchResult` carried an `id` and nothing
//! else: the same defect `resolve_row_urls` fixed for a gather row, left open
//! here. The search route now resolves the whole page of results through the
//! same alias lookup, once, and hands the template a ready `url`.
//!
//! Also here: the fallback `/item/{id}` link, and the aliased link, both carry
//! the request's language prefix, and so does the search form's own `action`.
//! None of the three did before (B335).
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateUrlAlias, UrlAlias};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn unique_term(prefix: &str) -> String {
    let id = Uuid::now_v7().simple().to_string();
    format!("{prefix}{}", &id[id.len() - 12..])
}

/// Publish a conference item carrying `term` in its title and body, so a
/// search for `term` finds exactly it. Cleaned up when the test ends.
async fn publish(app: &TestApp, term: &str) -> Uuid {
    app.ensure_conference_type().await;
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: format!("Result link test {term}"),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({ "field_start_date": "2026-05-01", "field_end_date": "2026-05-02", "field_body": { "value": format!("About {term} and nothing else.") } })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("b336 search result url test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item");
    let id = item.id;
    let items = std::sync::Arc::clone(app.state.items());
    common::defer_cleanup(move || async move {
        let _ = items.delete(id, &admin()).await;
    });
    id
}

async fn alias(app: &TestApp, id: Uuid, path: &str) {
    UrlAlias::create(
        &app.db,
        CreateUrlAlias {
            source: format!("/item/{id}"),
            alias: path.to_string(),
            language: Some("en".to_string()),
            stage_id: Some(LIVE_STAGE_ID),
        },
    )
    .await
    .expect("create alias");
}

fn search_uri(path: &str, query: &str) -> String {
    format!("{path}?q={}", urlencoding::encode(query))
}

async fn get(app: &TestApp, uri: &str) -> (StatusCode, String) {
    let response = app
        .request(Request::get(uri).body(Body::empty()).unwrap())
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    // Tera's default autoescape writes a path's `/` as `&#x2F;` in an
    // attribute value (valid HTML, awkward to assert against); unescaped
    // here the same way other front-end tests in this crate do.
    let body = String::from_utf8_lossy(&bytes).replace("&#x2F;", "/");
    (status, body)
}

/// The defect: an aliased item found by search was linked by its UUID.
#[test]
fn an_aliased_search_result_links_its_alias_not_the_item_path() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqlinkalias");
        let id = publish(app, &term).await;
        let friendly = format!("/{term}-friendly");
        alias(app, id, &friendly).await;

        let (status, html) = get(app, &search_uri("/search", &term)).await;
        assert_eq!(status, StatusCode::OK, "{html}");

        assert!(
            html.contains(&format!("href=\"{friendly}\"")),
            "the result must link the alias:\n{html}"
        );
        assert!(
            !html.contains(&format!("/item/{id}")),
            "a UUID link is the defect this fixes:\n{html}"
        );
    });
}

/// An unaliased item still gets a usable address: `/item/{id}`, with the
/// request's language prefix.
#[test]
fn an_unaliased_search_result_links_the_item_path_with_the_language_prefix() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqlinkbare");
        let id = publish(app, &term).await;

        let (status, html) = get(app, &search_uri("/search", &term)).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(&format!("href=\"/item/{id}\"")),
            "an unaliased result falls back to /item/{{id}}:\n{html}"
        );

        let (status, html) = get(app, &search_uri("/it/search", &term)).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(&format!("href=\"/it/item/{id}\"")),
            "under /it/, the fallback link must carry the /it prefix:\n{html}"
        );
    });
}

/// Under a language prefix, an aliased result's link carries the prefix too.
#[test]
fn an_aliased_search_result_link_carries_the_language_prefix() {
    run_test(async {
        let app = shared_app().await;
        let term = unique_term("zqlinkitalias");
        let id = publish(app, &term).await;
        let friendly = format!("/{term}-friendly");
        alias(app, id, &friendly).await;

        let (status, html) = get(app, &search_uri("/it/search", &term)).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(&format!("href=\"/it{friendly}\"")),
            "the alias link must carry the /it prefix:\n{html}"
        );
    });
}

/// The search form's own `action` carries the language prefix too (B335).
#[test]
fn the_search_form_action_carries_the_language_prefix() {
    run_test(async {
        let app = shared_app().await;

        let (status, html) = get(app, "/search").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("action=\"/search\""),
            "the default-language form posts to /search:\n{html}"
        );

        let (status, html) = get(app, "/it/search").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("action=\"/it/search\""),
            "under /it/, the form must post to /it/search:\n{html}"
        );
    });
}
