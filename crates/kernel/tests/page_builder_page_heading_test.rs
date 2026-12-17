#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B539 (K5, K8): a page builder page whose Hero is the page heading draws one
//! `<h1>` and the `full` lens leaves out its own title heading; a page without
//! one is drawn as before; an accordion's ids and ARIA survive the sanitizer
//! with the page builder prefix.
//!
//! Requires Postgres and Redis (the shared `TestApp`).

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::config_storage::{ConfigEntity, ConfigItem};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

/// The probe type, removed with its items when the test ends. Each test owns
/// its own, so one finishing never removes another's.
async fn put_type(app: &TestApp, item_type: &'static str) {
    // A fixed type name: two processes of the test take turns on it, or one
    // removes it from under the other.
    common::hold_across_processes(&app.db, item_type).await;
    app.cleanup_content_type_on_exit(item_type);
    let pool = app.db.clone();
    // Registered second so it runs first: the type cannot go while items of
    // it exist.
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(item_type)
            .execute(&pool)
            .await;
    });
    let fields = [FieldDefinition::new("field_layout", FieldType::PageBuilder).label("Layout")];
    let settings = json!({ "fields": serde_json::to_value(fields).unwrap() });
    app.state
        .content_types()
        .replace(item_type, "Heading probe", None, settings)
        .await
        .expect("create the content type");
}

/// Save a published item with `layout`, removed when the test ends.
async fn put_page(app: &TestApp, item_type: &str, title: &str, layout: Value) -> Uuid {
    let id = Uuid::now_v7();
    let pool = app.db.clone();
    let items = app.state.items().clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
        items.invalidate(id);
    });
    app.state
        .config_storage()
        .save(&ConfigEntity::Item(ConfigItem {
            id,
            item_type: item_type.to_string(),
            title: title.to_string(),
            language: "en".to_string(),
            status: 1,
            fields: json!({ "field_layout": layout }),
            promote: false,
            sticky: false,
            created: 1_773_480_413,
            changed: 1_773_480_413,
            comment_mode: None,
        }))
        .await
        .expect("save the item");
    app.state.items().invalidate(id);
    id
}

/// GET `/item/{id}` anonymously: the status and body.
async fn view(app: &TestApp, id: Uuid) -> (StatusCode, String) {
    let request = Request::get(format!("/item/{id}"))
        .header("x-forwarded-for", common::test_ip_for("b539-heading"))
        .body(Body::empty())
        .unwrap();
    let response = app.request_with_cookies(request, "").await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The item's `<article>`, so the site chrome's own headings do not count.
fn article(html: &str) -> &str {
    let start = html
        .find("<article class=\"item item--")
        .expect("an item article");
    let end = html[start..].find("</article>").expect("its end") + start;
    &html[start..end]
}

#[test]
fn a_hero_at_level_one_is_the_pages_only_h1() {
    run_test(async {
        let app = shared_app().await;
        put_type(app, "b539_h1_hero").await;
        let id = put_page(
            app,
            "b539_h1_hero",
            "Landing title",
            json!({ "root": {}, "content": [
                { "type": "Hero", "props": { "title": "The real heading", "headingLevel": 1 } },
                { "type": "TextBlock", "props": { "content": "Body text" } }
            ] }),
        )
        .await;
        let (status, html) = view(app, id).await;
        assert_eq!(status, StatusCode::OK);
        let article = article(&html);
        assert_eq!(article.matches("<h1").count(), 1, "{article}");
        assert!(article.contains("The real heading"), "{article}");
        assert!(!article.contains("item__title"), "{article}");
    });
}

#[test]
fn a_page_without_a_level_one_component_keeps_the_title_heading() {
    run_test(async {
        let app = shared_app().await;
        put_type(app, "b539_h1_plain").await;
        let id = put_page(
            app,
            "b539_h1_plain",
            "Plain title",
            json!({ "root": {}, "content": [
                { "type": "Hero", "props": { "title": "A band", "headingLevel": 2 } }
            ] }),
        )
        .await;
        let (status, html) = view(app, id).await;
        assert_eq!(status, StatusCode::OK);
        let article = article(&html);
        assert_eq!(article.matches("<h1").count(), 1, "{article}");
        assert!(
            article.contains(r#"<h1 class="item__title">Plain title</h1>"#),
            "{article}"
        );
    });
}

#[test]
fn an_accordion_keeps_prefixed_ids_and_aria_on_the_item_page() {
    run_test(async {
        let app = shared_app().await;
        put_type(app, "b539_h1_faq").await;
        let id = put_page(
            app,
            "b539_h1_faq",
            "FAQ",
            json!({ "root": {}, "content": [
                { "type": "Accordion", "props": { "items": [
                    { "title": "One", "content": "Answer one." }
                ] } }
            ] }),
        )
        .await;
        let (status, html) = view(app, id).await;
        assert_eq!(status, StatusCode::OK);
        let article = article(&html);
        assert!(article.contains(r#"id="pb-accordion-"#), "{article}");
        let at = article
            .find(r#"aria-controls=""#)
            .expect("aria-controls kept");
        let target = &article[at + r#"aria-controls=""#.len()..];
        let target = &target[..target.find('"').unwrap()];
        assert!(target.starts_with("pb-"), "{target}");
        assert!(article.contains(&format!(r#"id="{target}""#)), "{article}");
        assert!(!article.contains("display-pb-"), "{article}");
    });
}
