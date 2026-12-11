#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Comment moderation: the review queue, the spam status, and who skips them.
//!
//! Before this, comment status was two-valued and `create_comment` hardcoded
//! `status: Some(1)`, so every comment published the moment it was posted and
//! there was no way to hold one. The `skip comment approval` permission
//! `trovato_comments` declares was read by nothing.
//!
//! The notification rule (mail on becoming visible, not on being created) is
//! unit-tested in `routes::comment`, where the decision is a pure function.
//! What is pinned here is the storage and visibility behaviour, which needs a
//! database.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, extract_cookies, run_test, shared_app};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CommentStatus, CreateItem, SiteConfig};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Advisory-lock key guarding this file's item-type seeding.
const TYPE_SEED_LOCK: i64 = 0x_F404_0000_0001;

const ITEM_TYPE: &str = "comment_moderation_test";

/// `comment_default_status` is one row of site-wide configuration and every test
/// here reads or writes it, so one lock covers the file.
static DEFAULT_STATUS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn ensure_item_type(app: &TestApp) {
    // The comment routes are behind the `trovato_comments` gate, so on a database
    // where the plugin was never enabled every request here is a 404. This passed
    // locally, and in CI only because another file in the same shard had enabled
    // the plugin first — a shard reshuffle is all it took to break it.
    app.ensure_plugin_enabled("trovato_comments").await;

    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");

    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Comment Moderation Test', 'Fixture type', true, 'Title', 'core', '{}'::jsonb) \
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
            "Comment Moderation Test",
            Some("Fixture type"),
            serde_json::json!({ "fields": [] }),
        )
        .await
        .ok();
}

/// Create a published item owned by `author`, so a comment on it has a content
/// author that is not the commenter.
async fn create_item(app: &TestApp, author: Uuid) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: format!("Moderation Fixture {}", Uuid::now_v7().simple()),
                author_id: author,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("comment moderation test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id
}

/// Create a logged-in commenter holding `permissions`, and return its cookies
/// and user id.
async fn commenter_with(app: &TestApp, permissions: &[&str]) -> (String, Uuid) {
    let name = format!("moderation_{}", Uuid::now_v7().simple());
    let cookies = app
        .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;

    let user_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .expect("find test user");

    let role_name = format!("moderation_role_{}", Uuid::now_v7().simple());
    let role_id = common::create_test_role(app, &role_name).await;

    for permission in permissions {
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(role_id)
        .bind(permission)
        .execute(&app.db)
        .await
        .expect("grant permission");
    }

    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(user_id)
        .bind(role_id)
        .execute(&app.db)
        .await
        .expect("assign role");
    app.state.permissions().invalidate_all();

    (cookies, user_id)
}

async fn set_default_status(app: &TestApp, value: Option<&str>) {
    match value {
        Some(v) => SiteConfig::set(
            &app.db,
            "comment_default_status",
            serde_json::Value::String(v.to_string()),
        )
        .await
        .expect("set default status"),
        None => {
            sqlx::query("DELETE FROM site_config WHERE key = 'comment_default_status'")
                .execute(&app.db)
                .await
                .map(|_| ())
                .expect("clear default status");
        }
    }
}

async fn body_json(response: axum::response::Response) -> serde_json::Value {
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).expect("json body")
}

/// Fetch a CSRF token for the API, carrying the session cookies forward.
async fn csrf(app: &TestApp, cookies: &str) -> (String, String) {
    let response = app
        .request_with_cookies(Request::get("/").body(Body::empty()).unwrap(), cookies)
        .await;
    let new_cookies = extract_cookies(&response);
    let cookies = if new_cookies.is_empty() {
        cookies.to_string()
    } else {
        new_cookies
    };

    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    let html = String::from_utf8_lossy(&bytes).into_owned();
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("csrf meta tag") + marker.len();
    let token = html[start..]
        .split('"')
        .next()
        .expect("csrf token value")
        .to_string();

    (cookies, token)
}

/// Post a comment as `cookies`, returning the JSON response.
async fn post_comment(app: &TestApp, cookies: &str, item_id: Uuid) -> serde_json::Value {
    let (cookies, token) = csrf(app, cookies).await;

    let response = app
        .request_with_cookies(
            Request::post(format!("/api/v1/item/{item_id}/comments"))
                .header("content-type", "application/json")
                .header("X-CSRF-Token", &token)
                .body(Body::from(
                    serde_json::json!({"body": "A comment awaiting judgement"}).to_string(),
                ))
                .unwrap(),
            &cookies,
        )
        .await;

    assert_eq!(response.status(), StatusCode::OK, "posting a comment");
    body_json(response).await
}

