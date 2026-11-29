#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The content screens' forms through the form pipeline (B83b): the content
//! list's filter, bulk form and row Delete buttons, the moderated list's
//! filter, the translation form and its Remove button, and the revision
//! history's compare form, Revert buttons and delete confirmation. Each is
//! drawn by the form templates (`data-form-service`), and a post carrying
//! only the session's `_token`, without the form's build id, is refused and
//! changes nothing.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, form_in, input_value_in, run_test, shared_app, test_ip_for};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const BUCKET: &str = "b83b-d2";

async fn admin(app: &TestApp, prefix: &str) -> String {
    let name = common::username(prefix);
    let pool = app.db.clone();
    let cleanup = name.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&cleanup)
            .execute(&pool)
            .await;
    });
    app.create_and_login_admin(
        &name,
        "correct-horse-battery-staple",
        &format!("{name}@test.local"),
    )
    .await
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("x-forwarded-for", test_ip_for(BUCKET))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&bytes).replace("&#x2F;", "/");
    assert_eq!(status, StatusCode::OK, "GET {uri}: {html}");
    html
}

async fn post(app: &TestApp, cookies: &str, uri: &str, form: String) -> StatusCode {
    app.request_with_cookies(
        Request::post(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", test_ip_for(BUCKET))
            .body(Body::from(form))
            .unwrap(),
        cookies,
    )
    .await
    .status()
}

/// The form `form_id` on `html` is drawn by the form templates; returns its
/// token alone, urlencoded, as `_token=…`.
fn token_only(html: &str, form_id: &str) -> String {
    let form = form_in(html, form_id).unwrap_or_else(|| panic!("no form {form_id}: {html}"));
    assert!(
        form.contains("data-form-service"),
        "{form_id} is built by the kernel: {form}"
    );
    let token = input_value_in(form, "_token").expect("a token");
    format!("_token={}", urlencoding::encode(&token))
}

/// The row button on `html` that posts to `action`.
fn row_form<'a>(html: &'a str, action: &str) -> &'a str {
    let needle = format!(r#"action="{action}""#);
    (1..)
        .map(|n| format!("row-action-{n}"))
        .take_while(|id| form_in(html, id).is_some())
        .find_map(|id| form_in(html, &id).filter(|f| f.contains(&needle)))
        .unwrap_or_else(|| panic!("no row button posting to {action}"))
}

/// A row button's token alone.
fn row_token_only(html: &str, action: &str) -> String {
    let form = row_form(html, action);
    assert!(form.contains("data-form-service"), "{form}");
    let token = input_value_in(form, "_token").expect("a token");
    format!("_token={}", urlencoding::encode(&token))
}

fn service_admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A published page titled `title` with `revisions` revisions, deleted when
/// the test ends.
async fn item(app: &TestApp, title: &str, revisions: usize) -> Uuid {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "page".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({"body": "the original body"})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("b83b d2".to_string()),
            },
            &service_admin(),
        )
        .await
        .expect("create")
        .id;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    for n in 1..revisions {
        app.state
            .items()
            .update(
                id,
                UpdateItem {
                    title: Some(format!("{title} {n}")),
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: Some(format!("revision {n}")),
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &service_admin(),
            )
            .await
            .expect("update")
            .expect("item");
    }
    id
}

async fn count(app: &TestApp, query: &'static str, id: Uuid) -> i64 {
    sqlx::query_scalar::<_, i64>(query)
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn item_exists(app: &TestApp, id: Uuid) -> bool {
    count(app, "SELECT COUNT(*) FROM item WHERE id = $1", id).await == 1
}

async fn revision_exists(app: &TestApp, id: Uuid) -> bool {
    count(app, "SELECT COUNT(*) FROM item_revision WHERE id = $1", id).await == 1
}

async fn status_of(app: &TestApp, id: Uuid) -> i16 {
    sqlx::query_scalar("SELECT status FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn revisions_of(app: &TestApp, id: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM item_revision WHERE item_id = $1 ORDER BY created, id")
        .bind(id)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

#[test]
fn the_content_list_forms_are_built_and_refuse_a_bare_token() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "b83bd2list").await;
        let tag = Uuid::new_v4().simple().to_string();
        let id = item(app, &format!("D2 list {tag}"), 1).await;

        let page = get(app, &cookies, &format!("/admin/content?q={tag}")).await;
        assert!(
            form_in(&page, "list-filter").is_some_and(|f| f.contains("data-form-service")),
            "the filter is built by the kernel"
        );
        assert!(
            form_in(&page, "list-sort").is_some_and(|f| f.contains("data-form-service")),
            "the sort form is built by the kernel"
        );
        assert!(page.contains(&format!(
            r#"value="{id}" id="select-{id}" form="admin_content_bulk""#
        )));

        // The bulk form, with only the session's token: nothing is unpublished.
        let bare = token_only(&page, "admin_content_bulk");
        let status = post(
            app,
            &cookies,
            "/admin/content/bulk",
            format!("{bare}&action=unpublish&ids%5B%5D={id}"),
        )
        .await;
        assert!(!status.is_redirection(), "{status}");
        assert_eq!(status_of(app, id).await, 1, "nothing was unpublished");

        // The row's Delete, with only the session's token: nothing is deleted.
        let action = format!("/admin/content/{id}/delete?confirm");
        let page = get(app, &cookies, &format!("/admin/content?q={tag}")).await;
        let bare = row_token_only(&page, &action);
        let status = post(app, &cookies, &format!("/admin/content/{id}/delete"), bare).await;
        assert!(!status.is_redirection(), "{status}");
        assert!(item_exists(app, id).await, "nothing was deleted");
    });
}

