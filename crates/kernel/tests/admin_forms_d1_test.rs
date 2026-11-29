#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The comment, file, media library and dashboard admin screens through the
//! form pipeline (B83b): every form they serve is built by `FormService` and
//! drawn by the form templates, and a post carrying only the session's token,
//! as the hand written forms sent it, is refused and changes nothing.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{
    TestApp, defer_cleanup, form_fields, form_in, input_value_in, run_test, served_fields,
    shared_app,
};
use uuid::Uuid;

const PASSWORD: &str = "correct-horse-battery-staple";

/// An administrator's session; the account goes when the test ends. Returns
/// the cookies and the account's id.
async fn admin(app: &TestApp, prefix: &str) -> (String, Uuid) {
    let name = common::username(prefix);
    let cookies = app
        .create_and_login_admin(&name, PASSWORD, &format!("{name}@test.local"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    (cookies, id)
}

async fn body(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let html = body(response).await;
    assert_eq!(status, StatusCode::OK, "GET {uri}: {html}");
    html
}

async fn post(app: &TestApp, cookies: &str, uri: &str, form: String) -> axum::response::Response {
    app.request_with_cookies(
        Request::post(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form))
            .unwrap(),
        cookies,
    )
    .await
}

fn location(response: &axum::response::Response) -> String {
    response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

/// The form `id` on `html`, which must be there and built by `FormService`.
fn built<'a>(html: &'a str, id: &str) -> &'a str {
    let form = form_in(html, id).unwrap_or_else(|| panic!("no form {id}: {html}"));
    assert!(form.contains("data-form-service"), "{id} is built");
    form
}

/// `_token=…` alone: the session's token, as the hand written forms sent it.
fn token_only(html: &str, form_id: &str) -> String {
    let token = input_value_in(form_in(html, form_id).unwrap(), "_token").unwrap();
    format!("_token={}", urlencoding::encode(&token))
}

/// The id of the row button on `html` that posts to `action`.
fn row_button(html: &str, action: &str) -> String {
    let needle = format!(r#"action="{action}""#);
    (1..)
        .map(|n| format!("row-action-{n}"))
        .take_while(|id| form_in(html, id).is_some())
        .find(|id| form_in(html, id).is_some_and(|f| f.contains(&needle)))
        .unwrap_or_else(|| panic!("no row button posting to {action}"))
}

/// A page with one held comment on it; both go when the test ends.
async fn held_comment(app: &TestApp, author: Uuid, subject: &str) -> Uuid {
    let item_id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
         sticky, fields, language) \
         VALUES ($1, 'page', $2, $3, 1, $4, $4, 0, 0, '{}'::jsonb, 'en')",
    )
    .bind(item_id)
    .bind(format!("Commented {subject}"))
    .bind(author)
    .bind(now)
    .execute(&app.db)
    .await
    .unwrap();
    let comment_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO comment (id, item_id, author_id, subject, body, body_format, status, \
         created, changed) VALUES ($1, $2, $3, $4, 'The body', 'plain_text', 2, $5, $5)",
    )
    .bind(comment_id)
    .bind(item_id)
    .bind(author)
    .bind(subject)
    .bind(now)
    .execute(&app.db)
    .await
    .unwrap();
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM comment WHERE item_id = $1")
            .bind(item_id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&pool)
            .await;
    });
    comment_id
}

async fn comment_status(app: &TestApp, id: Uuid) -> Option<i16> {
    sqlx::query_scalar("SELECT status FROM comment WHERE id = $1")
        .bind(id)
        .fetch_optional(&app.db)
        .await
        .unwrap()
}

/// A managed file, gone when the test ends.
async fn managed_file(app: &TestApp, owner: Uuid, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
         created, changed) VALUES ($1, $2, $3, $4, 'image/png', 10, 1, $5, $5)",
    )
    .bind(id)
    .bind(owner)
    .bind(name)
    .bind(format!("local://d1-test/{id}"))
    .bind(now)
    .execute(&app.db)
    .await
    .unwrap();
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM file_managed WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

