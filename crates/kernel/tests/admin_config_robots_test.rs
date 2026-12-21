#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The "Search engines" section of `/admin/config/site` (B358): the custom
//! robots.txt text and the AI crawler toggles, previously settable only by
//! config import.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, hold_until_cleanup, run_test, shared_app};
use trovato_kernel::models::{RegistrationMode, SiteConfig};
use trovato_kernel::routes::sitemap::AI_CRAWLERS;

/// The site settings form changes site-wide settings; one test at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const PATH: &str = "/admin/config/site";

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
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

/// `_token`, `_form_build_id` and the fields the site settings form requires,
/// read straight from the database rather than scraped, so posting them back
/// unchanged never clobbers a value another test depends on.
async fn base_pairs(app: &TestApp, html: &str) -> String {
    // The site form carries the registration mode, which other tests write.
    common::USER_REGISTRATION.hold().await;
    let at = html
        .find(r#"action="/admin/config/site""#)
        .expect("the site settings form");
    let scoped = &html[html[..at].rfind("<form").unwrap()..];
    let scoped = &scoped[..scoped.find("</form>").unwrap()];
    let site_name = SiteConfig::site_name(&app.db).await.unwrap();
    let site_mail = SiteConfig::site_mail(&app.db).await.unwrap();
    let site_mail = if site_mail.is_empty() {
        "site@example.com".to_string()
    } else {
        site_mail
    };
    let front_page = SiteConfig::front_page(&app.db)
        .await
        .unwrap()
        .unwrap_or_default();
    let items_per_page = SiteConfig::get(&app.db, "items_per_page")
        .await
        .unwrap()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "10".to_string());
    let registration_mode = RegistrationMode::load(&app.db).await.as_str().to_string();
    format!(
        "_token={}&_form_build_id={}&site_name={}&site_mail={}&front_page={}&items_per_page={}&registration_mode={}",
        urlencoding::encode(&input_value(scoped, "_token").unwrap()),
        urlencoding::encode(&input_value(scoped, "_form_build_id").unwrap()),
        urlencoding::encode(&site_name),
        urlencoding::encode(&site_mail),
        urlencoding::encode(&front_page),
        urlencoding::encode(&items_per_page),
        urlencoding::encode(&registration_mode),
    )
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> axum::response::Response {
    app.request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await
}

async fn post_form(app: &TestApp, cookies: &str, body: String) -> axum::response::Response {
    app.request_with_cookies(
        Request::builder()
            .method("POST")
            .uri(PATH)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

async fn admin_cookies(app: &TestApp) -> String {
    let name = common::username("b358sitesettings");
    app.create_and_login_admin(
        &name,
        "correct-horse-battery-staple",
        &format!("{name}@test.local"),
    )
    .await
}

/// Restore `robots_txt_custom`, every `AI_CRAWLERS` key, and every other key
/// the site settings form saves, to what they held before the test.
///
/// The site settings form saves `registration_mode` through
/// `RegistrationMode::save`, which deletes the legacy
/// `allow_user_registration` boolean unconditionally, even when the posted
/// mode is the one already stored: posting the form once is a one-way
/// migration off the legacy boolean. Another test file relies on that
/// boolean still deciding registration with no explicit mode set, so both
/// registration keys are snapshotted and put back exactly as they were,
/// present or absent, not only `robots_txt_custom` and the crawler flags this
/// file means to change.
async fn restore_robots_settings_on_exit(app: &TestApp) {
    let mut before: Vec<(&'static str, Option<serde_json::Value>)> = Vec::new();
    for (_, key) in AI_CRAWLERS {
        before.push((key, SiteConfig::get(&app.db, key).await.unwrap()));
    }
    // Every other key the site form writes, as well: a POST that leaves the
    // slogan or a checkbox out saves the empty value or `false`.
    for key in [
        "robots_txt_custom",
        "user_registration",
        "allow_user_registration",
        "site_name",
        "site_slogan",
        "site_mail",
        "site_front_page",
        "items_per_page",
        "notify_admin_on_register",
        trovato_kernel::update_status::UPDATE_CHECK_KEY,
        trovato_kernel::content::view_counter::SETTING_KEY,
    ] {
        before.push((key, SiteConfig::get(&app.db, key).await.unwrap()));
    }
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for (key, value) in before {
            match value {
                Some(v) => {
                    let _ = SiteConfig::set(&db, key, v).await;
                }
                None => {
                    let _ = SiteConfig::delete(&db, key).await;
                }
            }
        }
    });
}

/// The custom robots.txt text saves through the form and is served at
/// `/robots.txt`; toggling a crawler checkbox changes it too.
#[test]
fn the_form_saves_custom_text_and_crawler_toggles_and_robots_txt_serves_them() {
    run_test(async {
        hold_until_cleanup(SERIAL.lock().await);
        let app = shared_app().await;
        common::hold_across_processes(&app.db, "site_config:robots_and_crawlers").await;
        restore_robots_settings_on_exit(app).await;
        let cookies = admin_cookies(app).await;

        let html = body_string(get(app, &cookies, PATH).await).await;
        let pairs = base_pairs(app, &html).await;

        let custom = "User-agent: Nosy\nDisallow: /private";
        let status = post_form(
            app,
            &cookies,
            format!(
                "{pairs}&robots_txt_custom={}&gptbot_blocked=1",
                urlencoding::encode(custom)
            ),
        )
        .await
        .status();
        assert!(status.is_redirection(), "{status}");

        let robots = body_string(get(app, "", "/robots.txt").await).await;
        assert!(robots.contains(custom), "got {robots}");
        assert!(
            robots.contains("User-agent: GPTBot\nDisallow: /"),
            "got {robots}"
        );
        assert!(
            !robots.contains("ClaudeBot"),
            "an unchecked crawler must not appear: {robots}"
        );

        // The settings screen itself shows what was saved.
        let html = body_string(get(app, &cookies, PATH).await).await;
        assert!(html.contains("Nosy"), "the saved text must redisplay");

        // Unchecking removes the block.
        let pairs = base_pairs(app, &html).await;
        let status = post_form(app, &cookies, format!("{pairs}&robots_txt_custom="))
            .await
            .status();
        assert!(status.is_redirection());
        let robots = body_string(get(app, "", "/robots.txt").await).await;
        assert!(!robots.contains("GPTBot"), "got {robots}");
        assert!(!robots.contains("Nosy"), "got {robots}");
    });
}

/// More than 8 KiB of custom text is refused, with a field error, and
/// nothing is saved.
#[test]
fn custom_text_over_8kib_is_refused() {
    run_test(async {
        hold_until_cleanup(SERIAL.lock().await);
        let app = shared_app().await;
        common::hold_across_processes(&app.db, "site_config:robots_and_crawlers").await;
        restore_robots_settings_on_exit(app).await;
        let cookies = admin_cookies(app).await;

        let before = SiteConfig::get(&app.db, "robots_txt_custom").await.unwrap();

        let html = body_string(get(app, &cookies, PATH).await).await;
        let pairs = base_pairs(app, &html).await;
        let too_long = "a".repeat(8193);
        let response = post_form(
            app,
            &cookies,
            format!("{pairs}&robots_txt_custom={too_long}"),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "refused with the form, not a redirect"
        );
        let html = body_string(response).await;
        assert!(
            html.contains("8 KiB"),
            "the field error must say so, got the page"
        );

        assert_eq!(
            SiteConfig::get(&app.db, "robots_txt_custom").await.unwrap(),
            before,
            "an over-length submission must not be saved"
        );
    });
}

/// A control character other than newline or tab is refused; nothing is
/// saved.
#[test]
fn a_control_character_is_refused() {
    run_test(async {
        hold_until_cleanup(SERIAL.lock().await);
        let app = shared_app().await;
        common::hold_across_processes(&app.db, "site_config:robots_and_crawlers").await;
        restore_robots_settings_on_exit(app).await;
        let cookies = admin_cookies(app).await;

        let before = SiteConfig::get(&app.db, "robots_txt_custom").await.unwrap();

        let html = body_string(get(app, &cookies, PATH).await).await;
        let pairs = base_pairs(app, &html).await;
        // A NUL byte, percent-encoded.
        let response = post_form(
            app,
            &cookies,
            format!("{pairs}&robots_txt_custom=bad%00text"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_string(response).await;
        assert!(
            html.contains("control characters"),
            "the field error must name the problem, got the page"
        );

        assert_eq!(
            SiteConfig::get(&app.db, "robots_txt_custom").await.unwrap(),
            before,
            "a submission with a control character must not be saved"
        );
    });
}
