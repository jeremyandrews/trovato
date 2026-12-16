#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A form post to `/item/{id}/edit` by someone who may not edit the item.
//!
//! The update route re-rendered the edit form, built from the stored item and
//! taking the edit lock, on an expired form or a preview before asking whether
//! the requester may edit, so a stale post disclosed the item's fields and
//! could hold its lock. It now refuses before the form pipeline runs.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::models::{CreateItem, Item};
use uuid::Uuid;

const SECRET: &str = "b503-field-secret";

async fn body_of(response: axum::response::Response) -> String {
    String::from_utf8_lossy(&to_bytes(response.into_body(), 4_000_000).await.unwrap()).to_string()
}

/// An item of the conference type with a field value, deleted when the test ends.
async fn item_of(app: &TestApp, author_id: Uuid, status: i16) -> Item {
    let item = Item::create(
        &app.db,
        CreateItem {
            item_type: "conference".to_string(),
            title: format!("b503 title {}", Uuid::now_v7().simple()),
            author_id,
            status: Some(status),
            promote: None,
            sticky: None,
            fields: Some(serde_json::json!({ "field_url": SECRET })),
            stage_id: None,
            language: None,
            log: None,
        },
    )
    .await
    .expect("create item");
    let pool = app.db.clone();
    let id = item.id;
    common::defer_cleanup(move || async move {
        let _ =
            sqlx::query("DELETE FROM editing_lock WHERE entity_type = 'item' AND entity_id = $1")
                .bind(id.to_string())
                .execute(&pool)
                .await;
        let _ = Item::delete(&pool, id).await;
    });
    item
}

/// The CSRF token of the session in `cookies`.
async fn csrf_of(app: &TestApp, cookies: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get("/user/login")
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let html = body_of(response).await;
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("a csrf meta tag") + marker.len();
    let end = html[start..].find('"').unwrap() + start;
    html[start..end].to_string()
}

/// Post a form to the item's edit address with a stale build id.
async fn post_stale(
    app: &TestApp,
    cookies: &str,
    item: &Item,
    extra: &str,
) -> (StatusCode, String) {
    let token = csrf_of(app, cookies).await;
    let body = format!(
        "_token={}&_form_build_id=stale{extra}",
        urlencoding::encode(&token)
    );
    let response = app
        .request_with_cookies(
            Request::post(format!("/item/{}/edit", item.id))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_of(response).await)
}

fn leaks_nothing(body: &str, item: &Item) {
    assert!(!body.contains(&item.title), "the title is in the response");
    assert!(!body.contains(SECRET), "a field value is in the response");
}

async fn lock_rows(app: &TestApp, item: &Item) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM editing_lock WHERE entity_type = 'item' AND entity_id = $1",
    )
    .bind(item.id.to_string())
    .fetch_one(&app.db)
    .await
    .unwrap()
}

async fn setup(app: &TestApp) -> (Uuid, String, Uuid) {
    app.ensure_plugin_enabled("trovato_content_locking").await;
    common::ensure_plugin_tables(app, "trovato_content_locking");
    app.ensure_conference_type().await;
    let (me, cookies) = common::user_holding(app, "b503u", &["access content"]).await;
    let (author, _) = common::user_holding(app, "b503a", &[]).await;
    (me, cookies, author)
}

#[test]
fn a_stale_post_by_a_user_who_may_view_but_not_edit_is_forbidden() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies, author) = setup(app).await;
        let item = item_of(app, author, 1).await;
        let (status, body) = post_stale(app, &cookies, &item, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        leaks_nothing(&body, &item);
    });
}

#[test]
fn a_stale_post_to_an_unpublished_item_by_a_user_who_may_not_see_it_is_not_found() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies, author) = setup(app).await;
        let item = item_of(app, author, 0).await;
        let (status, body) = post_stale(app, &cookies, &item, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        leaks_nothing(&body, &item);
    });
}

#[test]
fn a_preview_post_by_a_user_who_may_not_edit_is_forbidden_with_no_preview() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies, author) = setup(app).await;
        let item = item_of(app, author, 1).await;
        let (status, body) = post_stale(app, &cookies, &item, "&preview=1").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!body.contains("This is a preview"));
        leaks_nothing(&body, &item);
    });
}

#[test]
fn a_refused_post_takes_no_edit_lock() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies, author) = setup(app).await;
        let item = item_of(app, author, 1).await;
        let (status, _) = post_stale(app, &cookies, &item, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(lock_rows(app, &item).await, 0);
    });
}

#[test]
fn an_editor_with_a_stale_build_id_gets_the_form_back_expired() {
    run_test(async {
        let app = shared_app().await;
        let (_, _, author) = setup(app).await;
        let (_, cookies) =
            common::user_holding(app, "b503e", &["access content", "edit any content"]).await;
        let item = item_of(app, author, 1).await;
        let (status, body) = post_stale(app, &cookies, &item, "").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body.contains("This form has expired"));
    });
}
