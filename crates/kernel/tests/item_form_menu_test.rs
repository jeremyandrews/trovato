#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Menu settings on the item form (B157b: K-item-form-menu).
//!
//! The item forms had no menu settings, so a page could be put in the main
//! menu only from the menu admin, after it was saved. Drupal's node form has
//! "Provide a menu link" with a title and a parent. Every item form now has
//! them for whoever may edit the menus: checked, the save creates or updates a
//! link to the item that the site's main menu shows; unchecked, it removes it.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for};
use uuid::Uuid;

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("x-forwarded-for", test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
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

/// Open `form_uri` and post it with `fields` after its own tokens.
async fn submit(app: &TestApp, cookies: &str, form_uri: &str, fields: &str) -> StatusCode {
    let (status, html) = get(app, cookies, form_uri).await;
    assert_eq!(status, StatusCode::OK, "GET {form_uri}");
    assert!(
        html.contains(r#"name="menu_enabled""#),
        "{form_uri} has the menu settings"
    );
    let at = html.find(r#"name="_form_build_id""#).unwrap();
    let scoped = &html[html[..at].rfind("<form").unwrap()..];
    let body = format!(
        "_token={}&_form_build_id={}&_menu_rendered=1&{fields}",
        urlencoding::encode(&input_value(scoped, "_token").unwrap()),
        urlencoding::encode(&input_value(scoped, "_form_build_id").unwrap()),
    );
    app.request_with_cookies(
        Request::builder()
            .method("POST")
            .uri(form_uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", test_ip_for(cookies))
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
    .status()
}

async fn links_to(app: &TestApp, id: Uuid) -> Vec<(String, String, i32)> {
    sqlx::query_as("SELECT menu_name, title, weight FROM menu_link WHERE path = $1")
        .bind(format!("/item/{id}"))
        .fetch_all(&app.db)
        .await
        .unwrap()
}

fn forget(app: &TestApp, id: Uuid) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let path = format!("/item/{id}");
        let _ = sqlx::query("DELETE FROM menu_link WHERE path = $1")
            .bind(&path)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(&path)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    trovato_kernel::menu::invalidate_config_menus();
}

/// A page saved with "Provide a menu link" is in the main menu; the edit form
/// shows the link and changes it; unchecked, the link goes.
#[test]
fn the_item_form_puts_the_item_in_the_main_menu() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b157b_menu");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let tag = &Uuid::now_v7().simple().to_string()[20..];
        let title = format!("B157b menu {tag}");
        let link_title = format!("Menu {tag}");

        let status = submit(
            app,
            &cookies,
            "/item/add/page",
            &format!(
                "title={}&status=1&_status_rendered=1&menu_enabled=1&menu_title={}&menu_parent=main%3A&menu_weight=5",
                urlencoding::encode(&title),
                urlencoding::encode(&link_title)
            ),
        )
        .await;
        assert!(status.is_success() || status.is_redirection(), "{status}");
        let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE title = $1")
            .bind(&title)
            .fetch_one(&app.db)
            .await
            .unwrap();
        forget(app, id);
        assert_eq!(
            links_to(app, id).await,
            vec![("main".to_string(), link_title.clone(), 5)]
        );

        // The main menu shows it on the site.
        trovato_kernel::menu::invalidate_config_menus();
        let (_, front) = get(app, &cookies, "/").await;
        assert!(front.contains(&link_title), "the main menu shows the link");

        // The admin edit form shows the link and moves it to the footer.
        let edit = format!("/admin/content/{id}/edit");
        let (_, html) = get(app, &cookies, &edit).await;
        assert!(
            html.contains(&link_title),
            "the edit form shows the link title"
        );
        let renamed = format!("Footer {tag}");
        let status = submit(
            app,
            &cookies,
            &edit,
            &format!(
                "title={}&menu_enabled=1&menu_title={}&menu_parent=footer%3A&menu_weight=0",
                urlencoding::encode(&title),
                urlencoding::encode(&renamed)
            ),
        )
        .await;
        assert!(status.is_success() || status.is_redirection(), "{status}");
        assert_eq!(
            links_to(app, id).await,
            vec![("footer".to_string(), renamed, 0)],
            "one link, updated, not a second"
        );

        // A link under the item's own cannot become its parent: that would be
        // a cycle, which the menu admin refuses too.
        let own: Uuid = sqlx::query_scalar("SELECT id FROM menu_link WHERE path = $1")
            .bind(format!("/item/{id}"))
            .fetch_one(&app.db)
            .await
            .unwrap();
        let child = app
            .state
            .menu_links()
            .create(trovato_kernel::models::CreateMenuLink {
                menu_name: Some("footer".to_string()),
                path: format!("/b157b-child-{tag}"),
                title: format!("Child {tag}"),
                parent_id: Some(own),
                weight: None,
                hidden: None,
                plugin: None,
                stage_id: None,
            })
            .await
            .unwrap();
        let pool = app.db.clone();
        let child_id = child.id;
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM menu_link WHERE id = $1")
                .bind(child_id)
                .execute(&pool)
                .await;
        });
        let (_, html) = get(app, &cookies, &edit).await;
        assert!(
            !html.contains(&format!("footer:{child_id}")),
            "a link under the item's own is not offered as its parent"
        );
        let status = submit(
            app,
            &cookies,
            &edit,
            &format!(
                "title={}&menu_enabled=1&menu_title=x&menu_parent=footer%3A{child_id}",
                urlencoding::encode(&title)
            ),
        )
        .await;
        assert!(status.is_success() || status.is_redirection(), "{status}");
        let parent: Option<Uuid> =
            sqlx::query_scalar("SELECT parent_id FROM menu_link WHERE id = $1")
                .bind(own)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(parent, None, "no cycle written");
        sqlx::query("DELETE FROM menu_link WHERE id = $1")
            .bind(child_id)
            .execute(&app.db)
            .await
            .unwrap();

        // Unchecked, the link is removed.
        let status = submit(
            app,
            &cookies,
            &format!("/item/{id}/edit"),
            &format!("title={}&menu_title=x", urlencoding::encode(&title)),
        )
        .await;
        assert!(status.is_success() || status.is_redirection(), "{status}");
        assert!(links_to(app, id).await.is_empty());
    });
}

/// Without the menu permission there are no menu settings, and a posted
/// link is not written.
#[test]
fn an_author_without_the_menu_permission_gets_no_menu_settings() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies) = common::user_holding(
            app,
            "b157b_menu_author",
            &["access content", "create page content"],
        )
        .await;
        let (status, html) = get(app, &cookies, "/item/add/page").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!html.contains(r#"name="menu_enabled""#));

        let at = html.find(r#"name="_form_build_id""#).unwrap();
        let scoped = &html[html[..at].rfind("<form").unwrap()..];
        let title = format!(
            "B157b nomenu {}",
            &Uuid::now_v7().simple().to_string()[20..]
        );
        let body = format!(
            "_token={}&_form_build_id={}&title={}&_menu_rendered=1&menu_enabled=1&menu_parent=main%3A",
            urlencoding::encode(&input_value(scoped, "_token").unwrap()),
            urlencoding::encode(&input_value(scoped, "_form_build_id").unwrap()),
            urlencoding::encode(&title)
        );
        app.request_with_cookies(
            Request::post("/item/add/page")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", test_ip_for(&cookies))
                .body(Body::from(body))
                .unwrap(),
            &cookies,
        )
        .await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE title = $1")
            .bind(&title)
            .fetch_one(&app.db)
            .await
            .expect("the page saved");
        forget(app, id);
        assert!(links_to(app, id).await.is_empty(), "no link written");
    });
}
