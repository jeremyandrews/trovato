#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B284: `/search` runs one engine per viewer.
//!
//! A viewer who may see exactly what an anonymous visitor sees gets the
//! in browser Pagefind search and no server query; every other viewer gets
//! server results and no Pagefind. These tests pin the choice through the
//! real route. The published bundle's pointer, `pagefind-entry.json`, is a
//! file in the test process's one Pagefind output directory, so every test
//! here takes [`bundle_lock`] and sets the pointer the way it needs.
//!
//! Requires Postgres and Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app, user_holding};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Serializes the tests: they share one output directory and so one pointer.
async fn bundle_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

/// Publish (or withdraw) the bundle's pointer for the lock holder.
fn set_bundle(app: &TestApp, published: bool) {
    let dir = &app.state.runtime().pagefind_output_dir;
    let pointer = dir.join("pagefind-entry.json");
    if published {
        std::fs::create_dir_all(dir).expect("create the output directory");
        std::fs::write(&pointer, "{}").expect("write the pointer");
    } else {
        let _ = std::fs::remove_file(&pointer);
    }
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn unique_term(prefix: &str) -> String {
    let id = Uuid::now_v7().simple().to_string();
    format!("{prefix}{}", &id[id.len() - 12..])
}

async fn item(app: &TestApp, term: &str, author: Uuid, status: i16, stage: Uuid) -> Uuid {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "page".to_string(),
                title: format!("{term} {}", Uuid::now_v7().simple()),
                author_id: author,
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: None,
                stage_id: Some(stage),
                language: Some("en".to_string()),
                log: Some("b284 engine choice test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create")
        .id;
    let items = std::sync::Arc::clone(app.state.items());
    defer_cleanup(move || async move {
        let _ = items.delete(id, &admin()).await;
    });
    id
}

async fn get(app: &TestApp, path: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Search analytics rows for `query`: a server search records one, a
/// Pagefind page records none.
async fn analytics_searches(app: &TestApp, query: &str) -> i64 {
    app.state.search().analytics().flush().await.expect("flush");
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(searches), 0)::bigint FROM search_query_daily WHERE query = $1",
    )
    .bind(query)
    .fetch_one(&app.db)
    .await
    .expect("read the daily aggregate")
}

fn assert_pagefind_mode(html: &str) {
    assert!(html.contains("id=\"scolta-config\""), "Scolta config");
    assert!(html.contains("id=\"scolta-search\""), "Scolta container");
    assert!(html.contains("/static/js/scolta.js"), "scolta.js");
    assert!(html.contains("/static/js/search-init.js"), "search-init.js");
    assert!(!html.contains("search-fallback"), "no server results block");
    assert!(
        html.contains("<noscript><meta http-equiv=\"refresh\""),
        "a noscript refresh to the server engine"
    );
    assert!(html.contains("engine=server"), "the flag in the refresh");
}

fn assert_server_mode(html: &str) {
    assert!(!html.contains("id=\"scolta-config\""), "no Scolta config");
    assert!(
        !html.contains("id=\"scolta-search\""),
        "no Scolta container"
    );
    assert!(!html.contains("scolta.js"), "no scolta.js");
    assert!(!html.contains("search-init.js"), "no search-init.js");
    assert!(html.contains("search-fallback"), "the server results block");
}

#[test]
fn anonymous_with_a_bundle_gets_pagefind_and_no_server_query() {
    run_test(async {
        let _guard = bundle_lock().await;
        let app = shared_app().await;
        set_bundle(app, true);
        let term = unique_term("zqb284anon");
        item(app, &term, Uuid::nil(), 1, LIVE_STAGE_ID).await;

        let (status, html) = get(app, &format!("/search?q={term}"), "").await;
        assert_eq!(status, StatusCode::OK);
        assert_pagefind_mode(&html);
        assert!(
            html.contains(&format!("/search?q={term}&amp;engine=server"))
                || html.contains(&format!("/search?q={term}&engine=server")),
            "the refresh and link carry the query"
        );
        assert!(html.contains("Show results without JavaScript"));
        assert!(
            !html.contains(&format!("{term} ")),
            "no result title is rendered by the server"
        );
        assert_eq!(
            analytics_searches(app, &term).await,
            0,
            "the server ran no search"
        );
        set_bundle(app, false);
    });
}

#[test]
fn a_signed_in_author_gets_server_results_with_their_draft() {
    run_test(async {
        let _guard = bundle_lock().await;
        let app = shared_app().await;
        set_bundle(app, true);
        let term = unique_term("zqb284author");
        let (id, cookies) = user_holding(
            app,
            "b284author",
            &[
                "access content",
                "search content",
                "view own unpublished content",
            ],
        )
        .await;
        item(app, &term, id, 0, LIVE_STAGE_ID).await;

        let (status, html) = get(app, &format!("/search?q={term}"), &cookies).await;
        assert_eq!(status, StatusCode::OK);
        assert_server_mode(&html);
        assert!(
            html.contains(&format!("{term} ")),
            "their draft title is in the results"
        );
        set_bundle(app, false);
    });
}

