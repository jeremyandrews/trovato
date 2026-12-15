#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B380a: the "Files and uploads" settings page, `/admin/config/media`.
//!
//! It shows the saved image metadata choice, saves a change, shows the saved
//! choice after a reload, and is closed to anyone without the permission.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{defer_cleanup, run_test, shared_app};
use trovato_kernel::models::SiteConfig;

const KEYS: [&str; 2] = ["file_metadata_policy", "file_metadata_keep_location"];

async fn get(app: &common::TestApp, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get("/admin/config/media")
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The `<input>` tags named `name` on the page.
fn inputs<'a>(html: &'a str, name: &str) -> Vec<&'a str> {
    let needle = format!(r#"name="{name}""#);
    let mut found = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find(&needle) {
        let start = rest[..at].rfind('<').unwrap();
        let end = at + rest[at..].find('>').unwrap();
        found.push(&rest[start..=end]);
        rest = &rest[end..];
    }
    found
}

fn checked_radio(html: &str) -> Option<String> {
    inputs(html, "file_metadata_policy")
        .into_iter()
        .filter(|tag| tag.contains("checked"))
        .find_map(|tag| {
            let at = tag.find(r#"value=""#)? + 7;
            Some(tag[at..at + tag[at..].find('"')?].to_string())
        })
}

fn location_checked(html: &str) -> bool {
    inputs(html, "file_metadata_keep_location")
        .into_iter()
        .any(|tag| tag.contains("type=\"checkbox\"") && tag.contains("checked"))
}

#[test]
fn the_page_saves_and_shows_the_metadata_choice() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new("file_metadata_policy");
        TURN.hold().await;
        let app = shared_app().await;
        for key in KEYS {
            let previous = SiteConfig::get(&app.db, key).await.unwrap();
            let db = app.db.clone();
            defer_cleanup(move || async move {
                match previous {
                    Some(v) => SiteConfig::set(&db, key, v).await.unwrap(),
                    None => {
                        SiteConfig::delete(&db, key).await.unwrap();
                    }
                }
            });
            SiteConfig::delete(&app.db, key).await.unwrap();
        }
        let name = common::username("b380a_page");
        let cookies = app
            .create_and_login_admin(&name, "Media-Page-Pass-1", &format!("{name}@example.test"))
            .await;

        // Defaults: strip, location off, and the help names what is removed.
        let (status, html) = get(app, &cookies).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(checked_radio(&html).as_deref(), Some("strip"));
        assert!(!location_checked(&html));
        assert!(html.contains("Image metadata") && html.contains("GPS"));

        // Save "always keep", location off.
        let fields = common::form_fields(&html, "media_settings_form");
        let response = app
            .request_with_cookies(
                Request::post("/admin/config/media")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!("{fields}&file_metadata_policy=keep")))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(response.status().is_redirection(), "{}", response.status());
        let (_, html) = get(app, &cookies).await;
        assert_eq!(checked_radio(&html).as_deref(), Some("keep"));
        assert!(!location_checked(&html));
        assert_eq!(
            SiteConfig::get(&app.db, "file_metadata_policy")
                .await
                .unwrap(),
            Some(serde_json::json!("keep"))
        );
        assert_eq!(
            SiteConfig::get(&app.db, "file_metadata_keep_location")
                .await
                .unwrap(),
            Some(serde_json::json!(false))
        );

        // And again with the location kept.
        let fields = common::form_fields(&html, "media_settings_form");
        let response = app
            .request_with_cookies(
                Request::post("/admin/config/media")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "{fields}&file_metadata_policy=keep&file_metadata_keep_location=1"
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(response.status().is_redirection());
        let (_, html) = get(app, &cookies).await;
        assert!(location_checked(&html));
    });
}

#[test]
fn the_page_is_closed_to_visitors_and_ordinary_users() {
    run_test(async {
        let app = shared_app().await;
        let anonymous = app
            .request(
                Request::get("/admin/config/media")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_ne!(anonymous.status(), StatusCode::OK);
        let name = common::username("b380a_user");
        let cookies = app
            .create_and_login_user(&name, "Media-User-Pass-1", &format!("{name}@example.test"))
            .await;
        let (status, _) = get(app, &cookies).await;
        assert_ne!(status, StatusCode::OK);
    });
}
