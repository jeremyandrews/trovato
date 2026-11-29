#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The category, tag and menu screens' forms through the form pipeline
//! (B83b): every add and edit form, every listing's filter and sort, and
//! every row's Delete button is built by `FormService` and drawn by the form
//! templates, and a submission carrying only the session's token (as the
//! hand written forms sent it) is refused and changes nothing.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, form_fields, form_in, input_value_in, run_test, served_fields, shared_app};
use uuid::Uuid;

const CATEGORY_FORM: &str = "category_form";
const TERM_FORM: &str = "category_term_form";
const LINK_FORM: &str = "menu_link_form";

async fn admin(app: &'static TestApp, prefix: &str) -> String {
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

/// The page's form `form_id`, asserting it was built by `FormService`.
fn built<'a>(html: &'a str, form_id: &str) -> &'a str {
    let form = form_in(html, form_id).unwrap_or_else(|| panic!("no form {form_id}: {html}"));
    assert!(form.contains("data-form-service"), "{form_id} is built");
    form
}

/// `_token=…` alone, read from the form `form_id` on `html`: what the hand
/// written forms posted.
fn token_only(html: &str, form_id: &str) -> String {
    let token = input_value_in(form_in(html, form_id).unwrap(), "_token").unwrap();
    format!("_token={}", urlencoding::encode(&token))
}

/// Delete through the row button `row` on `list`: it asks first, and the
/// confirmation page's form does it. Returns where the delete sent the
/// browser.
async fn delete_confirmed(
    app: &TestApp,
    cookies: &str,
    list: &str,
    row: &str,
    action: &str,
    question: &str,
) -> String {
    let button = built(list, row);
    assert!(button.contains(&format!("{action}?confirm")), "{button}");
    let response = post(
        app,
        cookies,
        &format!("{action}?confirm"),
        served_fields(list, row),
    )
    .await;
    assert_eq!(location(&response), "/admin/confirm");
    let page = get(app, cookies, "/admin/confirm").await;
    assert!(page.contains(question), "{page}");
    built(&page, "admin_confirm");
    let response = post(app, cookies, action, served_fields(&page, "admin_confirm")).await;
    location(&response)
}

// =============================================================================
// Categories
// =============================================================================

