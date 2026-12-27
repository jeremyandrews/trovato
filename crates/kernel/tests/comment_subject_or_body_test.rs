#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A comment needs a subject or a body, not always a body (B348).
//!
//! Older sites (Drupal 4 and 5) stored comments with a subject and no body,
//! and every path refused them: import with "body is required", the comment
//! forms and the JSON API with "Comment body cannot be empty". One rule
//! (`models::comment::require_subject_or_body`) now decides for all of them.
//! This covers each path twice: a subject alone is taken, and neither subject
//! nor body is still refused. A subject only comment renders its subject and
//! no empty body wrapper.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, run_test, shared_app};
use serde_json::json;
use trovato_kernel::import::{ImportFailed, ImportReport, import};
use trovato_kernel::models::CreateComment;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const ITEM_TYPE: &str = "comment_subject_or_body_test";
const TYPE_SEED_LOCK: i64 = 0x_B348_0000_0001;
/// 2015-01-01 (UTC).
const Y2015: i64 = 1_420_070_400;
/// 2016-01-01 (UTC).
const Y2016: i64 = 1_451_606_400;
/// What every path says to a comment with neither subject nor body.
/// The message of the comment type's `at_least_one` rule.
const REFUSAL: &str = "Enter at least one of Subject or Comment.";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn ensure_item_type(app: &TestApp) {
    app.ensure_plugin_enabled("trovato_comments").await;

    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Comment Subject Or Body Test', 'Fixture type', true, 'Title', 'core', '{}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .execute(&mut *tx)
    .await
    .expect("seed item type");
    tx.commit().await.expect("commit type seed");

    app.state
        .content_types()
        .replace(
            ITEM_TYPE,
            "Comment Subject Or Body Test",
            Some("Fixture type"),
            json!({ "fields": [] }),
        )
        .await
        .ok();
}

/// Delete `item`, its comments and its revisions when the test ends.
fn forget_item(app: &TestApp, item: Uuid) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query(common::comments::REMOVE_ON)
            .bind(item)
            .execute(&pool)
            .await;
        let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
            .bind(item)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
            .bind(item)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item)
            .execute(&pool)
            .await;
    });
}

async fn create_item(app: &TestApp, title: &str) -> Uuid {
    let id = app
        .state
        .items()
        .create(
            trovato_kernel::models::CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("comment subject or body test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    forget_item(app, id);
    id
}

/// A signed in member who may post comments without review and edit their
/// own, so what this file asserts is not at the mercy of
/// `comment_default_status`, a setting every test binary shares.
async fn member(app: &TestApp) -> (String, Uuid) {
    let name = common::username("b348");
    let cookies = app
        .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let user_id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user_id)
            .execute(&pool)
            .await;
    });

    common::grant_via_role(
        app,
        user_id,
        &[
            "post comments",
            "access content",
            "skip comment approval",
            "edit own comments",
        ],
    )
    .await;
    (cookies, user_id)
}

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn page(app: &TestApp, cookies: &str, uri: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {uri}");
    text_of(response).await
}

/// The rendered `<article>` of comment `id` on `html`.
fn article_of(html: &str, id: Uuid) -> &str {
    let start = html
        .find(&format!("id=\"comment-{id}\""))
        .unwrap_or_else(|| panic!("comment {id} must be on the page:\n{html}"));
    let end = html[start..]
        .find("</article>")
        .map_or(html.len(), |at| start + at);
    &html[start..end]
}

/// A subject only comment shows its subject and no body wrapper at all.
fn assert_subject_only(html: &str, id: Uuid, subject: &str) {
    let article = article_of(html, id);
    assert!(
        article.contains(&format!(
            "<span class=\"comment__subject\">{subject}</span>"
        )),
        "the subject must render: {article}"
    );
    assert!(
        !article.contains("comment__body"),
        "a comment with no body must render no empty body wrapper: {article}"
    );
    assert!(!article.contains("undefined"), "{article}");
}