async fn file_exists(app: &TestApp, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM file_managed WHERE id = $1)")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[test]
fn the_moderation_list_buttons_are_built_and_a_bare_token_moves_nothing() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let (cookies, admin_id) = admin(app, "d1mod").await;
        let subject = format!("d1held{}", Uuid::now_v7().simple());
        let comment = held_comment(app, admin_id, &subject).await;
        let list_uri = format!("/admin/content/comments?q={subject}");

        let list = get(app, &cookies, &list_uri).await;
        for id in ["list-filter", "list-sort", "comment-settings"] {
            built(&list, id);
        }
        let approve = format!("/admin/content/comments/{comment}/approve");
        let spam = format!("/admin/content/comments/{comment}/spam");
        let delete = format!("/admin/content/comments/{comment}/delete");
        let approve_id = row_button(&list, &approve);
        built(&list, &approve_id);
        assert!(list.contains(&format!("Approve {subject}")));
        built(&list, &row_button(&list, &spam));
        built(&list, &row_button(&list, &format!("{delete}?confirm")));

        // The session's token alone: refused, the comment stays held. A
        // token is spent by its first use, so each try has a fresh page.
        for action in [&approve, &spam, &delete] {
            let list = get(app, &cookies, &list_uri).await;
            let response = post(app, &cookies, action, token_only(&list, &approve_id)).await;
            assert_ne!(response.status(), StatusCode::SEE_OTHER, "{action}");
        }
        assert_eq!(comment_status(app, comment).await, Some(2), "still held");

        // As served: Approve acts at once.
        let list = get(app, &cookies, &list_uri).await;
        let approve_id = row_button(&list, &approve);
        let response = post(app, &cookies, &approve, served_fields(&list, &approve_id)).await;
        assert_eq!(location(&response), "/admin/content/comments");
        assert_eq!(comment_status(app, comment).await, Some(1), "approved");

        // Delete asks first, and the confirmation page's form does it.
        let list = get(app, &cookies, &list_uri).await;
        let delete_id = row_button(&list, &format!("{delete}?confirm"));
        let response = post(
            app,
            &cookies,
            &format!("{delete}?confirm"),
            served_fields(&list, &delete_id),
        )
        .await;
        assert_eq!(location(&response), "/admin/confirm");
        let page = get(app, &cookies, "/admin/confirm").await;
        assert!(page.contains("Are you sure you want to delete this comment?"));
        let response = post(
            app,
            &cookies,
            &delete,
            served_fields(&page, "admin_confirm"),
        )
        .await;
        assert_eq!(location(&response), "/admin/content/comments");
        assert_eq!(comment_status(app, comment).await, None, "deleted");
    });
}

