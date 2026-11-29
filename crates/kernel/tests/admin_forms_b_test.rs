#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The redirect, URL alias pattern, tile and stage admin pages draw every
//! form through the form pipeline (B83b): each is built by `FormService`
//! (`data-form-service`), and a post carrying only the session's token,
//! without the build id of the form the kernel served, is refused and
//! changes nothing.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, form_in, input_value_in, run_test, served_fields, shared_app};
use uuid::Uuid;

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

async fn get(app: &TestApp, cookies: &str, uri: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let html = body(response).await;
    assert_eq!(status, StatusCode::OK, "GET {uri}: {html}");
    html
}

async fn body(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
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

/// The form `form_id` on `html`, which must be built by `FormService`.
fn built<'a>(html: &'a str, form_id: &str) -> &'a str {
    let form = form_in(html, form_id).unwrap_or_else(|| panic!("no form {form_id}: {html}"));
    assert!(form.contains("data-form-service"), "{form_id} is built");
    form
}

/// `_token=…` alone: the session's token, as a hand written form sent it.
fn token_only(html: &str, form_id: &str) -> String {
    let token = input_value_in(form_in(html, form_id).unwrap(), "_token").unwrap();
    format!("_token={}", urlencoding::encode(&token))
}

/// The id of the row button on `html` that posts to `action`.
fn row_button(html: &str, action: &str) -> String {
    (1..)
        .map(|n| format!("row-action-{n}"))
        .map_while(|id| form_in(html, &id).map(|form| (id, form)))
        .find(|(_, form)| form.contains(action))
        .map(|(id, _)| id)
        .unwrap_or_else(|| panic!("no row button posting to {action}: {html}"))
}

// =============================================================================
// Redirects
// =============================================================================

async fn redirects_app() -> &'static TestApp {
    let app = shared_app().await;
    common::ensure_plugin_tables(app, "trovato_redirects");
    app.ensure_plugin_enabled("trovato_redirects").await;
    app
}

fn forget_redirect(app: &'static TestApp, source: &str) {
    let pool = app.db.clone();
    let source = source.to_string();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM redirect WHERE source = $1")
            .bind(&source)
            .execute(&pool)
            .await;
    });
}