#[test]
fn the_category_forms_are_built_and_a_bare_token_changes_nothing() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;
        let cookies = admin(app, "afcat").await;
        let id = format!("afcat_{}", &Uuid::now_v7().simple().to_string()[16..]);
        let pool = app.db.clone();
        let cleanup = id.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM category WHERE id = $1")
                .bind(&cleanup)
                .execute(&pool)
                .await;
        });
        let exists = |id: String| async move {
            app.state
                .categories()
                .get_category(&id)
                .await
                .unwrap()
                .map(|c| c.label)
        };

        // The add form: built; the session's token alone saves nothing.
        let add = "/admin/structure/categories/add";
        let html = get(app, &cookies, add).await;
        let form = built(&html, CATEGORY_FORM);
        assert!(form.contains(r#"data-machine-name-source="id""#));
        let response = post(
            app,
            &cookies,
            add,
            format!(
                "{}&id={id}&label=Bare&hierarchy=0",
                token_only(&html, CATEGORY_FORM)
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(exists(id.clone()).await, None, "nothing saved");
        // A token is good for one submission: the page again.
        let html = get(app, &cookies, add).await;

        // A required field left empty: the form again, with the problem.
        let response = post(
            app,
            &cookies,
            add,
            format!(
                "{}&id={id}&label=&hierarchy=0",
                form_fields(&html, CATEGORY_FORM)
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body(response).await;
        assert!(html.contains("Name is required."), "{html}");

        // As served: saved.
        let response = post(
            app,
            &cookies,
            add,
            format!(
                "{}&id={id}&label=AF+cat&hierarchy=1",
                form_fields(&html, CATEGORY_FORM)
            ),
        )
        .await;
        assert_eq!(location(&response), "/admin/structure/categories");
        assert_eq!(exists(id.clone()).await.as_deref(), Some("AF cat"));

        // The edit form: built, the machine name read only; a bare token
        // changes nothing; as served, it saves.
        let edit = format!("/admin/structure/categories/{id}/edit");
        let html = get(app, &cookies, &edit).await;
        let form = built(&html, CATEGORY_FORM);
        assert!(form.contains("readonly"), "{form}");
        let response = post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&id={id}&label=Renamed&hierarchy=1",
                token_only(&html, CATEGORY_FORM)
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(exists(id.clone()).await.as_deref(), Some("AF cat"));
        let html = get(app, &cookies, &edit).await;
        let response = post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&id={id}&label=Renamed&hierarchy=1",
                form_fields(&html, CATEGORY_FORM)
            ),
        )
        .await;
        assert_eq!(location(&response), "/admin/structure/categories");
        assert_eq!(exists(id.clone()).await.as_deref(), Some("Renamed"));

        // The listing: filter, sort and the row's Delete are built.
        let list_uri = format!("/admin/structure/categories?q={id}");
        let list = get(app, &cookies, &list_uri).await;
        built(&list, "list-filter");
        built(&list, "list-sort");
        let action = format!("/admin/structure/categories/{id}/delete");
        // The session's token alone does not delete.
        let response = post(app, &cookies, &action, token_only(&list, "row-action-1")).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(exists(id.clone()).await.is_some(), "kept");
        let list = get(app, &cookies, &list_uri).await;
        let to = delete_confirmed(
            app,
            &cookies,
            &list,
            "row-action-1",
            &action,
            "Are you sure you want to delete this category and all its tags?",
        )
        .await;
        assert_eq!(to, "/admin/structure/categories");
        assert_eq!(exists(id.clone()).await, None, "deleted");
    });
}

// =============================================================================
// Tags
// =============================================================================

#[test]
fn the_tag_forms_are_built_and_a_bare_token_changes_nothing() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;
        let cookies = admin(app, "aftag").await;
        let id = format!("aftag_{}", &Uuid::now_v7().simple().to_string()[16..]);
        app.state
            .categories()
            .create_category(
                serde_json::from_value(
                    serde_json::json!({"id": id, "label": "AF tags", "hierarchy": 1}),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let pool = app.db.clone();
        let cleanup = id.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM category_tag WHERE category_id = $1")
                .bind(&cleanup)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM category WHERE id = $1")
                .bind(&cleanup)
                .execute(&pool)
                .await;
        });
        let labels = |id: String| async move {
            app.state
                .categories()
                .list_tags(&id)
                .await
                .unwrap()
                .into_iter()
                .map(|t| (t.id, t.label))
                .collect::<Vec<_>>()
        };

        // The add form: built; a bare token saves nothing.
        let add = format!("/admin/structure/categories/{id}/tags/add");
        let html = get(app, &cookies, &add).await;
        built(&html, TERM_FORM);
        let response = post(
            app,
            &cookies,
            &add,
            format!("{}&label=Bare&weight=0", token_only(&html, TERM_FORM)),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(labels(id.clone()).await.is_empty(), "nothing saved");
        let html = get(app, &cookies, &add).await;

        // A bad slug: the form again, with the problem.
        let response = post(
            app,
            &cookies,
            &add,
            format!(
                "{}&label=Bad&slug=Not+A+Slug&weight=0",
                form_fields(&html, TERM_FORM)
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body(response).await;
        assert!(html.contains("Slug must start with"), "{html}");

        // As served: saved.
        let response = post(
            app,
            &cookies,
            &add,
            format!(
                "{}&label=AF+tag&slug=af-tag&weight=0",
                form_fields(&html, TERM_FORM)
            ),
        )
        .await;
        let list_uri = format!("/admin/structure/categories/{id}/tags");
        assert_eq!(location(&response), list_uri);
        let tags = labels(id.clone()).await;
        assert_eq!(tags.len(), 1);
        let tag = tags[0].0;

        // The edit form: built, offering no parent but others (there are
        // none yet, only the empty choice); a bare token changes nothing.
        let edit = format!("/admin/structure/tags/{tag}/edit");
        let html = get(app, &cookies, &edit).await;
        let form = built(&html, TERM_FORM);
        assert!(
            form.contains(r#"name="parent_id""#),
            "a hierarchy offers a parent"
        );
        let response = post(
            app,
            &cookies,
            &edit,
            format!("{}&label=Renamed&weight=0", token_only(&html, TERM_FORM)),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(labels(id.clone()).await[0].1, "AF tag");
        let html = get(app, &cookies, &edit).await;
        let response = post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&label=Renamed&slug=af-tag&weight=3",
                form_fields(&html, TERM_FORM)
            ),
        )
        .await;
        assert_eq!(location(&response), list_uri);
        assert_eq!(labels(id.clone()).await[0].1, "Renamed");

        // The listing: filter and the row's Delete are built.
        let list = get(app, &cookies, &list_uri).await;
        built(&list, "list-filter");
        let action = format!("/admin/structure/tags/{tag}/delete");
        let response = post(app, &cookies, &action, token_only(&list, "row-action-1")).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(labels(id.clone()).await.len(), 1, "kept");
        let list = get(app, &cookies, &list_uri).await;
        let to = delete_confirmed(
            app,
            &cookies,
            &list,
            "row-action-1",
            &action,
            "Are you sure you want to delete this tag?",
        )
        .await;
        assert_eq!(to, list_uri);
        assert!(labels(id.clone()).await.is_empty(), "deleted");
    });
}

// =============================================================================
// Menus
// =============================================================================

#[test]
fn the_menu_forms_are_built_and_a_bare_token_changes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "afmenu").await;
        let menu = format!("afmenu_{}", &Uuid::now_v7().simple().to_string()[16..]);
        let pool = app.db.clone();
        let cleanup = menu.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM menu_link WHERE menu_name = $1")
                .bind(&cleanup)
                .execute(&pool)
                .await;
        });
        let titles = |menu: String| async move {
            sqlx::query_as::<_, (Uuid, String, bool)>(
                "SELECT id, title, hidden FROM menu_link WHERE menu_name = $1 ORDER BY title",
            )
            .bind(&menu)
            .fetch_all(&app.db)
            .await
            .unwrap()
        };

        // The index: its filter and sort are built.
        let index = get(app, &cookies, "/admin/structure/menus").await;
        built(&index, "list-filter");
        built(&index, "list-sort");

        // The add form: built; a bare token saves nothing.
        let add = format!("/admin/structure/menus/{menu}/add");
        let html = get(app, &cookies, &add).await;
        built(&html, LINK_FORM);
        let path = format!("/{menu}/home");
        let response = post(
            app,
            &cookies,
            &add,
            format!(
                "{}&title=Bare&path={}&parent_id=&weight=0",
                token_only(&html, LINK_FORM),
                urlencoding::encode(&path)
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(titles(menu.clone()).await.is_empty(), "nothing saved");
        let html = get(app, &cookies, &add).await;

        // An off-site path: the form again, with the reason.
        let response = post(
            app,
            &cookies,
            &add,
            format!(
                "{}&title=Off&path=https%3A%2F%2Fexample.com%2F&parent_id=&weight=0",
                form_fields(&html, LINK_FORM)
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body(response).await;
        assert!(html.contains("Path must be local"), "{html}");

        // As served, hidden: saved.
        let response = post(
            app,
            &cookies,
            &add,
            format!(
                "{}&title=Home&path={}&parent_id=&weight=0&hidden=1",
                form_fields(&html, LINK_FORM),
                urlencoding::encode(&path)
            ),
        )
        .await;
        let list_uri = format!("/admin/structure/menus/{menu}");
        assert_eq!(location(&response), list_uri);
        let links = titles(menu.clone()).await;
        assert_eq!(links.len(), 1);
        assert!(links[0].2, "saved hidden");
        let link = links[0].0;

        // The edit form: built, the checkbox drawn checked; a bare token
        // changes nothing; as served, unchecked, it saves shown.
        let edit = format!("/admin/structure/menus/{menu}/{link}/edit");
        let html = get(app, &cookies, &edit).await;
        let form = built(&html, LINK_FORM);
        assert!(form.contains("checked"), "{form}");
        let body_with = |prefix: String| {
            format!(
                "{prefix}&title=Start&path={}&parent_id=&weight=1",
                urlencoding::encode(&path)
            )
        };
        let response = post(
            app,
            &cookies,
            &edit,
            body_with(token_only(&html, LINK_FORM)),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(titles(menu.clone()).await[0].1, "Home");
        let html = get(app, &cookies, &edit).await;
        let response = post(
            app,
            &cookies,
            &edit,
            body_with(form_fields(&html, LINK_FORM)),
        )
        .await;
        assert_eq!(location(&response), list_uri);
        let links = titles(menu.clone()).await;
        assert_eq!(links[0].1, "Start");
        assert!(!links[0].2, "an unchecked box saves shown");

        // The menu's links: filter and the row's Delete are built.
        let list = get(app, &cookies, &list_uri).await;
        built(&list, "list-filter");
        let action = format!("/admin/structure/menus/{menu}/{link}/delete");
        let response = post(app, &cookies, &action, token_only(&list, "row-action-1")).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(titles(menu.clone()).await.len(), 1, "kept");
        let list = get(app, &cookies, &list_uri).await;
        let to = delete_confirmed(
            app,
            &cookies,
            &list,
            "row-action-1",
            &action,
            "Delete this link?",
        )
        .await;
        assert_eq!(to, list_uri);
        assert!(titles(menu.clone()).await.is_empty(), "deleted");
    });
}
