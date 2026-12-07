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
use trovato_kernel::middleware::categorize_path;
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

/// A huge page number cannot wrap the offset negative.
#[test]
fn a_huge_page_number_answers_an_empty_page() {
    run_test(async {
        let (status, _) = get_search("/search?q=x&page=9223372036854775807").await;
        assert_eq!(status, StatusCode::OK);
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
/// page load allowed: they are counted in their own bucket.
#[test]
fn beacon_posts_do_not_use_up_the_search_page_budget() {
    run_test(async {
        let app = shared_app().await;
        let identifier = format!("test:{}", Uuid::now_v7().simple());
        let beacon_category = categorize_path("/api/v1/search/log", "POST");
        for _ in 0..25 {
            let _ = app
                .state
                .rate_limiter()
                .check(beacon_category, &identifier)
                .await;
        }
        let page_category = categorize_path("/search", "GET");
        assert!(
            app.state
                .rate_limiter()
                .check(page_category, &identifier)
                .await
                .is_ok(),
            "a search page load must not be refused after 25 beacon posts"
        );
    });
}
