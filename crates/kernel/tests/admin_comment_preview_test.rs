#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The comment admin pages show a comment's text with its real punctuation
//! (B398).
//!
//! The moderation list (`/admin/content/comments`) and the delete
//! confirmation (`/admin/content/comments/{id}/delete`) name a comment with
//! no subject by the start of its body, and the list previews the body.
//! Both printed `comment.body | striptags | truncate(...)`. Tera's
//! `striptags` drops the tags but keeps character references, and
//! autoescape then escapes their `&`, so a body holding `Tom &amp; Jerry`
//! read `Tom &amp;amp; Jerry` in the HTML and `Tom &amp; Jerry` on screen.
//! The `plain_text` filter decodes the references before autoescape runs,
//! so the text is escaped exactly once.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CommentStatus, CreateComment, CreateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The stored body: a paragraph with an escaped ampersand, a numeric
/// reference for a right single quotation mark, and an inline tag.
const BODY: &str = "<p>Tom &amp; Jerry&#8217;s <em>test</em></p>";

/// What the HTML must hold: the text escaped once, the quotation mark real.
const EXPECTED: &str = "Tom &amp; Jerry\u{2019}s test";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A fixture item type of its own, removed when the test ends.
async fn item_type(app: &TestApp) -> String {
    app.ensure_plugin_enabled("trovato_comments").await;
    // `item_type.type` is 32 characters at most; the tail of a v7 id is its
    // random part.
    let id = Uuid::now_v7().simple().to_string();
    let machine_name = format!("b398_{}", &id[id.len() - 16..]);
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'B398 Comment Preview', 'Fixture type', true, 'Title', 'core', '{}'::jsonb)",
    )
    .bind(&machine_name)
    .execute(&app.db)
    .await
    .expect("seed item type");
    app.cleanup_content_type_on_exit(&machine_name);
    app.state
        .content_types()
        .replace(
            &machine_name,
            "B398 Comment Preview",
            Some("Fixture type"),
            serde_json::json!({ "fields": [] }),
        )
        .await
        .ok();
    machine_name
}

/// GET `uri` as the signed-in admin and return the page.
async fn page(app: &TestApp, cookies: &str, uri: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {uri}");
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

fn assert_escaped_once(html: &str, what: &str) {
    assert!(
        html.contains(EXPECTED),
        "{what} should show the comment as `{EXPECTED}`, escaped once with a real \u{2019}"
    );
    assert!(
        !html.contains("&amp;amp;"),
        "{what} escaped the comment's `&amp;` twice"
    );
    assert!(
        !html.contains("&amp;#8217;"),
        "{what} kept the comment's `&#8217;` as text and escaped it"
    );
}

/// A comment with no subject is named and previewed by its body's text on
/// the moderation list, and named by it on its delete page.
#[test]
fn a_comment_body_reads_as_text_on_the_admin_pages() {
    run_test(async {
        let app = shared_app().await;
        let item_type = item_type(app).await;

        let name = format!("b398_{}", Uuid::now_v7().simple());
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let admin_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .expect("find the admin");
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            for statement in [
                "DELETE FROM comment WHERE author_id = $1",
                "DELETE FROM user_roles WHERE user_id = $1",
                "DELETE FROM users WHERE id = $1",
            ] {
                let _ = sqlx::query(statement).bind(admin_id).execute(&pool).await;
            }
        });

        let item_id = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.clone(),
                    title: format!("B398 item {}", Uuid::now_v7().simple()),
                    author_id: admin_id,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("B398 comment preview test".to_string()),
                },
                &admin(),
            )
            .await
            .expect("create item")
            .id;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM comment WHERE item_id = $1")
                .bind(item_id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                .bind(format!("/item/{item_id}"))
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(item_id)
                .execute(&pool)
                .await;
        });

        let comment = app
            .state
            .comments()
            .create(
                CreateComment {
                    item_id,
                    parent_id: None,
                    author_id: admin_id,
                    subject: None,
                    body: BODY.to_string(),
                    body_format: None,
                    status: Some(CommentStatus::Published.as_i16()),
                },
                &admin(),
            )
            .await
            .expect("create comment");

        // Filtered by the admin's unique name, so the list holds this comment
        // whatever else the shared database has.
        let list = page(app, &cookies, &format!("/admin/content/comments?q={name}")).await;
        assert!(
            list.contains(&format!("/admin/content/comments/{}/delete", comment.id)),
            "the list shows the comment"
        );
        assert_escaped_once(&list, "the comment list");

        let delete = page(
            app,
            &cookies,
            &format!("/admin/content/comments/{}/delete", comment.id),
        )
        .await;
        assert_escaped_once(&delete, "the delete page");
    });
}

/// The list shows the body's text in both places it uses it, each on its own:
/// the hidden name the row actions are labelled by, and the visible preview.
#[test]
fn the_list_names_and_previews_a_comment_by_its_text() {
    run_test(async {
        let app = shared_app().await;
        let item_type = item_type(app).await;

        let name = format!("b398_{}", Uuid::now_v7().simple());
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let admin_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .expect("find the admin");
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            for statement in [
                "DELETE FROM comment WHERE author_id = $1",
                "DELETE FROM user_roles WHERE user_id = $1",
                "DELETE FROM users WHERE id = $1",
            ] {
                let _ = sqlx::query(statement).bind(admin_id).execute(&pool).await;
            }
        });

        let item_id = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.clone(),
                    title: format!("B398 item {}", Uuid::now_v7().simple()),
                    author_id: admin_id,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("B398 comment preview test".to_string()),
                },
                &admin(),
            )
            .await
            .expect("create item")
            .id;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM comment WHERE item_id = $1")
                .bind(item_id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                .bind(format!("/item/{item_id}"))
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(item_id)
                .execute(&pool)
                .await;
        });

        let comment = app
            .state
            .comments()
            .create(
                CreateComment {
                    item_id,
                    parent_id: None,
                    author_id: admin_id,
                    subject: None,
                    body: BODY.to_string(),
                    body_format: None,
                    status: Some(CommentStatus::Published.as_i16()),
                },
                &admin(),
            )
            .await
            .expect("create comment");

        let list = page(app, &cookies, &format!("/admin/content/comments?q={name}")).await;
        let hidden_name = format!(r#"<span id="row-{}" hidden>{EXPECTED}</span>"#, comment.id);
        assert!(
            list.contains(&hidden_name),
            "the row actions' name should be the comment's text: {hidden_name}"
        );
        let preview = format!(r#"<div class="comment-preview">{EXPECTED}</div>"#);
        assert!(
            list.contains(&preview),
            "the visible preview should be the comment's text: {preview}"
        );
    });
}
