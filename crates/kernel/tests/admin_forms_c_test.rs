#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The content type, field, search settings and gather admin pages draw
//! every form through the form pipeline (B83b): each is built by
//! `FormService` (`data-form-service`), a post carrying only the session's
//! token, without the build id of the form the kernel served, is refused and
//! changes nothing, and the form as served does what it says.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, form_fields, form_in, input_value_in, run_test, served_fields, shared_app};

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

/// `_token=…` alone, the session's token taken from the form `form_id`.
fn bare_token(html: &str, form_id: &str) -> String {
    let token = input_value_in(form_in(html, form_id).unwrap(), "_token").unwrap();
    format!("_token={}", urlencoding::encode(&token))
}

/// Post the row button `row_id` on `page` (which asks first) to `action`,
/// then confirm it on the confirmation page; the final response.
async fn confirm_row(
    app: &TestApp,
    cookies: &str,
    page: &str,
    row_id: &str,
    action: &str,
) -> axum::response::Response {
    let row = built(page, row_id);
    assert!(row.contains(&format!("{action}?confirm")), "{row}");
    let response = post(
        app,
        cookies,
        &format!("{action}?confirm"),
        served_fields(page, row_id),
    )
    .await;
    assert_eq!(location(&response), "/admin/confirm");
    let confirm = get(app, cookies, "/admin/confirm").await;
    built(&confirm, "admin_confirm");
    post(
        app,
        cookies,
        action,
        served_fields(&confirm, "admin_confirm"),
    )
    .await
}

/// A content type made through the add form as served, removed at the end.
async fn content_type(app: &'static TestApp, cookies: &str) -> String {
    let machine_name = format!("fc_{}", &uuid::Uuid::now_v7().simple().to_string()[16..]);
    app.cleanup_content_type_on_exit(&machine_name);
    let html = get(app, cookies, "/admin/structure/types/add").await;
    let response = post(
        app,
        cookies,
        "/admin/structure/types/add",
        format!(
            "{}&label=Forms+C&machine_name={machine_name}&description=&title_label=Title\
             &preview_mode=optional&comment_mode=open&comment_threading=threaded\
             &comment_order=oldest&comment_per_page=50",
            form_fields(&html, "content-type-form")
        ),
    )
    .await;
    assert_eq!(location(&response), "/admin/structure/types");
    machine_name
}

#[test]
fn the_content_type_form_is_the_kernels() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "formsctype").await;
        let html = get(app, &cookies, "/admin/structure/types/add").await;
        let form = built(&html, "content-type-form");
        assert!(form.contains(r#"name="moderation""#), "{form}");

        // The session's token alone creates nothing.
        let refused = format!("fc_{}", &uuid::Uuid::now_v7().simple().to_string()[16..]);
        app.cleanup_content_type_on_exit(&refused);
        let response = post(
            app,
            &cookies,
            "/admin/structure/types/add",
            format!(
                "{}&label=Refused&machine_name={refused}",
                bare_token(&html, "content-type-form")
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(app.state.content_types().get(&refused).is_none());

        // Tokens are single use: each post below is of a form served anew.
        let html = get(app, &cookies, "/admin/structure/types/add").await;
        // A required field left empty: the form again, with the problem.
        let response = post(
            app,
            &cookies,
            "/admin/structure/types/add",
            format!(
                "{}&label=&machine_name=",
                form_fields(&html, "content-type-form")
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let again = body(response).await;
        assert!(again.contains("Name is required."), "{again}");
        built(&again, "content-type-form");

        // As served: made, and its edit form is the kernel's too.
        let machine_name = content_type(app, &cookies).await;
        let edit = format!("/admin/structure/types/{machine_name}/edit");
        let html = get(app, &cookies, &edit).await;
        let form = built(&html, "content-type-form");
        assert!(form.contains("readonly"), "the machine name is fixed");
        let response = post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&label=Renamed&machine_name={machine_name}",
                bare_token(&html, "content-type-form")
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            app.state.content_types().get(&machine_name).unwrap().label,
            "Forms C"
        );
        let html = get(app, &cookies, &edit).await;
        let response = post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&label=Renamed&machine_name={machine_name}&comment_per_page=50",
                form_fields(&html, "content-type-form")
            ),
        )
        .await;
        assert_eq!(location(&response), "/admin/structure/types");
        assert_eq!(
            app.state.content_types().get(&machine_name).unwrap().label,
            "Renamed"
        );
    });
}