/// How many comments the public listing shows for an item.
async fn public_comment_count(app: &TestApp, item_id: Uuid) -> i64 {
    let response = app
        .request(
            Request::get(format!("/api/v1/item/{item_id}/comments"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    body_json(response).await["total"].as_i64().unwrap_or(-1)
}

/// With the queue on, a comment is stored pending and is not published.
#[test]
fn a_new_comment_is_held_when_the_site_holds_comments() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(DEFAULT_STATUS.lock().await);
        ensure_item_type(app).await;
        set_default_status(app, Some("pending")).await;

        let (cookies, user_id) = commenter_with(app, &["post comments", "access content"]).await;
        let item_id = create_item(app, Uuid::nil()).await;
        assert_ne!(user_id, Uuid::nil(), "commenter is not the content author");

        let created = post_comment(app, &cookies, item_id).await;

        assert_eq!(
            created["status"].as_i64(),
            Some(i64::from(CommentStatus::Pending.as_i16())),
            "a held comment is stored pending, got {created}"
        );
        assert_eq!(
            public_comment_count(app, item_id).await,
            0,
            "a pending comment must not appear in the public listing"
        );

        set_default_status(app, None).await;
    });
}

/// `skip comment approval` is finally read: a commenter holding it bypasses the
/// queue even when the site holds comments.
#[test]
fn skip_comment_approval_bypasses_the_queue() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(DEFAULT_STATUS.lock().await);
        ensure_item_type(app).await;
        set_default_status(app, Some("pending")).await;

        let (cookies, _) = commenter_with(
            app,
            &["post comments", "access content", "skip comment approval"],
        )
        .await;
        let item_id = create_item(app, Uuid::nil()).await;

        let created = post_comment(app, &cookies, item_id).await;

        assert_eq!(
            created["status"].as_i64(),
            Some(i64::from(CommentStatus::Published.as_i16())),
            "the permission must skip the hold, got {created}"
        );
        assert_eq!(
            public_comment_count(app, item_id).await,
            1,
            "a bypassed comment is visible immediately"
        );

        set_default_status(app, None).await;
    });
}

/// Unset means publish immediately, which is what every comment did before the
/// setting existed. Upgrading a site must not silently start holding comments.
#[test]
fn an_unset_default_publishes_immediately() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(DEFAULT_STATUS.lock().await);
        ensure_item_type(app).await;
        set_default_status(app, None).await;

        let (cookies, _) = commenter_with(app, &["post comments", "access content"]).await;
        let item_id = create_item(app, Uuid::nil()).await;

        let created = post_comment(app, &cookies, item_id).await;

        assert_eq!(
            created["status"].as_i64(),
            Some(i64::from(CommentStatus::Published.as_i16())),
            "got {created}"
        );
        assert_eq!(public_comment_count(app, item_id).await, 1);
    });
}

/// A setting that is present but unrecognised holds comments rather than
/// publishing them: a comment wrongly held sits in a queue, while a comment
/// wrongly published is already on the site.
#[test]
fn an_unrecognised_default_fails_closed_into_the_queue() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(DEFAULT_STATUS.lock().await);
        ensure_item_type(app).await;
        set_default_status(app, Some("publsihed")).await;

        let (cookies, _) = commenter_with(app, &["post comments", "access content"]).await;
        let item_id = create_item(app, Uuid::nil()).await;

        let created = post_comment(app, &cookies, item_id).await;

        assert_eq!(
            created["status"].as_i64(),
            Some(i64::from(CommentStatus::Pending.as_i16())),
            "a typo must not publish, got {created}"
        );

        set_default_status(app, None).await;
    });
}