async fn redirects_from(app: &TestApp, source: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM redirect WHERE source = $1")
        .bind(source)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[test]
fn the_redirect_form_is_built_and_refuses_a_bare_token() {
    run_test(async {
        let app = redirects_app().await;
        let cookies = admin(app, "frmbredir").await;
        let source = format!("/b83b-redir-{}", Uuid::now_v7().simple());
        forget_redirect(app, &source);

        let html = get(app, &cookies, "/admin/config/redirects/add").await;
        built(&html, "redirect_form");
        let response = post(
            app,
            &cookies,
            "/admin/config/redirects/add",
            format!(
                "{}&source={}&destination=%2Fb83b&status_code=301&language=",
                token_only(&html, "redirect_form"),
                urlencoding::encode(&source)
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(redirects_from(app, &source).await, 0, "nothing saved");

        // A required field left empty: the form again, with the problem.
        let html = get(app, &cookies, "/admin/config/redirects/add").await;
        let response = post(
            app,
            &cookies,
            "/admin/config/redirects/add",
            format!(
                "{}&source=&destination=&status_code=301&language=",
                common::form_fields(&html, "redirect_form")
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body(response).await;
        assert!(html.contains("Source path is required."), "{html}");
        built(&html, "redirect_form");

        // As served: saved.
        let response = post(
            app,
            &cookies,
            "/admin/config/redirects/add",
            format!(
                "{}&source={}&destination=%2Fb83b&status_code=302&language=",
                common::form_fields(&html, "redirect_form"),
                urlencoding::encode(&source)
            ),
        )
        .await;
        assert_eq!(location(&response), "/admin/config/redirects");
        assert_eq!(redirects_from(app, &source).await, 1, "saved");
    });
}

/// The redirect listing page holding the row that posts to `action`.
async fn redirect_list(app: &TestApp, cookies: &str, action: &str) -> String {
    for page in 1..=50 {
        let list = get(
            app,
            cookies,
            &format!("/admin/config/redirects?page={page}"),
        )
        .await;
        if list.contains(action) || !list.contains("row-action-1") {
            return list;
        }
    }
    panic!("no listing page holds {action}")
}

#[test]
fn a_redirects_delete_is_built_and_asks_first() {
    run_test(async {
        let app = redirects_app().await;
        let cookies = admin(app, "frmbredel").await;
        let source = format!("/b83b-redel-{}", Uuid::now_v7().simple());
        forget_redirect(app, &source);
        let saved = app
            .state
            .redirects()
            .create(&source, "/b83b-dest", 301, "")
            .await
            .unwrap();
        let action = format!("/admin/config/redirects/{}/delete", saved.id);

        let list = redirect_list(app, &cookies, &action).await;
        let row = row_button(&list, &action);
        built(&list, &row);

        // The session's token alone deletes nothing.
        let response = post(app, &cookies, &action, token_only(&list, &row)).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(redirects_from(app, &source).await, 1, "kept");

        // The row's button asks; the confirmation page's form deletes. A
        // token is good for one post: draw the listing again.
        let list = redirect_list(app, &cookies, &action).await;
        let row = row_button(&list, &action);
        let response = post(
            app,
            &cookies,
            &format!("{action}?confirm"),
            served_fields(&list, &row),
        )
        .await;
        assert_eq!(location(&response), "/admin/confirm");
        let page = get(app, &cookies, "/admin/confirm").await;
        assert!(
            page.contains(&format!("Delete the redirect from {source}?")),
            "{page}"
        );
        built(&page, "admin_confirm");
        let response = post(
            app,
            &cookies,
            &action,
            served_fields(&page, "admin_confirm"),
        )
        .await;
        assert_eq!(location(&response), "/admin/config/redirects");
        assert_eq!(redirects_from(app, &source).await, 0, "deleted");
    });
}

// =============================================================================
// URL alias patterns
// =============================================================================

#[test]
fn the_pathauto_forms_are_built_and_refuse_a_bare_token() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "frmbpath").await;
        let before: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT value FROM site_config WHERE key = 'pathauto_patterns'")
                .fetch_optional(&app.db)
                .await
                .unwrap();

        let html = get(app, &cookies, "/admin/config/pathauto").await;
        let form = built(&html, "pathauto_form");
        assert!(
            form.contains(r#"name="pattern."#),
            "one field per type: {form}"
        );
        let row = built(&html, "row-action-1");
        assert!(
            row.contains("/admin/config/pathauto/regenerate?confirm"),
            "{row}"
        );
        assert!(row.contains(r#"name="item_type""#), "{row}");

        // The session's token alone saves nothing.
        let response = post(
            app,
            &cookies,
            "/admin/config/pathauto",
            format!(
                "{}&pattern.page=b83b-refused%2F%5Btitle%5D",
                token_only(&html, "pathauto_form")
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        let after: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT value FROM site_config WHERE key = 'pathauto_patterns'")
                .fetch_optional(&app.db)
                .await
                .unwrap();
        assert_eq!(before, after, "the patterns are unchanged");

        // Nor does it regenerate.
        let html = get(app, &cookies, "/admin/config/pathauto").await;
        let response = post(
            app,
            &cookies,
            "/admin/config/pathauto/regenerate",
            format!("{}&item_type=page", token_only(&html, "row-action-1")),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);

        // The Regenerate button asks first.
        let html = get(app, &cookies, "/admin/config/pathauto").await;
        let response = post(
            app,
            &cookies,
            "/admin/config/pathauto/regenerate?confirm",
            served_fields(&html, "row-action-1"),
        )
        .await;
        assert_eq!(location(&response), "/admin/confirm");
        let page = get(app, &cookies, "/admin/confirm").await;
        assert!(page.contains("Regenerate aliases for all"), "{page}");
        built(&page, "admin_confirm");
    });
}

// =============================================================================
// Tiles
// =============================================================================

async fn tile_count(app: &TestApp, machine_name: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM tile WHERE machine_name = $1")
        .bind(machine_name)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[test]
fn the_tile_forms_are_built_and_refuse_a_bare_token() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "frmbtile").await;
        let machine = format!("b83b_tile_{}", Uuid::now_v7().simple());
        let pool = app.db.clone();
        let cleanup = machine.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM tile WHERE machine_name = $1")
                .bind(&cleanup)
                .execute(&pool)
                .await;
        });
        let fields = format!(
            "machine_name={machine}&label=B83b+tile&region=sidebar&tile_type=custom_html\
             &body=hi&format=plain_text&weight=0&audience=&status=1"
        );

        let html = get(app, &cookies, "/admin/structure/tiles/add").await;
        let form = built(&html, "tile_form");
        assert!(
            form.contains(r#"data-visible-when-equals="gather_query""#),
            "each type's settings show only for that type: {form}"
        );
        let response = post(
            app,
            &cookies,
            "/admin/structure/tiles/add",
            format!("{}&{fields}", token_only(&html, "tile_form")),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(tile_count(app, &machine).await, 0, "nothing saved");

        // As served: saved, and listed with its Delete. A token is good for
        // one post: draw the form again.
        let html = get(app, &cookies, "/admin/structure/tiles/add").await;
        let response = post(
            app,
            &cookies,
            "/admin/structure/tiles/add",
            format!("{}&{fields}", common::form_fields(&html, "tile_form")),
        )
        .await;
        assert_eq!(location(&response), "/admin/structure/tiles");
        assert_eq!(tile_count(app, &machine).await, 1, "saved");
        let id: Uuid = sqlx::query_scalar("SELECT id FROM tile WHERE machine_name = $1")
            .bind(&machine)
            .fetch_one(&app.db)
            .await
            .unwrap();

        let list = get(
            app,
            &cookies,
            &format!("/admin/structure/tiles?q={machine}"),
        )
        .await;
        let filter = built(&list, "list-filter");
        assert!(!filter.contains("_token"), "a GET form carries no token");
        let action = format!("/admin/structure/tiles/{id}/delete");
        let row = row_button(&list, &action);
        built(&list, &row);

        // The session's token alone deletes nothing.
        let response = post(app, &cookies, &action, token_only(&list, &row)).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(tile_count(app, &machine).await, 1, "kept");
        let list = get(
            app,
            &cookies,
            &format!("/admin/structure/tiles?q={machine}"),
        )
        .await;
        let row = row_button(&list, &action);

        // Delete asks first; the confirmation page's form deletes.
        let response = post(
            app,
            &cookies,
            &format!("{action}?confirm"),
            served_fields(&list, &row),
        )
        .await;
        assert_eq!(location(&response), "/admin/confirm");
        let page = get(app, &cookies, "/admin/confirm").await;
        assert!(page.contains("Delete this tile?"), "{page}");
        let response = post(
            app,
            &cookies,
            &action,
            served_fields(&page, "admin_confirm"),
        )
        .await;
        assert_eq!(location(&response), "/admin/structure/tiles");
        assert_eq!(tile_count(app, &machine).await, 0, "deleted");
    });
}

// =============================================================================
// Stages
// =============================================================================

#[test]
fn the_stage_forms_are_built_and_refuse_a_bare_token() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "frmbstage").await;
        let machine = format!("s{}", Uuid::now_v7().simple());
        let count = |machine: String| async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM stage_config WHERE machine_name = $1",
            )
            .bind(machine)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };
        let fields = format!(
            "machine_name={machine}&label=B83b+stage&description=&visibility=internal&weight=0"
        );

        let html = get(app, &cookies, "/admin/structure/stages/add").await;
        built(&html, "stage_form");
        let response = post(
            app,
            &cookies,
            "/admin/structure/stages/add",
            format!("{}&{fields}", token_only(&html, "stage_form")),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(count(machine.clone()).await, 0, "nothing saved");

        // As served: saved, and listed with its Delete. A token is good for
        // one post: draw the form again.
        let html = get(app, &cookies, "/admin/structure/stages/add").await;
        let response = post(
            app,
            &cookies,
            "/admin/structure/stages/add",
            format!("{}&{fields}", common::form_fields(&html, "stage_form")),
        )
        .await;
        assert_eq!(location(&response), "/admin/structure/stages");
        let id: Uuid =
            sqlx::query_scalar("SELECT tag_id FROM stage_config WHERE machine_name = $1")
                .bind(&machine)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM category_tag WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });

        let list = get(app, &cookies, "/admin/structure/stages").await;
        let action = format!("/admin/structure/stages/{id}/delete");
        let row = row_button(&list, &action);
        built(&list, &row);
        let response = post(app, &cookies, &action, token_only(&list, &row)).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(count(machine.clone()).await, 1, "kept");

        // The edit form is built too, and refuses the bare token.
        let edit = format!("/admin/structure/stages/{id}/edit");
        let html = get(app, &cookies, &edit).await;
        built(&html, "stage_form");
        let response = post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&machine_name={machine}&label=Renamed&description=&visibility=internal&weight=0",
                token_only(&html, "stage_form")
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        let label: String = sqlx::query_scalar("SELECT label FROM category_tag WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(label, "B83b stage", "unchanged");
    });
}