async fn csrf(app: &TestApp, cookies: &str) -> (String, String) {
    let response = app
        .request_with_cookies(Request::get("/").body(Body::empty()).unwrap(), cookies)
        .await;
    let fresh = extract_cookies(&response);
    let cookies = if fresh.is_empty() {
        cookies.to_string()
    } else {
        fresh
    };
    let html = text_of(response).await;
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("csrf meta tag") + marker.len();
    (
        cookies,
        html[start..].split('"').next().unwrap().to_string(),
    )
}

async fn send_json(
    app: &TestApp,
    cookies: &str,
    request: axum::http::request::Builder,
    payload: serde_json::Value,
) -> (StatusCode, String) {
    let (cookies, token) = csrf(app, cookies).await;
    let response = app
        .request_with_cookies(
            request
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-CSRF-Token", token)
                .body(Body::from(payload.to_string()))
                .unwrap(),
            &cookies,
        )
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

async fn post_form(app: &TestApp, cookies: &str, uri: &str, body: String) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

async fn comments_on(app: &TestApp, item: Uuid) -> Vec<(Uuid, Option<String>, String)> {
    sqlx::query_as("SELECT id, subject, body FROM comment WHERE item_id = $1 ORDER BY created")
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

async fn stored(app: &TestApp, id: Uuid) -> (Option<String>, String) {
    sqlx::query_as("SELECT subject, body FROM comment WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// A comment by `author` on `item`, stored directly.
async fn comment(
    app: &TestApp,
    item: Uuid,
    author: Uuid,
    subject: Option<&str>,
    body: &str,
) -> Uuid {
    app.state
        .comments()
        .create(
            CreateComment {
                item_id: item,
                parent_id: None,
                author_id: author,
                subject: subject.map(str::to_string),
                body: body.to_string(),
                body_format: Some("filtered_html".to_string()),
                status: Some(1),
            },
            &admin(),
        )
        .await
        .expect("create comment")
        .id
}

async fn run_import(app: &TestApp, lines: &[serde_json::Value]) -> anyhow::Result<ImportReport> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    import(&app.state, text.as_bytes(), false).await
}

fn import_lines(item: Uuid, author: Uuid, comment: serde_json::Value) -> Vec<serde_json::Value> {
    vec![
        json!({
            "type": "item", "id": item, "item_type": "page", "title": "B348 imported",
            "author_id": author, "created": Y2015, "changed": Y2015,
            "fields": {"body": {"value": "<p>B348 imported</p>", "format": "filtered_html"}}
        }),
        comment,
    ]
}

/// Import: a record with a subject and an empty body imports, renders with
/// its subject and no empty body, and a rerun changes nothing. One with the
/// body key left out entirely is the same.
#[test]
fn an_imported_comment_with_only_a_subject_is_kept() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let (_, writer) = member(app).await;
        let item = Uuid::now_v7();
        forget_item(app, item);
        let (empty, absent) = (Uuid::now_v7(), Uuid::now_v7());
        let mut lines = import_lines(
            item,
            writer,
            json!({
                "type": "comment", "id": empty, "item_id": item, "author_id": writer,
                "subject": "B348 a subject alone", "body": "",
                "created": Y2015, "changed": Y2015
            }),
        );
        lines.push(json!({
            "type": "comment", "id": absent, "item_id": item, "author_id": writer,
            "subject": "B348 no body key", "created": Y2016, "changed": Y2016
        }));

        let report = run_import(app, &lines).await.expect("imports");
        assert_eq!(report.of("comment").created, 2, "{:?}", report.counts);
        assert_eq!(
            stored(app, empty).await,
            (Some("B348 a subject alone".to_string()), String::new())
        );
        assert_eq!(
            stored(app, absent).await,
            (Some("B348 no body key".to_string()), String::new()),
            "an absent body is stored as the empty string"
        );

        let html = page(app, "", &format!("/item/{item}")).await;
        assert_subject_only(&html, empty, "B348 a subject alone");
        assert_subject_only(&html, absent, "B348 no body key");

        let again = run_import(app, &lines).await.expect("rerun");
        assert_eq!(again.changes(), 0, "{:?}", again.counts);
        assert_eq!(again.of("comment").unchanged, 2);
    });
}

