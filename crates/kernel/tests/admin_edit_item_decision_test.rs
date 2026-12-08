#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The admin edit form and its save follow the item's own edit decision.
//!
//! Both routes required `edit any content` before the decision was asked, so
//! every narrower grant (`edit {type} content`, `edit own content`,
//! `edit own {type}`) was refused the admin form; the content list sent those
//! editors to the item page's form instead. A user who may neither edit nor
//! view an item is answered 404, one who may view it 403.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::models::{CreateItem, Item};
use uuid::Uuid;

const ADMIN: &str = "access administration pages";

/// A content type unique to the test, removed when it ends.
async fn make_type(app: &TestApp) -> String {
    let name = format!("b502_{}", &Uuid::now_v7().simple().to_string()[20..]);
    app.state
        .content_types()
        .replace(&name, "B502", None, serde_json::json!({ "fields": [] }))
        .await
        .expect("create the type");
    app.cleanup_content_type_on_exit(&name);
    name
}

async fn item_of(app: &TestApp, item_type: &str, author_id: Uuid, status: i16) -> Item {
    let item = Item::create(
        &app.db,
        CreateItem {
            item_type: item_type.to_string(),
            title: format!("b502 {}", Uuid::now_v7().simple()),
            author_id,
            status: Some(status),
            promote: None,
            sticky: None,
            fields: None,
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
        let _ = Item::delete(&pool, id).await;
    });
    item
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4_000_000)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// POST `prefix` (the form's token fields) and a new `title` to the admin save.
async fn save(app: &TestApp, cookies: &str, item: &Item, prefix: &str, title: &str) -> StatusCode {
    let body = format!("{prefix}&title={}", urlencoding::encode(title));
    let response = app
        .request_with_cookies(
            Request::post(format!("/admin/content/{}/edit", item.id))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    response.status()
}

/// The token fields of the item form on `html`.
fn form_pairs(html: &str) -> String {
    let at = html.find(r#"name="_form_build_id""#).expect("a build id");
    let scoped = &html[html[..at].rfind("<form").unwrap()..];
    format!(
        "_token={}&_form_build_id={}",
        urlencoding::encode(&common::input_value_in(scoped, "_token").unwrap()),
        urlencoding::encode(&common::input_value_in(scoped, "_form_build_id").unwrap()),
    )
}

async fn title_of(app: &TestApp, id: Uuid) -> String {
    Item::find_by_id(&app.db, id)
        .await
        .unwrap()
        .expect("item")
        .title
}

/// The user opens the form and saves a new title, which reads back.
async fn opens_and_saves(app: &TestApp, cookies: &str, item: &Item) {
    let (status, html) = get(app, cookies, &format!("/admin/content/{}/edit", item.id)).await;
    assert_eq!(status, StatusCode::OK, "the form opens");
    assert!(html.contains(&item.title));
    let saved = format!("saved {}", Uuid::now_v7().simple());
    let status = save(app, cookies, item, &form_pairs(&html), &saved).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "the save is accepted");
    assert_eq!(title_of(app, item.id).await, saved);
}

/// The form and the save both answer `expected`, and the title is unchanged.
async fn refused(app: &TestApp, cookies: &str, item: &Item, expected: StatusCode) {
    let (status, html) = get(app, cookies, &format!("/admin/content/{}/edit", item.id)).await;
    assert_eq!(status, expected, "the form's answer");
    assert!(!html.contains(&item.title), "the refusal shows no title");
    // A bogus token: the refusal comes before the body is read.
    let status = save(
        app,
        cookies,
        item,
        "_token=x&_form_build_id=x",
        "must not be saved",
    )
    .await;
    assert_eq!(status, expected, "the save's answer");
    assert_eq!(title_of(app, item.id).await, item.title, "nothing saved");
}

#[test]
fn a_per_type_editor_edits_its_type_and_is_refused_another() {
    run_test(async {
        let app = shared_app().await;
        let kind = make_type(app).await;
        let (me, cookies) = common::user_holding(
            app,
            "b502t",
            &[ADMIN, "access content", &format!("edit {kind} content")],
        )
        .await;
        let (other, _) = common::user_holding(app, "b502a", &[]).await;
        let mine = item_of(app, &kind, other, 1).await;
        let page = item_of(app, "page", me, 1).await;
        opens_and_saves(app, &cookies, &mine).await;
        refused(app, &cookies, &page, StatusCode::FORBIDDEN).await;
    });
}

#[test]
fn an_own_content_editor_edits_its_own_item_and_is_refused_anothers() {
    run_test(async {
        let app = shared_app().await;
        let (me, cookies) =
            common::user_holding(app, "b502o", &[ADMIN, "access content", "edit own content"])
                .await;
        let (other, _) = common::user_holding(app, "b502a", &[]).await;
        let mine = item_of(app, "page", me, 1).await;
        let theirs = item_of(app, "page", other, 1).await;
        opens_and_saves(app, &cookies, &mine).await;
        refused(app, &cookies, &theirs, StatusCode::FORBIDDEN).await;
    });
}

#[test]
fn an_own_type_editor_edits_its_own_item_of_the_type() {
    run_test(async {
        let app = shared_app().await;
        let kind = make_type(app).await;
        let (me, cookies) = common::user_holding(
            app,
            "b502y",
            &[ADMIN, "access content", &format!("edit own {kind}")],
        )
        .await;
        let (other, _) = common::user_holding(app, "b502a", &[]).await;
        let mine = item_of(app, &kind, me, 1).await;
        let theirs = item_of(app, &kind, other, 1).await;
        opens_and_saves(app, &cookies, &mine).await;
        refused(app, &cookies, &theirs, StatusCode::FORBIDDEN).await;
    });
}

#[test]
fn without_an_edit_grant_a_viewable_item_is_403_and_an_unseen_one_404() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies) = common::user_holding(app, "b502n", &[ADMIN, "access content"]).await;
        let (other, _) = common::user_holding(app, "b502a", &[]).await;
        let published = item_of(app, "page", other, 1).await;
        let draft = item_of(app, "page", other, 0).await;
        refused(app, &cookies, &published, StatusCode::FORBIDDEN).await;
        refused(app, &cookies, &draft, StatusCode::NOT_FOUND).await;
    });
}

#[test]
fn edit_any_content_still_edits_every_item() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies) =
            common::user_holding(app, "b502e", &["access content", "edit any content"]).await;
        let (other, _) = common::user_holding(app, "b502a", &[]).await;
        let theirs = item_of(app, "page", other, 1).await;
        opens_and_saves(app, &cookies, &theirs).await;
    });
}

#[test]
fn the_content_list_links_editable_rows_to_the_admin_form() {
    run_test(async {
        let app = shared_app().await;
        let kind = make_type(app).await;
        let (me, cookies) = common::user_holding(
            app,
            "b502l",
            &[
                ADMIN,
                "access content",
                "access content overview",
                &format!("edit {kind} content"),
            ],
        )
        .await;
        let mine = item_of(app, &kind, me, 1).await;
        let page = item_of(app, "page", me, 1).await;
        let (status, html) = get(app, &cookies, "/admin/content").await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(&format!("href=\"/admin/content/{}/edit\"", mine.id)));
        assert!(
            html.contains(&page.id.to_string()),
            "the viewable page row is listed"
        );
        assert!(!html.contains(&format!("id=\"act-edit-{}\"", page.id)));
        assert!(!html.contains(&format!("/admin/content/{}/edit", page.id)));
        assert!(!html.contains(&format!("/item/{}/edit", mine.id)));
    });
}