#[test]
fn the_comment_settings_form_is_built_and_a_bare_token_saves_nothing() {
    run_test(async {
        use trovato_kernel::models::SiteConfig;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let (cookies, _) = admin(app, "d1cset").await;
        let key = trovato_kernel::models::comment::DEFAULT_STATUS_KEY;
        // The setting is site wide and other tests post comments, so this
        // test never changes it: it saves the value already in force.
        let before = SiteConfig::get(&app.db, key).await.unwrap();
        if before.is_none() {
            let pool = app.db.clone();
            defer_cleanup(move || async move {
                let _ = SiteConfig::delete(&pool, key).await;
            });
        }
        let current = before
            .as_ref()
            .and_then(|v| v.as_str())
            .unwrap_or("published")
            .to_string();
        let other = if current == "pending" {
            "published"
        } else {
            "pending"
        };

        let page = get(app, &cookies, "/admin/content/comments/settings").await;
        built(&page, "comment-settings");
        let response = post(
            app,
            &cookies,
            "/admin/content/comments/settings",
            format!(
                "{}&default_status={other}",
                token_only(&page, "comment-settings")
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            SiteConfig::get(&app.db, key).await.unwrap(),
            before,
            "unchanged"
        );

        // An unknown value: the form again, with the problem.
        let page = get(app, &cookies, "/admin/content/comments/settings").await;
        let response = post(
            app,
            &cookies,
            "/admin/content/comments/settings",
            format!(
                "{}&default_status=sometimes",
                form_fields(&page, "comment-settings")
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body(response).await;
        assert!(html.contains("Unknown comment status"), "{html}");
        built(&html, "comment-settings");

        // As served: saved.
        let response = post(
            app,
            &cookies,
            "/admin/content/comments/settings",
            format!(
                "{}&default_status={current}",
                form_fields(&html, "comment-settings")
            ),
        )
        .await;
        assert_eq!(location(&response), "/admin/content/comments");
        assert_eq!(
            SiteConfig::get(&app.db, key)
                .await
                .unwrap()
                .and_then(|v| v.as_str().map(str::to_string)),
            Some(current)
        );
    });
}

#[test]
fn the_comment_edit_form_is_built_and_a_bare_token_saves_nothing() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let (cookies, admin_id) = admin(app, "d1cedit").await;
        let subject = format!("d1edit{}", Uuid::now_v7().simple());
        let comment = held_comment(app, admin_id, &subject).await;
        let uri = format!("/admin/content/comments/{comment}/edit");
        let body_of = |app: &'static TestApp| async move {
            sqlx::query_scalar::<_, String>("SELECT body FROM comment WHERE id = $1")
                .bind(comment)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };

        let page = get(app, &cookies, &uri).await;
        built(&page, "admin_comment_edit");
        let response = post(
            app,
            &cookies,
            &uri,
            format!(
                "{}&subject=&body=Changed&status=1",
                token_only(&page, "admin_comment_edit")
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(body_of(app).await, "The body", "unchanged");

        // An empty body: the form again, with the problem.
        let page = get(app, &cookies, &uri).await;
        let response = post(
            app,
            &cookies,
            &uri,
            format!(
                "{}&subject=&body=&status=1",
                form_fields(&page, "admin_comment_edit")
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body(response).await;
        assert!(html.contains("Comment Body is required."), "{html}");

        // As served: saved.
        let response = post(
            app,
            &cookies,
            &uri,
            format!(
                "{}&subject=&body=Changed&status=1",
                form_fields(&html, "admin_comment_edit")
            ),
        )
        .await;
        assert_eq!(location(&response), "/admin/content/comments");
        assert_eq!(body_of(app).await, "Changed");
        assert_eq!(comment_status(app, comment).await, Some(1));
    });
}

#[test]
fn the_file_screens_forms_are_built_and_a_bare_token_changes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, admin_id) = admin(app, "d1files").await;
        let name = format!("d1file{}.png", Uuid::now_v7().simple());
        let file = managed_file(app, admin_id, &name).await;
        let delete = format!("/admin/content/files/{file}/delete");

        // The listing: its filter, its sort and the row's Delete.
        let list = get(app, &cookies, &format!("/admin/content/files?q={name}")).await;
        for id in ["list-filter", "list-sort"] {
            built(&list, id);
        }
        let row = row_button(&list, &format!("{delete}?confirm"));
        built(&list, &row);
        let response = post(app, &cookies, &delete, token_only(&list, &row)).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(file_exists(app, file).await, "kept");
        let list = get(app, &cookies, &format!("/admin/content/files?q={name}")).await;
        assert!(
            served_fields(&list, &row_button(&list, &format!("{delete}?confirm")))
                .contains("_form_build_id"),
            "the row button carries its build id"
        );

        // The details page: the alternative text form and the Delete button.
        let details = format!("/admin/content/files/{file}");
        let page = get(app, &cookies, &details).await;
        built(&page, "file_alt_text");
        built(&page, "file-delete");
        let alt_action = format!("/admin/content/files/{file}/alt-text");
        let response = post(
            app,
            &cookies,
            &alt_action,
            format!("{}&alt_text=Nope", token_only(&page, "file_alt_text")),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        let alt: Option<String> =
            sqlx::query_scalar("SELECT alt_text FROM file_managed WHERE id = $1")
                .bind(file)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(alt, None, "no alt text written");
        let page = get(app, &cookies, &details).await;
        let response = post(app, &cookies, &delete, token_only(&page, "file-delete")).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(file_exists(app, file).await, "kept");

        // As served: the details page's Delete asks first, then deletes.
        let page = get(app, &cookies, &details).await;
        let response = post(
            app,
            &cookies,
            &format!("{delete}?confirm"),
            served_fields(&page, "file-delete"),
        )
        .await;
        assert_eq!(location(&response), "/admin/confirm");
        let confirm = get(app, &cookies, "/admin/confirm").await;
        assert!(confirm.contains(&format!("Delete the file {name}? This cannot be undone.")));
        let response = post(
            app,
            &cookies,
            &delete,
            served_fields(&confirm, "admin_confirm"),
        )
        .await;
        assert_eq!(location(&response), "/admin/content/files");
        assert!(!file_exists(app, file).await, "deleted");
    });
}

#[test]
fn the_media_library_filter_and_the_dashboard_logout_are_built() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, _) = admin(app, "d1media").await;

        let page = get(app, &cookies, "/admin/media?type=image").await;
        let filter = built(&page, "list-filter");
        assert!(!filter.contains("_token"), "a GET form carries no token");
        assert!(filter.contains(r#"value="image" selected"#), "{filter}");

        let page = get(app, &cookies, "/admin").await;
        let logout = built(&page, "user_logout");
        assert!(logout.contains(r#"action="/user/logout""#));
    });
}