#[test]
fn the_field_forms_are_the_kernels() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "formscfield").await;
        let machine_name = content_type(app, &cookies).await;
        let fields_page = format!("/admin/structure/types/{machine_name}/fields");
        let add = format!("{fields_page}/add");
        let has_field = |name: &str| {
            app.state
                .content_types()
                .get(&machine_name)
                .is_some_and(|t| t.fields.iter().any(|f| f.field_name == name))
        };

        // The add field form: the session's token alone adds nothing.
        let html = get(app, &cookies, &fields_page).await;
        let form = built(&html, "add-field-form");
        assert!(form.contains(r#"data-ajax-trigger="add_field""#), "{form}");
        let response = post(
            app,
            &cookies,
            &add,
            format!(
                "{}&label=Refused&name=field_refused&field_type=text",
                bare_token(&html, "add-field-form")
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(!has_field("field_refused"));

        let html = get(app, &cookies, &fields_page).await;
        // As served: added.
        let response = post(
            app,
            &cookies,
            &add,
            format!(
                "{}&label=Kept&name=field_kept&field_type=text&category=",
                form_fields(&html, "add-field-form")
            ),
        )
        .await;
        assert_eq!(location(&response), fields_page);
        assert!(has_field("field_kept"));

        // The edit field form.
        let edit = format!("{fields_page}/field_kept/edit");
        let html = get(app, &cookies, &edit).await;
        built(&html, "field-edit-form");
        let response = post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&label=Changed&cardinality=1",
                bare_token(&html, "field-edit-form")
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        let label = |state: &trovato_kernel::state::AppState| {
            state
                .content_types()
                .get(&machine_name)
                .unwrap()
                .fields
                .iter()
                .find(|f| f.field_name == "field_kept")
                .unwrap()
                .label
                .clone()
        };
        assert_eq!(label(&app.state), "Kept");
        let html = get(app, &cookies, &edit).await;
        let response = post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&label=Changed&cardinality=2",
                form_fields(&html, "field-edit-form")
            ),
        )
        .await;
        assert_eq!(location(&response), fields_page);
        assert_eq!(label(&app.state), "Changed");

        // A field's Delete: the session's token alone deletes nothing; the
        // button, confirmed, does.
        let html = get(app, &cookies, &fields_page).await;
        let delete = format!("{fields_page}/field_kept/delete");
        let response = post(app, &cookies, &delete, bare_token(&html, "add-field-form")).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(has_field("field_kept"));
        let html = get(app, &cookies, &fields_page).await;
        let response = confirm_row(app, &cookies, &html, "row-action-1", &delete).await;
        assert_eq!(location(&response), fields_page);
        assert!(!has_field("field_kept"));
    });
}

