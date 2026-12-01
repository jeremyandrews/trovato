#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Deleting an item asks first, at the item's own address (B157b:
//! K-delete-confirm-pages, K-node-paths).
//!
//! `/item/{id}/delete` was POST only, for the JSON API: there was no page to
//! confirm on, so an author who may delete their own post (Drupal's
//! `node/N/delete`) had no way to. It now has a confirmation page whose form
//! posts with its own token, deletes, and lands on the front page with the
//! message. The JSON API keeps its answer. An item's alias followed by
//! `/edit`, `/delete` or `/revisions` (an imported `/node/96/delete`, kept as
//! the alias `/node/96`) reaches the item's own task page.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for};
use trovato_kernel::models::CreateItem;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> axum::response::Response {
    app.request_with_cookies(
        Request::get(uri)
            .header("x-forwarded-for", test_ip_for(cookies))
            .body(Body::empty())
            .unwrap(),
        cookies,
    )
    .await
}

fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle)?;
    let start = html[..at].rfind('<')?;
    let end = at + html[at..].find('>')?;
    let tag = &html[start..end];
    let vat = tag.find(r#"value=""#)? + 7;
    let vend = tag[vat..].find('"')? + vat;
    Some(tag[vat..vend].to_string())
}

/// The delete form's own fields, from the confirmation page.
fn delete_form_body(html: &str) -> String {
    let at = html.find(r#"/delete""#).expect("the delete form");
    let scoped = &html[at..];
    format!(
        "_token={}&_form_build_id={}&op=Delete",
        urlencoding::encode(&input_value(scoped, "_token").unwrap()),
        urlencoding::encode(&input_value(scoped, "_form_build_id").unwrap()),
    )
}

fn location(response: &axum::response::Response) -> String {
    response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

/// A published page by `author`, removed when the test ends.
async fn seed_page(app: &TestApp, author: Uuid, title: &str) -> Uuid {
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "page".to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(1),
                promote: None,
                sticky: None,
                fields: Some(serde_json::json!({})),
                stage_id: None,
                language: None,
                log: None,
            },
            &UserContext::administrator(author, vec!["administer site".to_string()]),
        )
        .await
        .expect("seed the page");
    let pool = app.db.clone();
    let id = item.id;
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

async fn exists(app: &TestApp, id: Uuid) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
        == 1
}

fn unique(prefix: &str) -> String {
    format!("{prefix} {}", &Uuid::now_v7().simple().to_string()[20..])
}

/// The author who may delete their own content gets the confirmation page,
/// and its form deletes the item and lands on the front page with the
/// message. The edit form links to the page.
#[test]
fn an_author_confirms_and_deletes_their_own_item() {
    run_test(async {
        let app = shared_app().await;
        let (author, cookies) = common::user_holding(
            app,
            "b157b_del_author",
            &[
                "access content",
                "edit own page content",
                "edit own content",
                "delete own page content",
                "delete own content",
            ],
        )
        .await;
        let title = unique("B157b delete");
        let id = seed_page(app, author, &title).await;

        let edit = get(app, &cookies, &format!("/item/{id}/edit")).await;
        assert_eq!(edit.status(), StatusCode::OK);
        assert!(
            body_string(edit)
                .await
                .contains(&format!(r#"href="/item/{id}/delete""#)),
            "the edit form links to the delete page"
        );

        let page = get(app, &cookies, &format!("/item/{id}/delete")).await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = body_string(page).await;
        assert!(html.contains(&format!("Are you sure you want to delete {title}?")));
        assert!(html.contains("This action cannot be undone."));
        assert!(exists(app, id).await, "a GET deletes nothing");

        let response = app
            .request_with_cookies(
                Request::post(format!("/item/{id}/delete"))
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", test_ip_for(&cookies))
                    .body(Body::from(delete_form_body(&html)))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), "/");
        assert!(!exists(app, id).await, "the confirmed delete removed it");
        let front = body_string(get(app, &cookies, "/").await).await;
        assert!(front.contains(&format!("{title} has been deleted.")));
    });
}

/// The confirmation page refuses whoever may not delete the item, and a post
/// without the form's token deletes nothing.
#[test]
fn the_delete_page_refuses_and_a_tokenless_post_deletes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let (author, author_cookies) = common::user_holding(
            app,
            "b157b_del_owner",
            &["access content", "delete own content"],
        )
        .await;
        let (_, other) = common::user_holding(app, "b157b_del_other", &["access content"]).await;
        let id = seed_page(app, author, &unique("B157b refuse")).await;
        let path = format!("/item/{id}/delete");

        let anonymous = get(app, "", &path).await;
        assert_ne!(anonymous.status(), StatusCode::OK, "anonymous");
        assert_eq!(
            get(app, &other, &path).await.status(),
            StatusCode::FORBIDDEN
        );

        let response = app
            .request_with_cookies(
                Request::post(path.as_str())
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", test_ip_for(&author_cookies))
                    .body(Body::from("op=Delete"))
                    .unwrap(),
                &author_cookies,
            )
            .await;
        assert!(!response.status().is_redirection(), "{}", response.status());
        assert!(exists(app, id).await, "no token, no delete");
    });
}

/// The JSON API still deletes with the header token and answers JSON.
#[test]
fn the_json_delete_is_unchanged() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b157b_del_json");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let admin = common::user_id_of(app, &name).await;
        let id = seed_page(app, admin, &unique("B157b json delete")).await;
        let html = body_string(get(app, &cookies, "/item/add/page").await).await;
        let marker = r#"<meta name="csrf-token" content=""#;
        let start = html.find(marker).unwrap() + marker.len();
        let token = &html[start..start + html[start..].find('"').unwrap()];
        let response = app
            .request_with_cookies(
                Request::post(format!("/item/{id}/delete"))
                    .header("X-CSRF-Token", token)
                    .header("x-forwarded-for", test_ip_for(&cookies))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = serde_json::from_str(&body_string(response).await).unwrap();
        assert_eq!(body["deleted"], true);
        assert!(!exists(app, id).await);
    });
}

/// An alias followed by an item task reaches the item's task page: the
/// imported `/node/96` alias makes `/node/96/delete` and `/node/96/edit`
/// work, as on the original site.
#[test]
fn an_alias_with_a_task_after_it_reaches_the_items_task() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b157b_del_alias");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let admin = common::user_id_of(app, &name).await;
        let id = seed_page(app, admin, &unique("B157b old link")).await;
        let item = app.state.items().load(id).await.unwrap().unwrap();
        let number = u32::from_str_radix(&Uuid::now_v7().simple().to_string()[24..30], 16).unwrap();
        let alias = format!("/node/{number}");
        app.state
            .aliases()
            .set_for_item(&item, &alias)
            .await
            .expect("set the alias");

        for task in ["delete", "edit", "revisions"] {
            let response = get(app, &cookies, &format!("{alias}/{task}")).await;
            assert_eq!(
                response.status(),
                StatusCode::TEMPORARY_REDIRECT,
                "{alias}/{task}"
            );
            assert_eq!(location(&response), format!("/item/{id}/{task}"));
        }
        assert_eq!(
            get(app, &cookies, &format!("{alias}/nothing"))
                .await
                .status(),
            StatusCode::NOT_FOUND
        );

        // To a visitor who may not see the item, the task address is as
        // missing as the alias: no redirect naming the item's id.
        sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(id);
        let response = get(app, "", &format!("{alias}/edit")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(!location(&response).contains(&id.to_string()));
    });
}