/// Approving a held comment publishes it and makes it visible.
#[test]
fn approving_a_held_comment_publishes_it() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(DEFAULT_STATUS.lock().await);
        ensure_item_type(app).await;
        set_default_status(app, Some("pending")).await;

        let (cookies, _) = commenter_with(app, &["post comments", "access content"]).await;
        let item_id = create_item(app, Uuid::nil()).await;
        let created = post_comment(app, &cookies, item_id).await;
        let comment_id: Uuid = created["id"].as_str().unwrap().parse().unwrap();

        // The moderation action, through the service the admin route uses.
        let updated = app
            .state
            .comments()
            .update(
                comment_id,
                trovato_kernel::models::UpdateComment {
                    body: None,
                    body_format: None,
                    status: Some(CommentStatus::Published.as_i16()),
                    subject: None,
                },
                &admin(),
            )
            .await
            .expect("approve comment")
            .expect("comment exists");

        assert_eq!(updated.status, CommentStatus::Published.as_i16());
        assert_eq!(
            public_comment_count(app, item_id).await,
            1,
            "an approved comment becomes visible"
        );

        set_default_status(app, None).await;
    });
}

/// Spam is kept, not deleted, and is not visible — so a false positive can be
/// recovered and a classifier has something to learn from.
#[test]
fn a_comment_marked_spam_is_retained_and_invisible() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(DEFAULT_STATUS.lock().await);
        ensure_item_type(app).await;
        set_default_status(app, None).await;

        let (cookies, _) = commenter_with(app, &["post comments", "access content"]).await;
        let item_id = create_item(app, Uuid::nil()).await;
        let created = post_comment(app, &cookies, item_id).await;
        let comment_id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(public_comment_count(app, item_id).await, 1);

        app.state
            .comments()
            .update(
                comment_id,
                trovato_kernel::models::UpdateComment {
                    body: None,
                    body_format: None,
                    status: Some(CommentStatus::Spam.as_i16()),
                    subject: None,
                },
                &admin(),
            )
            .await
            .expect("mark spam");

        assert_eq!(
            public_comment_count(app, item_id).await,
            0,
            "spam must not be visible"
        );

        let still_there = app
            .state
            .comments()
            .load(comment_id)
            .await
            .expect("load")
            .expect("spam is retained, not deleted");
        assert_eq!(still_there.status, CommentStatus::Spam.as_i16());
    });
}

/// The moderation queue is reachable by status, which is what the admin filter
/// uses.
#[test]
fn pending_comments_are_listable_by_status() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(DEFAULT_STATUS.lock().await);
        ensure_item_type(app).await;
        set_default_status(app, Some("pending")).await;

        let (cookies, _) = commenter_with(app, &["post comments", "access content"]).await;
        let item_id = create_item(app, Uuid::nil()).await;
        let created = post_comment(app, &cookies, item_id).await;
        let comment_id: Uuid = created["id"].as_str().unwrap().parse().unwrap();

        let pending = app
            .state
            .comments()
            .list_by_status(CommentStatus::Pending.as_i16(), 100, 0)
            .await
            .expect("list pending");

        assert!(
            pending.iter().any(|c| c.id == comment_id),
            "the held comment must be in the pending queue"
        );

        set_default_status(app, None).await;
    });
}

// =============================================================================
// Problem 6 — a held comment was readable by id.
//
// The listing endpoint filters on status, so a pending, unpublished or spam
// comment never appears in it. `GET /api/v1/comment/{id}` checked the parent item
// and then returned the comment whatever its status, so anyone who could see the
// item could read every held comment on it one id at a time. The two endpoints
// now agree, with the three exceptions that already exist elsewhere: the
// comment's author, an administrator, and a holder of `administer comments`.
// =============================================================================

#[test]
fn a_held_comment_is_not_readable_by_id() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(DEFAULT_STATUS.lock().await);
        ensure_item_type(app).await;
        set_default_status(app, Some("pending")).await;

        let (author_cookies, _) = commenter_with(app, &["post comments", "access content"]).await;
        let item_id = create_item(app, Uuid::nil()).await;
        let created = post_comment(app, &author_cookies, item_id).await;
        assert_eq!(
            created["status"].as_i64(),
            Some(i64::from(CommentStatus::Pending.as_i16())),
            "the fixture must produce a held comment, got {created}"
        );
        let comment_id = created["id"].as_str().expect("comment id").to_string();

        // Another reader, who can see the item perfectly well.
        let (reader_cookies, _) = commenter_with(app, &["access content"]).await;
        let response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/comment/{comment_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &reader_cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "a held comment must not be readable by a bystander"
        );

        // The item itself is still readable, so the 404 above is about the
        // comment and not about the parent.
        let response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/item/{item_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &reader_cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the parent item is visible; only the held comment is not"
        );

        // Its own author may still read it back — that is how they see what they
        // posted while it waits.
        let response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/comment/{comment_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &author_cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the comment's own author must still read their held comment"
        );

        // And a moderator, who has to read it to judge it.
        let (moderator_cookies, _) =
            commenter_with(app, &["access content", "administer comments"]).await;
        let response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/comment/{comment_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &moderator_cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "a holder of `administer comments` must still read a held comment"
        );

        set_default_status(app, None).await;
    });
}

