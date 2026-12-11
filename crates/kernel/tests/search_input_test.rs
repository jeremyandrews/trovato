#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What the search page and the search beacon do with their input (B283).
//!
//! The HTML route skipped the length bound and the saturating offset the JSON
//! route had, and the beacon was filed in the page-load rate limit bucket and
//! took posts from any site.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{run_test, shared_app};
use trovato_kernel::search::MAX_QUERY_LENGTH;
use uuid::Uuid;

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn get_search(path: &str) -> (StatusCode, String) {
    let app = shared_app().await;
    let response = app
        .request(
            Request::get(path)
                .header("x-forwarded-for", common::test_ip_for("search_input"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

/// A query one character over the bound is refused with the page, saying so.
#[test]
fn a_too_long_query_answers_400_naming_the_limit() {
    run_test(async {
        let q = "a".repeat(MAX_QUERY_LENGTH + 1);
        let (status, body) = get_search(&format!("/search?q={q}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body.contains(&MAX_QUERY_LENGTH.to_string()) && body.contains("too long"),
            "the page must say the search is too long and name the limit"
        );

        let q = "a".repeat(MAX_QUERY_LENGTH);
        let (status, _) = get_search(&format!("/search?q={q}")).await;
        assert_eq!(status, StatusCode::OK, "a query at the bound is searched");
    });
}

/// Publish a conference item whose title holds `term`, deleted again when the
/// test ends.
async fn publish(term: &str) {
    use trovato_kernel::models::CreateItem;
    use trovato_kernel::models::stage::LIVE_STAGE_ID;
    use trovato_kernel::tap::UserContext;
    let admin = || UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    let app = shared_app().await;
    app.ensure_conference_type().await;
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: format!("Input check {term}"),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({ "field_start_date": "2026-05-01", "field_end_date": "2026-05-02" })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("search input test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create");
    let items = std::sync::Arc::clone(app.state.items());
    common::defer_cleanup(move || async move {
        let _ = items.delete(item.id, &admin()).await;
    });
}

/// A huge page number cannot wrap the offset negative: it answers an empty
/// page, not the first page and not a 500.
#[test]
fn a_huge_page_number_answers_an_empty_page() {
    run_test(async {
        let id = Uuid::now_v7().simple().to_string();
        let term = format!("zqpage{}", &id[id.len() - 12..]);
        publish(&term).await;

        let (status, body) = get_search(&format!("/search?q={term}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("<article class=\"lens lens--search_result"),
            "the item is found on page 1"
        );

        let (status, body) =
            get_search(&format!("/search?q={term}&page=9223372036854775807")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            !body.contains("<article class=\"lens lens--search_result"),
            "a page past the end lists nothing"
        );
    });
}

/// The bound is in bytes, as on the JSON route: a query of two byte characters
/// under it in characters and over it in bytes is refused.
#[test]
fn the_length_bound_counts_bytes() {
    run_test(async {
        let q = "é".repeat(MAX_QUERY_LENGTH / 2 + 1);
        let (status, body) = get_search(&format!("/search?q={q}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("bytes"), "the message states the unit");
    });
}

async fn beacon(headers: &[(&str, &str)]) -> StatusCode {
    let app = shared_app().await;
    let mut request = Request::post("/api/v1/search/log")
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::test_ip_for("search_beacon"));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    app.request(
        request
            .body(Body::from("{\"query\":\"hello\",\"results\":1}"))
            .unwrap(),
    )
    .await
    .status()
}

/// A browser says the post came from another site: refused. Same site, no
/// header at all, and a matching `Origin` are counted.
#[test]
fn the_beacon_refuses_cross_site_posts() {
    run_test(async {
        assert_eq!(
            beacon(&[("sec-fetch-site", "cross-site")]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            beacon(&[("sec-fetch-site", "same-site")]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            beacon(&[("origin", "https://evil.example"), ("host", "site.example")]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            beacon(&[("sec-fetch-site", "same-origin")]).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            beacon(&[("origin", "https://site.example"), ("host", "site.example")]).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(beacon(&[]).await, StatusCode::NO_CONTENT);
    });
}

/// Twenty five beacon posts in a minute leave the same visitor's next search
/// page load allowed: through the rate limit layers as `main.rs` stacks them,
/// the beacon is counted in its own bucket.
#[test]
fn beacon_posts_do_not_use_up_the_search_page_budget() {
    run_test(async {
        let app = common::TestApp::with_rate_limits(|_| {}).await;
        let ip = common::test_ip_for(&Uuid::now_v7().to_string());
        for n in 0..25 {
            let response = app
                .request(
                    Request::post("/api/v1/search/log")
                        .header("content-type", "application/json")
                        .header("x-forwarded-for", &ip)
                        .body(Body::from("{\"query\":\"hello\",\"results\":1}"))
                        .unwrap(),
                )
                .await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT, "beacon {n}");
        }
        let response = app
            .request(
                Request::get("/search?q=hello")
                    .header("x-forwarded-for", &ip)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_ne!(
            response.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "the page load must not be refused after 25 beacon posts"
        );
    });
}