/// Import: a record with neither subject nor body is refused, and nothing of
/// the file is written.
#[test]
fn an_imported_comment_with_neither_subject_nor_body_is_refused() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let (_, writer) = member(app).await;
        let item = Uuid::now_v7();
        forget_item(app, item);
        let lines = import_lines(
            item,
            writer,
            json!({
                "type": "comment", "id": Uuid::now_v7(), "item_id": item, "author_id": writer,
                "subject": "   ", "body": " \n ", "created": Y2015, "changed": Y2015
            }),
        );

        let error = run_import(app, &lines).await.expect_err("refused");
        let failed = error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert_eq!(failed.line, 2, "{failed}");
        assert!(failed.message.contains(REFUSAL), "{failed}");
        let written: Option<i32> = sqlx::query_scalar("SELECT 1 FROM item WHERE id = $1")
            .bind(item)
            .fetch_optional(&app.db)
            .await
            .unwrap();
        assert_eq!(written, None, "nothing was imported");
    });
}

/// JSON API create: a subject alone is posted and rendered; neither is a 422.
#[test]
fn the_json_api_posts_a_comment_with_only_a_subject() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let (cookies, _) = member(app).await;
        let item = create_item(app, "B348 JSON create").await;
        let uri = format!("/api/v1/item/{item}/comments");

        let (status, body) = send_json(
            app,
            &cookies,
            Request::post(&uri),
            json!({ "subject": "B348 JSON subject", "body": "" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let created: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(created["subject"], "B348 JSON subject", "{created}");
        assert_eq!(created["body"], "", "{created}");
        assert_eq!(created["body_html"], "", "{created}");
        let id: Uuid = created["id"].as_str().unwrap().parse().unwrap();

        // No body key at all is the same.
        let (status, body) = send_json(
            app,
            &cookies,
            Request::post(&uri),
            json!({ "subject": "B348 JSON no body key" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let html = page(app, &cookies, &format!("/item/{item}")).await;
        assert_subject_only(&html, id, "B348 JSON subject");

        for payload in [
            json!({ "body": "" }),
            json!({ "subject": "  ", "body": "  " }),
            json!({}),
        ] {
            let (status, body) =
                send_json(app, &cookies, Request::post(&uri), payload.clone()).await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{payload}: {body}"
            );
            assert!(
                body.contains(REFUSAL) && body.contains(r#""at_least_one""#),
                "{payload}: the refusal must say why: {body}"
            );
        }
        assert_eq!(
            comments_on(app, item).await.len(),
            2,
            "the refused posts wrote nothing"
        );
    });
}

/// JSON API edit: clearing the body of a comment with a subject is allowed;
/// clearing both, or the body of a comment with no subject, is a 422.
#[test]
fn the_json_api_edits_a_comment_down_to_its_subject() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let (cookies, me) = member(app).await;
        let item = create_item(app, "B348 JSON edit").await;
        let titled = comment(app, item, me, Some("B348 kept subject"), "<p>Some text</p>").await;
        let untitled = comment(app, item, me, None, "<p>Only text</p>").await;

        let (status, body) = send_json(
            app,
            &cookies,
            Request::put(format!("/api/v1/comment/{titled}")),
            json!({ "body": "" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            stored(app, titled).await,
            (Some("B348 kept subject".to_string()), String::new())
        );
        let html = page(app, &cookies, &format!("/item/{item}")).await;
        assert_subject_only(&html, titled, "B348 kept subject");

        for (id, payload) in [
            (titled, json!({ "subject": "" })),
            (titled, json!({ "subject": " ", "body": " " })),
            (untitled, json!({ "body": "" })),
        ] {
            let (status, body) = send_json(
                app,
                &cookies,
                Request::put(format!("/api/v1/comment/{id}")),
                payload.clone(),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{payload}: {body}"
            );
            assert!(
                body.contains(REFUSAL) && body.contains(r#""at_least_one""#),
                "{payload}: the refusal must say why: {body}"
            );
        }
        assert_eq!(
            stored(app, titled).await,
            (Some("B348 kept subject".to_string()), String::new()),
            "a refused edit changes nothing"
        );
        assert_eq!(
            stored(app, untitled).await,
            (None, "<p>Only text</p>".to_string())
        );
    });
}

/// The comment form: a subject alone is posted; neither is shown the form
/// again with the reason, and nothing is written.
#[test]
fn the_comment_form_posts_a_comment_with_only_a_subject() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let (cookies, _) = member(app).await;
        let item = create_item(app, "B348 form create").await;
        let uri = format!("/api/v1/item/{item}/comments");

        let html = page(app, &cookies, &format!("/item/{item}")).await;
        let (status, body) = post_form(
            app,
            &cookies,
            &uri,
            format!(
                "subject=B348+form+subject&body=&parent_id=&{}",
                common::form_fields(&html, "comment_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let posted = comments_on(app, item).await;
        assert_eq!(posted.len(), 1, "{posted:?}");
        let (id, subject, stored_body) = posted[0].clone();
        assert_eq!(subject.as_deref(), Some("B348 form subject"));
        assert_eq!(stored_body, "");
        let html = page(app, &cookies, &format!("/item/{item}")).await;
        assert_subject_only(&html, id, "B348 form subject");

        let (status, body) = post_form(
            app,
            &cookies,
            &uri,
            format!(
                "subject=+&body=+&parent_id=&{}",
                common::form_fields(&html, "comment_form")
            ),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "the form comes back: {body}"
        );
        assert!(body.contains(REFUSAL), "the form must say why: {body}");
        assert_eq!(comments_on(app, item).await.len(), 1, "nothing written");
    });
}

/// The edit form: a comment edited down to its subject is saved; one edited
/// down to nothing is shown the form again with the reason.
#[test]
fn the_edit_form_saves_a_comment_with_only_a_subject() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let (cookies, me) = member(app).await;
        let item = create_item(app, "B348 form edit").await;
        let id = comment(app, item, me, None, "<p>Before</p>").await;
        let uri = format!("/comment/{id}/edit");

        let form = page(app, &cookies, &uri).await;
        let (status, body) = post_form(
            app,
            &cookies,
            &uri,
            format!(
                "subject=B348+edited+subject&body=&{}",
                common::form_fields(&form, "comment_edit")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            stored(app, id).await,
            (Some("B348 edited subject".to_string()), String::new())
        );
        let html = page(app, &cookies, &format!("/item/{item}")).await;
        assert_subject_only(&html, id, "B348 edited subject");
        // The reply page, which shows the comment replied to on its own.
        let single = page(app, &cookies, &format!("/comment/reply/{item}/{id}")).await;
        assert_subject_only(&single, id, "B348 edited subject");

        let form = page(app, &cookies, &uri).await;
        let (status, body) = post_form(
            app,
            &cookies,
            &uri,
            format!(
                "subject=&body=+&{}",
                common::form_fields(&form, "comment_edit")
            ),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "the form comes back: {body}"
        );
        assert!(body.contains(REFUSAL), "the form must say why: {body}");
        assert_eq!(
            stored(app, id).await,
            (Some("B348 edited subject".to_string()), String::new()),
            "a refused edit changes nothing"
        );
    });
}

/// A file the writer may not view is refused on the edit form, with what they
/// typed, and is no server error.
#[test]
fn the_edit_form_says_that_a_file_may_not_be_attached() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let (_, owner) = member(app).await;
        let (cookies, me) = member(app).await;
        let item = create_item(app, "BG11p9 file on a form").await;
        let id = comment(app, item, me, None, "<p>Before</p>").await;
        let file = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
             created, changed) VALUES ($1, $2, 'a.png', $3, 'image/png', 1, 1, 1, 1)",
        )
        .bind(file)
        .bind(owner)
        .bind(format!("local://bg11p9/{file}.png"))
        .execute(&app.db)
        .await
        .expect("insert the file");
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM file_managed WHERE id = $1")
                .bind(file)
                .execute(&pool)
                .await;
        });

        let uri = format!("/comment/{id}/edit");
        let form = page(app, &cookies, &uri).await;
        let (status, body) = post_form(
            app,
            &cookies,
            &uri,
            format!(
                "subject=&body=Mine+%3Cimg+src%3D%22%2Ffiles%2Fbg11p9%2F{file}.png%22%3E&{}",
                common::form_fields(&form, "comment_edit")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body.contains("you may not attach a file"), "{body}");
        assert!(body.contains("Mine"), "what was typed is kept");
        assert_eq!(stored(app, id).await.1, "<p>Before</p>");
    });
}

