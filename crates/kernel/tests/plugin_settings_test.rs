#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `/admin/plugins/{name}/settings` (B358): a plugin's declared settings get
//! an admin screen in place of config import only.
//!
//! `trovato_captcha` declares one setting, `turnstile_secret_key`, of type
//! `secret`, so it is the fixture: enabling it is cheap (no tables, no
//! migrations), and its one setting exercises the secret path end to end.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, hold_until_cleanup, run_test, username};
use trovato_kernel::models::SiteConfig;

const SECRET_KEY: &str = "plugin.trovato_captcha.turnstile_secret_key";

/// Every test here shares `trovato_captcha`'s enabled state and its one
/// stored setting; one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The stored secret is site wide, and `human_check_slot_test` runs
/// `trovato_captcha` on it under the same name, in another process.
static CAPTCHA_SETTINGS: common::SiteLock = common::SiteLock::new("trovato_captcha_settings");

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// A dedicated app whose `plugins_dirs` points at the real `plugins/`
/// directory, so plugin manifests (and the settings they declare) are
/// discoverable — the shared app's default `./plugins` resolves against
/// `crates/kernel/`, which has none.
fn settings_app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let root = common::project_root();
                common::boot_with_plugins_enabled(
                    &["trovato_captcha", "trovato_cdn_purge_cloudflare"],
                    |config| {
                        config.templates_dirs = vec![root.join("templates")];
                        config.plugins_dirs = vec![root.join("plugins")];
                    },
                )
                .await
            })
        })
        .join()
        .expect("settings app init thread panicked")
    })
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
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