#[test]
fn a_published_comment_is_still_readable_by_id() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(DEFAULT_STATUS.lock().await);
        ensure_item_type(app).await;
        set_default_status(app, Some("published")).await;

        let (cookies, _) = commenter_with(app, &["post comments", "access content"]).await;
        let item_id = create_item(app, Uuid::nil()).await;
        let created = post_comment(app, &cookies, item_id).await;
        let comment_id = created["id"].as_str().expect("comment id").to_string();

        let (reader_cookies, _) = commenter_with(app, &["access content"]).await;
        let response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/comment/{comment_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &reader_cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "a published comment is readable by id, as it always was"
        );

        set_default_status(app, None).await;
    });
}

// =============================================================================
// B83c: the comment admin forms on the form pipeline: the moderation list's
// row actions and settings (`/admin/content/comments`), the edit form
// (`/admin/content/comments/{id}/edit`) and the delete confirmation
// (`/admin/content/comments/{id}/delete`)
// =============================================================================

/// GET `uri`: the session cookies to go on with and the page.
async fn admin_page(app: &TestApp, cookies: &str, uri: &str) -> (String, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {uri}");
    let fresh = extract_cookies(&response);
    let cookies = if fresh.is_empty() {
        cookies.to_string()
    } else {
        fresh
    };
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (cookies, String::from_utf8_lossy(&bytes).into_owned())
}

/// POST `body` to `uri` as a form: the status and the page.
async fn admin_post(app: &TestApp, cookies: &str, uri: &str, body: String) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(uri)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// `_token=…` alone for the form `form_id` on `html`: a submission without
/// its build id.
fn token_only(html: &str, form_id: &str) -> String {
    let form = common::form_in(html, form_id).expect("the form");
    let token = common::input_value_in(form, "_token").expect("a token");
    format!("_token={}", urlencoding::encode(&token))
}

/// An administrator's cookies and a held comment to act on.
async fn admin_and_comment(app: &TestApp) -> (String, Uuid) {
    ensure_item_type(app).await;
    let name = format!("b83c_mod_{}", Uuid::now_v7().simple());
    let cookies = app
        .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let item_id = create_item(app, Uuid::nil()).await;
    let comment = app
        .state
        .comments()
        .create(
            trovato_kernel::models::CreateComment {
                item_id,
                parent_id: None,
                author_id: Uuid::nil(),
                subject: Some(format!("B83c subject {}", Uuid::now_v7().simple())),
                body: "B83c body".to_string(),
                body_format: None,
                status: Some(CommentStatus::Pending.as_i16()),
            },
            &admin(),
        )
        .await
        .expect("create comment");
    (cookies, comment.id)
}

async fn stored_status(app: &TestApp, id: Uuid) -> Option<i16> {
    sqlx::query_scalar("SELECT status FROM comment WHERE id = $1")
        .bind(id)
        .fetch_optional(&app.db)
        .await
        .expect("read comment")
}