/// The moderation edit form: a comment edited down to its subject is saved,
/// and the moderation list shows its subject with no empty preview; one
/// edited down to nothing is shown the form again with the reason.
#[test]
fn the_moderation_form_saves_a_comment_with_only_a_subject() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let (_, me) = member(app).await;
        let name = common::username("b348_mod");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let admin_id = common::user_id_of(app, &name).await;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(admin_id)
                .execute(&pool)
                .await;
        });
        let item = create_item(app, "B348 moderation edit").await;
        let id = comment(app, item, me, None, "<p>Moderated</p>").await;
        let uri = format!("/admin/content/comments/{id}/edit");
        let subject = format!("B348 moderated {}", Uuid::now_v7().simple());

        let form = page(app, &cookies, &uri).await;
        let (status, body) = post_form(
            app,
            &cookies,
            &uri,
            format!(
                "subject={}&body=&status=1&{}",
                urlencoding::encode(&subject),
                common::form_fields(&form, "comment_edit_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            stored(app, id).await,
            (Some(subject.clone()), String::new())
        );

        let list = page(
            app,
            &cookies,
            &format!(
                "/admin/content/comments?q={}",
                urlencoding::encode(&subject)
            ),
        )
        .await;
        let start = list
            .find(&format!("id=\"row-{id}\""))
            .unwrap_or_else(|| panic!("the comment must be listed:\n{list}"));
        let row = &list[start..start + list[start..].find("</th>").unwrap()];
        assert!(row.contains(&subject), "{row}");
        assert!(
            !row.contains("class=\"comment-preview\""),
            "a comment with no body must show no empty preview: {row}"
        );

        let form = page(app, &cookies, &uri).await;
        let (status, body) = post_form(
            app,
            &cookies,
            &uri,
            format!(
                "subject=+&body=+&status=1&{}",
                common::form_fields(&form, "comment_edit_form")
            ),
        )
        .await;
        assert_ne!(status, StatusCode::SEE_OTHER, "{body}");
        assert!(body.contains(REFUSAL), "the form must say why: {body}");
        assert_eq!(
            stored(app, id).await,
            (Some(subject), String::new()),
            "a refused edit changes nothing"
        );
    });
}