/// `_token` and `_form_build_id` of the settings form on `html`.
fn csrf_pairs(html: &str) -> String {
    // The settings form is the first with a build id: the stage indicator's
    // switch form, above it on every admin page (B431), has a token only.
    let built = html
        .find(r#"name="_form_build_id""#)
        .expect("the settings form carries a build id");
    let at = html[..built]
        .rfind(r#"name="_token""#)
        .expect("the settings form carries a CSRF token");
    let scoped = &html[html[..at].rfind("<form").unwrap()..];
    let scoped = &scoped[..scoped.find("</form>").unwrap()];
    format!(
        "_token={}&_form_build_id={}",
        urlencoding::encode(&input_value(scoped, "_token").unwrap()),
        urlencoding::encode(&input_value(scoped, "_form_build_id").unwrap()),
    )
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> axum::response::Response {
    app.request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await
}

async fn post_form(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    body: String,
) -> axum::response::Response {
    app.request_with_cookies(
        Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

async fn admin(app: &TestApp, prefix: &str) -> String {
    let name = username(prefix);
    app.create_and_login_admin(
        &name,
        "correct-horse-battery-staple",
        &format!("{name}@test.local"),
    )
    .await
}

async fn stored_secret(app: &TestApp) -> Option<serde_json::Value> {
    SiteConfig::get(&app.db, SECRET_KEY).await.unwrap()
}

/// Hold the captcha settings, and restore whatever `SECRET_KEY` held before a
/// test, after it ends.
async fn clear_secret_on_exit(app: &TestApp) {
    CAPTCHA_SETTINGS.hold().await;
    let before = SiteConfig::get(&app.db, SECRET_KEY).await.unwrap();
    let db = app.db.clone();
    defer_cleanup(move || async move {
        match before {
            Some(value) => {
                let _ = SiteConfig::set(&db, SECRET_KEY, value).await;
            }
            None => {
                let _ = SiteConfig::delete(&db, SECRET_KEY).await;
            }
        }
    });
}

const PATH: &str = "/admin/plugins/trovato_captcha/settings";

/// The screen serves for an administrator once the plugin is enabled, and
/// not before.
#[test]
fn the_settings_screen_serves_an_administrator_once_the_plugin_is_declared_and_enabled() {
    run_test(async {
        hold_until_cleanup(SERIAL.lock().await);
        let app = settings_app();
        let cookies = admin(app, "b358capadmin").await;

        app.ensure_plugin_enabled("trovato_captcha").await;
        let response = get(app, &cookies, PATH).await;
        assert_eq!(response.status(), StatusCode::OK, "{PATH} must serve");
    });
}

/// A plugin with no `[config.settings]`, or one not enabled, 404s rather
/// than showing an empty or broken screen.
#[test]
fn a_plugin_with_no_settings_or_not_enabled_404s() {
    run_test(async {
        hold_until_cleanup(SERIAL.lock().await);
        let app = settings_app();
        let cookies = admin(app, "b358cap404").await;

        // `trovato_blog` is a real, usually-enabled plugin with no
        // [config.settings] of its own.
        app.ensure_plugin_enabled("trovato_blog").await;
        let response = get(app, &cookies, "/admin/plugins/trovato_blog/settings").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // A name no plugin uses.
        let response = get(app, &cookies, "/admin/plugins/not_a_real_plugin/settings").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // Declares a setting, but is not enabled on this server.
        app.state.set_plugin_enabled("trovato_captcha", false);
        let response = get(app, &cookies, PATH).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        // Restore it for tests that follow in this shared app.
        app.state.set_plugin_enabled("trovato_captcha", true);
    });
}

/// Anonymous is refused, never served the screen.
#[test]
fn the_settings_screen_refuses_an_anonymous_visitor() {
    run_test(async {
        hold_until_cleanup(SERIAL.lock().await);
        let app = settings_app();
        app.ensure_plugin_enabled("trovato_captcha").await;

        let response = get(app, "", PATH).await;
        assert_ne!(response.status(), StatusCode::OK);
    });
}

/// The stored secret never appears in the GET response, before or after it
/// is set; the screen shows only whether one is set.
#[test]
fn a_secret_setting_never_renders_its_value() {
    run_test(async {
        hold_until_cleanup(SERIAL.lock().await);
        let app = settings_app();
        clear_secret_on_exit(app).await;
        app.ensure_plugin_enabled("trovato_captcha").await;
        let cookies = admin(app, "b358capsecret").await;

        let secret = format!("turnstile-{}", uuid::Uuid::now_v7().simple());
        SiteConfig::set(&app.db, SECRET_KEY, serde_json::json!(secret))
            .await
            .unwrap();

        let response = get(app, &cookies, PATH).await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_string(response).await;
        assert!(
            !html.contains(&secret),
            "the stored secret must never appear in the settings screen"
        );
        assert!(
            html.contains(r#"<p class="description">Set</p>"#),
            "the screen must say the secret is set, got {html}"
        );
    });
}

/// Submitting the secret field empty, with no Clear, keeps the stored value;
/// the Clear checkbox removes it; a non-empty submission sets a new one.
#[test]
fn empty_keeps_clear_removes_a_value_sets() {
    run_test(async {
        hold_until_cleanup(SERIAL.lock().await);
        let app = settings_app();
        clear_secret_on_exit(app).await;
        app.ensure_plugin_enabled("trovato_captcha").await;
        let cookies = admin(app, "b358capkeep").await;

        let original = format!("turnstile-{}", uuid::Uuid::now_v7().simple());
        SiteConfig::set(&app.db, SECRET_KEY, serde_json::json!(original.clone()))
            .await
            .unwrap();

        // Empty submit, no Clear: the stored value survives.
        let html = body_string(get(app, &cookies, PATH).await).await;
        let pairs = csrf_pairs(&html);
        let status = post_form(
            app,
            &cookies,
            PATH,
            format!("{pairs}&turnstile_secret_key="),
        )
        .await
        .status();
        assert!(status.is_redirection(), "{status}");
        assert_eq!(
            stored_secret(app).await,
            Some(serde_json::json!(original)),
            "an empty submission with no Clear keeps the stored secret"
        );

        // A new value replaces it.
        let html = body_string(get(app, &cookies, PATH).await).await;
        let pairs = csrf_pairs(&html);
        let updated = format!("turnstile-{}", uuid::Uuid::now_v7().simple());
        post_form(
            app,
            &cookies,
            PATH,
            format!("{pairs}&turnstile_secret_key={updated}"),
        )
        .await;
        assert_eq!(stored_secret(app).await, Some(serde_json::json!(updated)));

        // Clear removes it.
        let html = body_string(get(app, &cookies, PATH).await).await;
        let pairs = csrf_pairs(&html);
        post_form(
            app,
            &cookies,
            PATH,
            format!("{pairs}&turnstile_secret_key=&turnstile_secret_key.clear=1"),
        )
        .await;
        assert_eq!(stored_secret(app).await, None, "Clear must remove it");
    });
}

/// An undeclared key in the posted body is refused and nothing is written:
/// only `plugin.trovato_captcha.turnstile_secret_key` is ever read or written
/// by this screen.
#[test]
fn an_undeclared_posted_key_is_refused_and_nothing_written() {
    run_test(async {
        hold_until_cleanup(SERIAL.lock().await);
        let app = settings_app();
        clear_secret_on_exit(app).await;
        app.ensure_plugin_enabled("trovato_captcha").await;
        let cookies = admin(app, "b358capundeclared").await;
        SiteConfig::delete(&app.db, SECRET_KEY).await.unwrap();

        let html = body_string(get(app, &cookies, PATH).await).await;
        let pairs = csrf_pairs(&html);
        let response = post_form(
            app,
            &cookies,
            PATH,
            format!(
                "{pairs}&turnstile_secret_key=newvalue&not_a_declared_setting=sneaky&plugin.trovato_captcha.other=sneaky2"
            ),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "an undeclared key redisplays the form with an error"
        );
        assert_eq!(
            stored_secret(app).await,
            None,
            "nothing is written when the submission is refused"
        );

        let undeclared: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT value FROM site_config WHERE key = 'plugin.trovato_captcha.other'",
        )
        .fetch_optional(&app.db)
        .await
        .unwrap();
        assert!(
            undeclared.is_none(),
            "an undeclared key must never be written"
        );
    });
}

const CF_PATH: &str = "/admin/plugins/trovato_cdn_purge_cloudflare/settings";
const CF_ZONE_KEY: &str = "plugin.trovato_cdn_purge_cloudflare.zone_id";

/// Put `CF_ZONE_KEY` back as it was, after a test.
async fn restore_zone_on_exit(app: &TestApp) {
    let before = SiteConfig::get(&app.db, CF_ZONE_KEY).await.unwrap();
    let db = app.db.clone();
    defer_cleanup(move || async move {
        match before {
            Some(value) => {
                let _ = SiteConfig::set(&db, CF_ZONE_KEY, value).await;
            }
            None => {
                let _ = SiteConfig::delete(&db, CF_ZONE_KEY).await;
            }
        }
    });
}

/// A `text` setting is checked on the server against its length (255 by
/// default) whatever the client sends: a refused value redisplays the form
/// with a field error and saves nothing; a valid one saves.
#[test]
fn a_text_setting_is_validated_on_the_server() {
    run_test(async {
        hold_until_cleanup(SERIAL.lock().await);
        let app = settings_app();
        restore_zone_on_exit(app).await;
        app.ensure_plugin_enabled("trovato_cdn_purge_cloudflare")
            .await;
        let cookies = admin(app, "b358cfzone").await;

        let html = body_string(get(app, &cookies, CF_PATH).await).await;
        let pairs = csrf_pairs(&html);
        let too_long = "z".repeat(300);
        let response = post_form(
            app,
            &cookies,
            CF_PATH,
            format!("{pairs}&zone_id={too_long}"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "redisplays the form");
        let html = body_string(response).await;
        assert!(html.contains("at most 255 characters"), "got {html}");
        assert_ne!(
            SiteConfig::get(&app.db, CF_ZONE_KEY).await.unwrap(),
            Some(serde_json::json!(too_long)),
            "a refused value must not be saved"
        );

        let html = body_string(get(app, &cookies, CF_PATH).await).await;
        let pairs = csrf_pairs(&html);
        let response = post_form(app, &cookies, CF_PATH, format!("{pairs}&zone_id=zone123")).await;
        assert!(response.status().is_redirection(), "{}", response.status());
        assert_eq!(
            SiteConfig::get(&app.db, CF_ZONE_KEY).await.unwrap(),
            Some(serde_json::json!("zone123"))
        );
    });
}