/// A signed in user with no grants of their own still holds the seeded
/// `authenticated user` role's `view own profile`, which lets them see their
/// own profile item in any status. That is more than the anonymous visitor
/// sees, so they get the server's results; a viewer with no own grant at all
/// is covered by `choose_engine`'s unit tests.
#[test]
fn a_signed_in_user_holding_an_own_grant_gets_server_results() {
    run_test(async {
        let _guard = bundle_lock().await;
        let app = shared_app().await;
        set_bundle(app, true);
        let (_, cookies) = user_holding(app, "b284plain", &[]).await;
        let (status, html) = get(app, "/search?q=anything", &cookies).await;
        assert_eq!(status, StatusCode::OK);
        assert_server_mode(&html);
        set_bundle(app, false);
    });
}

#[test]
fn an_administrator_gets_server_results() {
    run_test(async {
        let _guard = bundle_lock().await;
        let app = shared_app().await;
        set_bundle(app, true);
        let name = common::username("b284admin");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let (status, html) = get(app, "/search?q=anything", &cookies).await;
        assert_eq!(status, StatusCode::OK);
        assert_server_mode(&html);
        set_bundle(app, false);
    });
}

#[test]
fn a_stage_user_on_a_stage_gets_server_results() {
    run_test(async {
        let _guard = bundle_lock().await;
        let app = shared_app().await;
        set_bundle(app, true);
        let stage = common::create_test_stage(app, "b284stage").await;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE stage_id = $1",
                "DELETE FROM stage_config WHERE tag_id = $1",
                "DELETE FROM category_tag WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(stage).execute(&pool).await;
            }
        });
        let (_, cookies) = user_holding(
            app,
            "b284stageuser",
            &["access content", "search content", "use stages"],
        )
        .await;
        let (_, profile) = get(app, "/user/profile", &cookies).await;
        let pos = profile.find("csrf-token").expect("csrf-token meta tag");
        let start = profile[pos..]
            .find("content=\"")
            .map(|p| pos + p + 9)
            .unwrap();
        let end = profile[start..].find('"').map(|p| start + p).unwrap();
        let response = app
            .request_with_cookies(
                Request::post("/admin/stage/switch")
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", common::test_ip_for(&cookies))
                    .header("x-csrf-token", &profile[start..end])
                    .body(Body::from(
                        serde_json::json!({ "stage_id": stage.to_string() }).to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "stage switch");

        let (status, html) = get(app, "/search?q=anything", &cookies).await;
        assert_eq!(status, StatusCode::OK);
        assert_server_mode(&html);
        set_bundle(app, false);
    });
}

#[test]
fn the_engine_flag_forces_server_results_and_pager_keeps_it() {
    run_test(async {
        let _guard = bundle_lock().await;
        let app = shared_app().await;
        set_bundle(app, true);
        let term = unique_term("zqb284flag");
        for _ in 0..3 {
            item(app, &term, Uuid::nil(), 1, LIVE_STAGE_ID).await;
        }
        let (status, html) = get(app, &format!("/search?q={term}&engine=server&limit=2"), "").await;
        assert_eq!(status, StatusCode::OK);
        assert_server_mode(&html);
        assert!(html.contains(&format!("{term} ")), "server results");
        assert!(
            html.contains("engine=server&page=2") || html.contains("engine=server&amp;page=2"),
            "the pager keeps the flag: {html}"
        );
        set_bundle(app, false);
    });
}

#[test]
fn anonymous_with_no_bundle_gets_server_results() {
    run_test(async {
        let _guard = bundle_lock().await;
        let app = shared_app().await;
        set_bundle(app, false);
        let term = unique_term("zqb284nobundle");
        item(app, &term, Uuid::nil(), 1, LIVE_STAGE_ID).await;
        let (status, html) = get(app, &format!("/search?q={term}"), "").await;
        assert_eq!(status, StatusCode::OK);
        assert_server_mode(&html);
        assert!(html.contains(&format!("{term} ")), "the item title");
    });
}

#[test]
fn every_search_page_is_noindex() {
    run_test(async {
        let _guard = bundle_lock().await;
        let app = shared_app().await;
        for published in [true, false] {
            set_bundle(app, published);
            let (_, html) = get(app, "/search?q=anything", "").await;
            assert!(
                html.contains("<meta name=\"robots\" content=\"noindex\">"),
                "published={published}"
            );
        }
        set_bundle(app, false);
    });
}