/// The rule holds where the comment is written, against the row as it is at
/// that moment. An edit that clears only the subject was checked against a
/// comment that still had a body; if another edit has cleared the body since,
/// the model refuses the write instead of storing neither, and leaves the
/// row as it was. A status change alone is not asked.
#[test]
fn an_update_that_would_leave_neither_is_refused_where_it_is_written() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let (_, me) = member(app).await;
        let item = create_item(app, "B348 stale edit").await;
        // The state another, already saved, edit left: a subject and no body.
        let id = comment(app, item, me, Some("B348 only the subject"), "").await;

        let error = app
            .state
            .comments()
            .update(
                id,
                trovato_kernel::models::UpdateComment {
                    subject: Some(None),
                    ..Default::default()
                },
                &admin(),
            )
            .await
            .expect_err("an update leaving neither is refused");
        let refused = error
            .downcast_ref::<trovato_kernel::content::InvalidFieldValues>()
            .unwrap_or_else(|| panic!("{error:#}"));
        assert_eq!(refused.0[0].code, "at_least_one", "{error:#}");
        assert_eq!(refused.0[0].message, REFUSAL);
        assert_eq!(
            stored(app, id).await,
            (Some("B348 only the subject".to_string()), String::new()),
            "nothing is written"
        );

        let unpublished = app
            .state
            .comments()
            .update(
                id,
                trovato_kernel::models::UpdateComment {
                    status: Some(0),
                    ..Default::default()
                },
                &admin(),
            )
            .await
            .expect("a status change alone is not asked")
            .expect("the comment");
        assert_eq!(unpublished.status, 0);
    });
}