#[test]
fn the_moderated_list_filter_is_built_by_the_kernel() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "b83bd2mod").await;
        let page = get(app, &cookies, "/admin/content/moderated?state=draft").await;
        let filter = form_in(&page, "admin_moderated_filter").expect("the filter");
        assert!(filter.contains("data-form-service"), "{filter}");
        assert!(filter.contains(r#"method="get""#), "{filter}");
        assert!(
            filter.contains(r#"<option value="draft" selected>"#),
            "the filter keeps its value: {filter}"
        );
        assert!(!filter.contains("_token"), "a GET form carries no token");
    });
}

#[test]
fn the_translation_forms_are_built_and_refuse_a_bare_token() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_translation_table(app);
        app.ensure_plugin_enabled("trovato_content_translation")
            .await;
        let cookies = admin(app, "b83bd2trans").await;
        let tag = Uuid::new_v4().simple().to_string();
        let id = item(app, &format!("D2 translate {tag}"), 1).await;
        sqlx::query(
            "INSERT INTO item_translation (item_id, language, title, fields) \
             VALUES ($1, 'it', 'Tradotto', '{}'::jsonb)",
        )
        .bind(id)
        .execute(&app.db)
        .await
        .expect("seed a translation");
        let stored = move || async move {
            sqlx::query_scalar::<_, String>(
                "SELECT title FROM item_translation WHERE item_id = $1 AND language = 'it'",
            )
            .bind(id)
            .fetch_optional(&app.db)
            .await
            .unwrap()
        };

        let path = format!("/admin/content/{id}/translate/it");
        let page = get(app, &cookies, &path).await;
        let bare = token_only(&page, "content_translation_form");
        let status = post(app, &cookies, &path, format!("{bare}&title=Iniettato")).await;
        assert!(!status.is_redirection(), "{status}");
        assert_eq!(
            stored().await.as_deref(),
            Some("Tradotto"),
            "nothing was written"
        );

        // An empty title is shown again on the form, with the field's error.
        // A token is good for one post, so each post reads the page again.
        let page = get(app, &cookies, &path).await;
        let status = post(
            app,
            &cookies,
            &path,
            format!(
                "{}&title=",
                common::form_fields(&page, "content_translation_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stored().await.as_deref(), Some("Tradotto"));

        let action = format!("{path}/delete?confirm");
        let page = get(app, &cookies, &path).await;
        let bare = row_token_only(&page, &action);
        let status = post(app, &cookies, &format!("{path}/delete"), bare).await;
        assert!(!status.is_redirection(), "{status}");
        assert!(stored().await.is_some(), "nothing was removed");

        // The Remove button asks first, and the confirmation removes it.
        let page = get(app, &cookies, &path).await;
        let form = common::served_fields(&page, "row-action-1");
        let response = app
            .request_with_cookies(
                Request::post(&action)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", test_ip_for(BUCKET))
                    .body(Body::from(form))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let confirm = get(app, &cookies, "/admin/confirm").await;
        let status = post(
            app,
            &cookies,
            &format!("{path}/delete"),
            common::served_fields(&confirm, "admin_confirm"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(stored().await.is_none(), "the confirmation removes it");
    });
}

#[test]
fn the_revision_forms_are_built_and_refuse_a_bare_token() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "b83bd2rev").await;
        let tag = Uuid::new_v4().simple().to_string();
        let id = item(app, &format!("D2 revisions {tag}"), 2).await;
        let revisions = revisions_of(app, id).await;
        let oldest = revisions[0];

        let page = get(app, &cookies, &format!("/item/{id}/revisions")).await;
        let compare = form_in(&page, "revision-compare").expect("the compare form");
        assert!(compare.contains("data-form-service"), "{compare}");
        assert!(compare.contains(r#"method="get""#), "{compare}");

        // Revert, with only the session's token: no revision is added.
        let action = format!("/item/{id}/revert/{oldest}");
        let bare = row_token_only(&page, &action);
        let status = post(app, &cookies, &action, bare).await;
        assert!(!status.is_redirection(), "{status}");
        assert_eq!(revisions_of(app, id).await.len(), 2, "nothing was reverted");

        // Revert, as the page served it.
        let page = get(app, &cookies, &format!("/item/{id}/revisions")).await;
        let status = post(
            app,
            &cookies,
            &action,
            common::served_fields(&page, "row-action-1"),
        )
        .await;
        assert!(status.is_redirection(), "{status}");
        assert_eq!(
            revisions_of(app, id).await.len(),
            3,
            "a revert is a revision"
        );

        // The delete confirmation, with only the session's token: it stays.
        let path = format!("/item/{id}/revisions/{oldest}/delete");
        let confirm = get(app, &cookies, &path).await;
        let bare = token_only(&confirm, "item_revision_delete");
        let status = post(app, &cookies, &path, bare).await;
        assert!(!status.is_redirection(), "{status}");
        assert!(revision_exists(app, oldest).await, "nothing was deleted");
    });
}