#[test]
fn the_search_settings_forms_are_the_kernels() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "formscsearch").await;
        let machine_name = content_type(app, &cookies).await;
        let fields_page = format!("/admin/structure/types/{machine_name}/fields");
        let html = get(app, &cookies, &fields_page).await;
        let response = post(
            app,
            &cookies,
            &format!("{fields_page}/add"),
            format!(
                "{}&label=Body+text&name=field_body_text&field_type=text_long",
                form_fields(&html, "add-field-form")
            ),
        )
        .await;
        assert_eq!(location(&response), fields_page);

        let search = format!("/admin/structure/types/{machine_name}/search");
        let weight_of = || async {
            app.state
                .search()
                .list_field_configs(&machine_name)
                .await
                .unwrap()
                .into_iter()
                .find(|c| c.field_name == "field_body_text")
                .map(|c| c.weight)
        };

        // The weight form: the session's token alone sets nothing.
        let html = get(app, &cookies, &search).await;
        built(&html, "search_switches_form");
        built(&html, "search_weight_form");
        let response = post(
            app,
            &cookies,
            &format!("{search}/add"),
            format!(
                "{}&field_name=field_body_text&weight=B",
                bare_token(&html, "search_weight_form")
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(weight_of().await, None);

        let html = get(app, &cookies, &search).await;
        // As served: set.
        let response = post(
            app,
            &cookies,
            &format!("{search}/add"),
            format!(
                "{}&field_name=field_body_text&weight=B",
                form_fields(&html, "search_weight_form")
            ),
        )
        .await;
        assert_eq!(location(&response), search);
        assert_eq!(weight_of().await, Some('B'));

        // Remove: the session's token alone removes nothing; the button,
        // confirmed, does. Reindex is a button of the same kind, last.
        let html = get(app, &cookies, &search).await;
        let remove = format!("{search}/field_body_text/delete");
        let response = post(
            app,
            &cookies,
            &remove,
            bare_token(&html, "search_weight_form"),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(weight_of().await, Some('B'));
        let html = get(app, &cookies, &search).await;
        let reindex = built(&html, "row-action-2");
        assert!(
            reindex.contains(&format!("{search}/reindex?confirm")),
            "{reindex}"
        );
        let response = post(
            app,
            &cookies,
            &format!("{search}/reindex"),
            bare_token(&html, "search_weight_form"),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        let html = get(app, &cookies, &search).await;
        let response = confirm_row(app, &cookies, &html, "row-action-1", &remove).await;
        assert_eq!(location(&response), search);
        assert_eq!(weight_of().await, None);
    });
}

#[test]
fn the_gather_forms_are_the_kernels() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "formscgather").await;
        let id = format!(
            "formsc.{}",
            &uuid::Uuid::now_v7().simple().to_string()[16..]
        );
        let state = app.state.clone();
        let cleanup = id.clone();
        common::defer_cleanup(move || async move {
            let gather = state.gather();
            let copies: Vec<String> = gather
                .list_queries()
                .into_iter()
                .map(|q| q.query_id)
                .filter(|q| q.starts_with(cleanup.as_str()))
                .collect();
            for copy in copies {
                let _ = gather.delete_query(&copy).await;
            }
        });

        // The create form, the builder's controls and row containers inside
        // it, its script's hidden fields first.
        let html = get(app, &cookies, "/admin/gather/create").await;
        let form = built(&html, "gather-form");
        for control in [
            r#"id="definition_json""#,
            r#"id="display_json""#,
            r#"id="base_table""#,
            r#"id="filters-container""#,
            r#"id="add-include""#,
            "data-feed-settings",
            r#"id="preview-btn""#,
        ] {
            assert!(form.contains(control), "{control} in the form");
        }
        let fields = |token: String| {
            format!(
                "{token}&query_id={id}&label=Forms+C&description=\
                 &definition_json=%7B%22base_table%22%3A%22item%22%7D&display_json=%7B%7D"
            )
        };
        let response = post(
            app,
            &cookies,
            "/admin/gather/create",
            fields(bare_token(&html, "gather-form")),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(app.state.gather().get_query(&id).is_none());
        let html = get(app, &cookies, "/admin/gather/create").await;
        let response = post(
            app,
            &cookies,
            "/admin/gather/create",
            fields(form_fields(&html, "gather-form")),
        )
        .await;
        assert_eq!(location(&response), "/admin/gather");
        assert!(app.state.gather().get_query(&id).is_some());

        // The edit form.
        let html = get(app, &cookies, &format!("/admin/gather/{id}/edit")).await;
        built(&html, "gather-form");
        let response = post(
            app,
            &cookies,
            &format!("/admin/gather/{id}/save"),
            format!(
                "{}&label=Renamed&definition_json=%7B%22base_table%22%3A%22item%22%7D\
                 &display_json=%7B%7D",
                bare_token(&html, "gather-form")
            ),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(app.state.gather().get_query(&id).unwrap().label, "Forms C");

        // The listing: its filter, its sort, and each row's Clone and Delete.
        let listing = format!("/admin/gather?q={id}&sort=id");
        let list = get(app, &cookies, &listing).await;
        for form in ["list-filter", "list-sort", "row-action-1", "row-action-2"] {
            built(&list, form);
        }
        let clone = format!("/admin/gather/{id}/clone");
        assert!(form_in(&list, "row-action-1").unwrap().contains(&clone));
        let copies = || {
            app.state
                .gather()
                .list_queries()
                .into_iter()
                .filter(|q| q.query_id.starts_with(&format!("{id}-copy-")))
                .count()
        };
        let response = post(app, &cookies, &clone, bare_token(&list, "row-action-1")).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(copies(), 0);
        let list = get(app, &cookies, &listing).await;
        let response = post(app, &cookies, &clone, served_fields(&list, "row-action-1")).await;
        assert_eq!(location(&response), "/admin/gather");
        assert_eq!(copies(), 1);

        // The original sorts first, before its copy.
        let delete = format!("/admin/gather/{id}/delete");
        let list = get(app, &cookies, &listing).await;
        let response = post(app, &cookies, &delete, bare_token(&list, "row-action-2")).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(app.state.gather().get_query(&id).is_some());
        let list = get(app, &cookies, &listing).await;
        let response = confirm_row(app, &cookies, &list, "row-action-2", &delete).await;
        assert_eq!(location(&response), "/admin/gather");
        assert!(app.state.gather().get_query(&id).is_none());
    });
}