/// The list's row buttons belong to one pipeline form; the settings form is
/// one too, and shows an unknown default status as an error on its field.
#[test]
fn the_moderation_list_forms_are_pipeline_forms() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(DEFAULT_STATUS.lock().await);
        let (cookies, id) = admin_and_comment(app).await;

        let (cookies, list) = admin_page(app, &cookies, "/admin/content/comments").await;
        assert!(common::form_in(&list, "comment_actions_form").is_some());
        assert!(list.contains(&format!(
            r#"form="comment_actions_form" formaction="/admin/content/comments/{id}/approve""#
        )));
        assert!(list.contains(&format!(r#"href="/admin/content/comments/{id}/delete""#)));
        assert!(common::form_in(&list, "comment_settings_form").is_some());

        let approve = format!("/admin/content/comments/{id}/approve");
        let (status, text) = admin_post(
            app,
            &cookies,
            &approve,
            token_only(&list, "comment_actions_form"),
        )
        .await;
        assert_ne!(status, StatusCode::SEE_OTHER);
        assert!(text.contains("The form has expired"), "{text}");
        assert_eq!(
            stored_status(app, id).await,
            Some(CommentStatus::Pending.as_i16())
        );

        // Each token is single use: the refused post spent this one.
        let (cookies, list) = admin_page(app, &cookies, "/admin/content/comments").await;
        let (status, _) = admin_post(
            app,
            &cookies,
            &approve,
            common::form_fields(&list, "comment_actions_form"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            stored_status(app, id).await,
            Some(CommentStatus::Published.as_i16())
        );

        let (cookies, list) = admin_page(app, &cookies, "/admin/content/comments").await;
        let settings = "/admin/content/comments/settings";
        let (status, text) = admin_post(
            app,
            &cookies,
            settings,
            format!(
                "{}&default_status=pending",
                token_only(&list, "comment_settings_form")
            ),
        )
        .await;
        assert_ne!(status, StatusCode::SEE_OTHER);
        assert!(text.contains("The form has expired"), "{text}");

        let (cookies, list) = admin_page(app, &cookies, "/admin/content/comments").await;
        let (status, text) = admin_post(
            app,
            &cookies,
            settings,
            format!(
                "{}&default_status=sometimes",
                common::form_fields(&list, "comment_settings_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let form = common::form_in(&text, "comment_settings_form").expect("the form, again");
        assert!(form.contains(r#"aria-invalid="true""#), "{form}");
        assert!(form.contains("Unknown comment status"));
    });
}

/// The edit form is a pipeline form: without its build id it is refused, and
/// an over long subject is shown on its field with nothing saved.
#[test]
fn the_comment_edit_form_is_a_pipeline_form() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, id) = admin_and_comment(app).await;
        let uri = format!("/admin/content/comments/{id}/edit");

        let (cookies, page) = admin_page(app, &cookies, &uri).await;
        let form = common::form_in(&page, "comment_edit_form").expect("the pipeline form");
        assert!(form.contains("B83c body"));
        assert!(form.contains(r#"href="/admin/content/comments""#), "Cancel");

        let (status, text) = admin_post(
            app,
            &cookies,
            &uri,
            format!(
                "{}&body=Changed&status=1",
                token_only(&page, "comment_edit_form")
            ),
        )
        .await;
        assert_ne!(status, StatusCode::SEE_OTHER);
        assert!(text.contains("The form has expired"), "{text}");

        let (cookies, page) = admin_page(app, &cookies, &uri).await;
        let (status, text) = admin_post(
            app,
            &cookies,
            &uri,
            format!(
                "{}&subject={}&body=Changed&status=1",
                common::form_fields(&page, "comment_edit_form"),
                "s".repeat(256)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let form = common::form_in(&text, "comment_edit_form").expect("the form, again");
        assert!(form.contains(r#"aria-invalid="true""#), "{form}");
        assert!(form.contains("Subject cannot exceed 255 characters"));
        assert!(form.contains("Changed"), "what was typed is kept");
        assert_eq!(
            stored_status(app, id).await,
            Some(CommentStatus::Pending.as_i16()),
            "nothing is saved"
        );

        let (cookies, page) = admin_page(app, &cookies, &uri).await;
        let (status, _) = admin_post(
            app,
            &cookies,
            &uri,
            format!(
                "{}&subject=&body=Changed&status=1",
                common::form_fields(&page, "comment_edit_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            stored_status(app, id).await,
            Some(CommentStatus::Published.as_i16())
        );
    });
}

/// A comment is deleted from its confirmation page's pipeline form.
#[test]
fn a_comment_is_deleted_from_its_confirmation_page() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, id) = admin_and_comment(app).await;
        let uri = format!("/admin/content/comments/{id}/delete");

        let (cookies, page) = admin_page(app, &cookies, &uri).await;
        let form = common::form_in(&page, "comment_delete_form").expect("the delete form");
        assert!(form.contains("button--danger"));
        assert!(page.contains("Are you sure you want to delete this comment?"));

        let (status, text) = admin_post(
            app,
            &cookies,
            &uri,
            token_only(&page, "comment_delete_form"),
        )
        .await;
        assert_ne!(status, StatusCode::SEE_OTHER);
        assert!(text.contains("The form has expired"), "{text}");
        assert!(stored_status(app, id).await.is_some());

        let (cookies, page) = admin_page(app, &cookies, &uri).await;
        let (status, _) = admin_post(
            app,
            &cookies,
            &uri,
            common::form_fields(&page, "comment_delete_form"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(stored_status(app, id).await, None);
    });
}
