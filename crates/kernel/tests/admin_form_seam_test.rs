#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Admin forms through the form pipeline (B83b): a page's own form, a
//! listing's filter and sort, a row's Delete button and the confirmation page
//! it leads to are all built by `FormService` and drawn by the form
//! templates, and a submission is accepted only as the kernel built it.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{
    TestApp, form_fields, form_in, input_value_in, run_test, served_fields, shared_app,
};
use trovato_kernel::models::UrlAlias;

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

async fn post(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    form: String,
) -> axum::response::Response {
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

#[test]
fn an_admin_form_and_its_listing_are_built_by_the_kernel() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "seamalias").await;
        let alias = format!("/seam-{}", uuid::Uuid::new_v4().simple());
        let pool = app.db.clone();
        let cleanup = alias.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE alias = $1")
                .bind(&cleanup)
                .execute(&pool)
                .await;
        });

        let html = get(app, &cookies, "/admin/structure/aliases/add").await;
        let form = form_in(&html, "url_alias_form").expect("the add form");
        assert!(form.contains("data-form-service"), "built by FormService");

        // A post without the form's build id is refused and saves nothing.
        let token = input_value_in(form, "_token").unwrap();
        let bare = format!(
            "_token={}&source=%2Fitem%2Fx&alias={}",
            urlencoding::encode(&token),
            urlencoding::encode(&alias)
        );
        let response = post(app, &cookies, "/admin/structure/aliases/add", bare).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(
            UrlAlias::find_by_alias(&app.db, &alias)
                .await
                .unwrap()
                .is_none()
        );

        // A required field left empty: the form again, with the problem.
        let html = get(app, &cookies, "/admin/structure/aliases/add").await;
        let fields = form_fields(&html, "url_alias_form");
        let response = post(
            app,
            &cookies,
            "/admin/structure/aliases/add",
            format!("{fields}&source=&alias=&language=en"),
        )
        .await;
        let html = body(response).await;
        assert!(html.contains("Source path is required."), "{html}");
        assert!(form_in(&html, "url_alias_form").is_some());

        // As served: saved.
        let fields = form_fields(&html, "url_alias_form");
        let response = post(
            app,
            &cookies,
            "/admin/structure/aliases/add",
            format!(
                "{fields}&source=%2Fitem%2Fseam&alias={}&language=en",
                urlencoding::encode(&alias)
            ),
        )
        .await;
        assert_eq!(location(&response), "/admin/structure/aliases");
        let saved = UrlAlias::find_by_alias(&app.db, &alias)
            .await
            .unwrap()
            .expect("saved");

        // The listing: its filter, its sort and each row's Delete.
        let list = get(
            app,
            &cookies,
            &format!("/admin/structure/aliases?q={}", &alias[1..]),
        )
        .await;
        for id in ["list-filter", "list-sort", "row-action-1"] {
            let form = form_in(&list, id).unwrap_or_else(|| panic!("no form {id}: {list}"));
            assert!(form.contains("data-form-service"), "{id} is built");
        }
        assert!(
            !form_in(&list, "list-filter").unwrap().contains("_token"),
            "a GET form carries no token"
        );

        // Delete asks first, and the confirmation page's form does it.
        let row = form_in(&list, "row-action-1").unwrap();
        assert!(row.contains(&format!("/admin/structure/aliases/{}/delete?confirm", saved.id)));
        let response = post(
            app,
            &cookies,
            &format!("/admin/structure/aliases/{}/delete?confirm", saved.id),
            served_fields(&list, "row-action-1"),
        )
        .await;
        assert_eq!(location(&response), "/admin/confirm");
        let page = get(app, &cookies, "/admin/confirm").await;
        assert!(page.contains("Are you sure you want to delete this alias?"));
        let confirm = form_in(&page, "admin_confirm").expect("the confirmation form");
        assert!(confirm.contains("data-form-service"));
        let response = post(
            app,
            &cookies,
            &format!("/admin/structure/aliases/{}/delete", saved.id),
            served_fields(&page, "admin_confirm"),
        )
        .await;
        assert_eq!(location(&response), "/admin/structure/aliases");
        assert!(
            UrlAlias::find_by_alias(&app.db, &alias)
                .await
                .unwrap()
                .is_none(),
            "deleted"
        );
    });
}

#[test]
fn a_delete_without_the_kernels_form_deletes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let cookies = admin(app, "seamdel").await;
        let alias = format!("/seam-keep-{}", uuid::Uuid::new_v4().simple());
        let pool = app.db.clone();
        let cleanup = alias.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE alias = $1")
                .bind(&cleanup)
                .execute(&pool)
                .await;
        });
        let saved = UrlAlias::create(
            &app.db,
            trovato_kernel::models::CreateUrlAlias {
                source: "/item/keep".into(),
                alias: alias.clone(),
                language: Some("en".into()),
                stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
            },
        )
        .await
        .unwrap();
        // The session's token alone, as the hand written button sent it.
        let html = get(app, &cookies, "/admin/structure/aliases/add").await;
        let token = input_value_in(form_in(&html, "url_alias_form").unwrap(), "_token").unwrap();
        let response = post(
            app,
            &cookies,
            &format!("/admin/structure/aliases/{}/delete", saved.id),
            format!("_token={}", urlencoding::encode(&token)),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        // Another form's build id does not stand in for a row's.
        let html = get(app, &cookies, "/admin/structure/aliases/add").await;
        let response = post(
            app,
            &cookies,
            &format!("/admin/structure/aliases/{}/delete", saved.id),
            form_fields(&html, "url_alias_form"),
        )
        .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(
            UrlAlias::find_by_alias(&app.db, &alias)
                .await
                .unwrap()
                .is_some(),
            "kept"
        );
    });
}
