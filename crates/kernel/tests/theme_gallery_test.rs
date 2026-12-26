#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Themes part (k) and part (l), first half: the gallery at
//! `/admin/appearance`, `/admin/appearance/customise`, and the private preview
//! (`/admin/appearance/preview`, `/_theme/preview`, `/_theme/preview.css`), for
//! a site's owner (`docs/design/themes.md`, "Picking and customising (parts
//! (k) and (l))").
//!
//! Fixture themes: `tests/fixtures/themes/lakeside` and
//! `tests/fixtures/bg27b_themes` (`harbour` has two palettes, `cove` is
//! `extra_only`), and `tests/fixtures/bg101_themes/promo`, which declares a
//! `promo` region the others do not. The Type, Layout and Header groups are
//! read on the themes of `themes/`, whose options differ.
//!
//! Requires Postgres + Redis. Builds its own app in `host` resolution mode.

mod common;
#[path = "common/route_walk.rs"]
mod route_walk;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::{Value, json};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::SiteConfig;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::theme::choice::{self, Writer};
use trovato_kernel::theme::compile::{SheetPalette, compile};
use trovato_kernel::theme::registry;
use trovato_kernel::theme::settings::ThemeSettings;
use uuid::Uuid;

const NETWORK_HOST: &str = "network.theme-gallery-test.invalid";
const BASE_DOMAIN: &str = "theme-gallery-test.invalid";
const DOMAIN_CHECK_SECRET: &str = "theme-gallery-test-domain-check-secret-0123456789";
const PASSWORD: &str = "test-password-123";

const GALLERY: &str = "/admin/appearance";
const USE: &str = "/admin/appearance/use";
const CUSTOMISE: &str = "/admin/appearance/customise";
const PREVIEW: &str = "/admin/appearance/preview";
const PREVIEW_PAGE: &str = "/_theme/preview";
const PREVIEW_SHEET: &str = "/_theme/preview.css";
/// Unsaved settings for `harbour` that differ from its defaults in palette and
/// scheme.
const DARK_BURRASCA: &str = "theme=harbour&palette=burrasca&accent=&scheme=dark";

/// The theme keys' turn, under the name every theme test takes for them
/// (`take_turn`).
static THEME_KEYS: common::SiteLock = common::SiteLock::new("theme_test:site_config_theme_keys");
static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let root = common::project_root();
                TestApp::with_config(|config| {
                    config.templates_dirs = vec![root.join("templates")];
                    config.themes_dirs = vec![
                        root.join("crates/kernel/tests/fixtures/themes"),
                        root.join("crates/kernel/tests/fixtures/bg27b_themes"),
                        root.join("crates/kernel/tests/fixtures/bg101_themes"),
                        root.join("themes"),
                    ];
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.runtime.domain_check_secret = Some(DOMAIN_CHECK_SECRET.to_string());
                })
                .await
            })
        })
        .join()
        .expect("theme gallery test app init thread panicked")
    })
}

/// A site's owner signed in on the site's host, and the site.
struct Blog {
    host: String,
    tenant: Uuid,
    owner: String,
    cookies: String,
}

/// Hold the theme keys shared, in this process and across processes, then
/// read them into this app.
///
/// The network keys (`themes_offered` and the rest) are shared with the other
/// theme tests, which change them alone under this name. No test here writes
/// them: each writes only its own site's keys (`theme_default`,
/// `theme_settings.*`, `themes_extra`, `site_front_page`). Every reload
/// reads all sites' theme rows into the shared map, so a test does read the
/// rows of the others, but it asserts only on its own site, and another
/// site's rows never change how its own site resolves. So a test here needs
/// only the network keys to stay still for its turn, and the tests of this
/// file run beside each other instead of queueing behind one exclusive turn.
/// The reload runs under the kernel's own `lock_applying`, as every theme
/// write here does, so one test's reload never undoes another's write.
async fn take_turn(app: &'static TestApp) {
    THEME_KEYS.hold_shared().await;
    registry::load_active(&app.db, app.state.theme()).await;
}

async fn sign_in(app: &TestApp, host: &str, name: &str) -> String {
    app.put_account_on_host(name, host).await;
    app.state.lockout().clear_all(name).await.ok();
    let ip = common::test_ip_for(name);
    app.state.rate_limiter().reset("login", &ip).await.ok();
    let response = app
        .request(
            Request::post("/user/login/json")
                .header(header::HOST, host)
                .header("content-type", "application/json")
                .header("x-forwarded-for", &ip)
                .body(Body::from(
                    json!({ "username": name, "password": PASSWORD }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "sign in on {host}");
    extract_cookies(&response)
}

/// A site through the production service with its owner signed in; both go
/// when the test ends.
async fn blog(app: &'static TestApp, label: &str) -> Blog {
    let suffix = &Uuid::now_v7().simple().to_string()[16..];
    let machine = format!("{label}-{suffix}");
    let owner = format!("bg27ka-{label}-{suffix}");
    app.create_test_user(&owner, PASSWORD, &format!("{owner}@example.com"))
        .await;
    let owner_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&owner)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine,
        owner_id,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    let (db, name) = (app.db.clone(), owner.clone());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        let _ = sqlx::query("DELETE FROM users WHERE name = $1 OR tenant_id = $2")
            .bind(&name)
            .bind(tenant)
            .execute(&db)
            .await;
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(tenant) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let cookies = sign_in(app, &host, &owner).await;
    Blog {
        host,
        tenant,
        owner,
        cookies,
    }
}

async fn send(
    app: &TestApp,
    host: &str,
    cookies: &str,
    request: axum::http::request::Builder,
    body: String,
) -> (StatusCode, Option<String>, String) {
    let (status, headers, body) = exchange(app, host, cookies, request, body).await;
    let location = headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (status, location, body)
}

async fn exchange(
    app: &TestApp,
    host: &str,
    cookies: &str,
    request: axum::http::request::Builder,
    body: String,
) -> (StatusCode, HeaderMap, String) {
    let response = app
        .request_with_cookies(
            request
                .header(header::HOST, host)
                .header("accept", "text/html")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes)
            .replace("&#x2F;", "/")
            .replace("&#x27;", "'"),
    )
}

async fn get(app: &TestApp, b: &Blog, path: &str) -> (StatusCode, String) {
    let (status, _, html) = send(app, &b.host, &b.cookies, Request::get(path), String::new()).await;
    (status, html)
}

/// The value of the hidden input `name`: what a browser posts back.
fn hidden(html: &str, name: &str) -> String {
    let marker = format!("name=\"{name}\" value=\"");
    let from = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no hidden input {name}"))
        + marker.len();
    html[from..from + html[from..].find('"').unwrap()].to_string()
}

/// Open `page` and post `fields` to `action` with its token.
async fn press(
    app: &TestApp,
    b: &Blog,
    page: &str,
    action: &str,
    fields: &str,
) -> (StatusCode, Option<String>, String) {
    let (status, html) = get(app, b, page).await;
    assert_eq!(status, StatusCode::OK, "{page}: {html}");
    // The form pipeline's forms carry a build id; the gallery's own does not.
    let build = if html.contains("name=\"_form_build_id\"") {
        format!("&_form_build_id={}", hidden(&html, "_form_build_id"))
    } else {
        String::new()
    };
    let body = format!(
        "_token={}{build}&{fields}",
        urlencoding::encode(&hidden(&html, "_token"))
    );
    send(app, &b.host, &b.cookies, Request::post(action), body).await
}

async fn stored(app: &TestApp, tenant: Uuid, key: &str) -> Option<Value> {
    SiteConfig::get_own_for_tenant(&app.db, key, tenant)
        .await
        .unwrap()
}

fn cards(html: &str) -> Vec<String> {
    html.split("data-theme=\"")
        .skip(1)
        .map(|rest| rest[..rest.find('"').unwrap()].to_string())
        .collect()
}

#[test]
fn the_gallery_lists_only_themes_offered_to_this_site() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (a, b) = (blog(app, "gal-a").await, blog(app, "gal-b").await);
        choice::write(
            &app.db,
            app.state.theme(),
            a.tenant,
            Writer::NetworkAdmin,
            "themes_extra",
            json!(["cove"]),
        )
        .await
        .unwrap();

        let (status, html) = get(app, &a, GALLERY).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let listed = cards(&html);
        assert!(listed.contains(&"cove".to_string()), "{listed:?}");
        assert!(listed.contains(&"harbour".to_string()), "{listed:?}");

        let (_, html) = get(app, &b, GALLERY).await;
        let listed = cards(&html);
        assert!(listed.contains(&"harbour".to_string()), "{listed:?}");
        assert!(!listed.contains(&"cove".to_string()), "{listed:?}");

        for path in [
            format!("{CUSTOMISE}?theme=cove"),
            "/admin/appearance/cove/screenshot".to_string(),
        ] {
            let (status, _) = get(app, &b, &path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
    });
}

#[test]
fn use_this_theme_writes_theme_default_through_the_write_path() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "use").await;

        let (status, location, _) = press(app, &b, GALLERY, USE, "theme=cove").await;
        assert_ne!(
            status,
            StatusCode::SEE_OTHER,
            "cove is not offered to this site"
        );
        assert_eq!(stored(app, b.tenant, "theme_default").await, None);

        let (status, location2, body) = press(app, &b, GALLERY, USE, "theme=harbour").await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert!(location.is_none());
        assert_eq!(
            location2.as_deref(),
            Some("/admin/appearance/customise?theme=harbour&said=used")
        );
        assert_eq!(
            stored(app, b.tenant, "theme_default").await,
            Some(json!("harbour"))
        );
        assert_eq!(app.state.theme().site_theme(b.tenant).theme, "harbour");
    });
}

#[test]
fn a_save_stores_what_validate_returns() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "save").await;
        let page = format!("{CUSTOMISE}?theme=harbour");

        let (status, location, body) = press(
            app,
            &b,
            &page,
            CUSTOMISE,
            "theme=harbour&op=save&palette=burrasca&accent=custom&accent_custom=%23ffee00&scheme=dark",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            location.as_deref(),
            Some("/admin/appearance/customise?theme=harbour&said=saved")
        );

        let schema = app.state.theme().theme("harbour").unwrap().schema;
        let mut wanted = schema.defaults.to_stored()["values"].clone();
        wanted["palette"] = json!("burrasca");
        wanted["accent"] = json!("#ffee00");
        wanted["scheme"] = json!("dark");
        let expected = ThemeSettings::validate(&schema, &wanted)
            .unwrap()
            .to_stored();
        assert_eq!(
            stored(app, b.tenant, "theme_settings.harbour").await,
            Some(expected)
        );
        // "Save for later" leaves the site's own theme alone.
        assert_eq!(stored(app, b.tenant, "theme_default").await, None);

        // The accent is yellow on a light page: the screen says what it
        // shows instead, beside what was asked.
        let (_, html) = get(app, &b, &page).await;
        assert!(html.contains("#ffee00"), "the request, by its hex value");
        assert!(html.contains("so the page shows"), "the sentence");
    });
}

#[test]
fn save_and_use_this_theme_sets_both() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "both").await;
        let page = format!("{CUSTOMISE}?theme=harbour");
        let (_, html) = get(app, &b, &page).await;
        assert!(html.contains("Save and use this theme"));
        assert!(html.contains("Save for later"));

        let (status, _, body) = press(
            app,
            &b,
            &page,
            CUSTOMISE,
            "theme=harbour&op=save_use&palette=burrasca&accent=&scheme=light",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            stored(app, b.tenant, "theme_default").await,
            Some(json!("harbour"))
        );
        let (_, html) = get(app, &b, &page).await;
        assert!(
            !html.contains("Save and use this theme"),
            "it is current now"
        );
    });
}

#[test]
fn reset_returns_the_themes_defaults_and_discard_writes_nothing() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "reset").await;
        let page = format!("{CUSTOMISE}?theme=harbour");
        press(
            app,
            &b,
            &page,
            CUSTOMISE,
            "theme=harbour&op=save&palette=burrasca&accent=&scheme=dark",
        )
        .await;
        let before = stored(app, b.tenant, "theme_settings.harbour").await;

        let (status, location, _) = press(
            app,
            &b,
            &page,
            CUSTOMISE,
            "theme=harbour&op=discard&palette=bonaccia&accent=&scheme=light",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            location.as_deref(),
            Some("/admin/appearance/customise?theme=harbour&said=discarded")
        );
        assert_eq!(
            stored(app, b.tenant, "theme_settings.harbour").await,
            before
        );

        let (_, html) = get(app, &b, &format!("{page}&confirm=reset")).await;
        assert!(html.contains("name=\"op\" value=\"reset\""), "asks first");
        press(
            app,
            &b,
            &format!("{page}&confirm=reset"),
            CUSTOMISE,
            "theme=harbour&op=reset",
        )
        .await;
        let schema = app.state.theme().theme("harbour").unwrap().schema;
        assert_eq!(
            stored(app, b.tenant, "theme_settings.harbour").await,
            Some(schema.defaults.to_stored())
        );
    });
}

#[test]
fn another_sites_owner_is_refused_on_every_route() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (a, b) = (blog(app, "ref-a").await, blog(app, "ref-b").await);
        // B's owner, on A's host with B's session.
        let page = format!("{CUSTOMISE}?theme=harbour");
        let fragment = format!(
            "{CUSTOMISE}/accent?theme=harbour&{}",
            own("#f7fbfd", "#162631", "#0f5c80")
        );
        let get_routes = [
            GALLERY,
            &page,
            "/admin/appearance/harbour/screenshot",
            &fragment,
        ];
        let own_save = format!(
            "_token=x&theme=harbour&op=save&{}",
            own("#f7fbfd", "#162631", "#0f5c80")
        );
        let post_routes = [
            (USE, "_token=x&theme=harbour"),
            (
                CUSTOMISE,
                "_token=x&theme=harbour&op=save&palette=burrasca&accent=&scheme=dark",
            ),
            (CUSTOMISE, &own_save),
            (
                PREVIEW,
                "_token=x&theme=harbour&palette=burrasca&accent=&scheme=dark",
            ),
        ];
        for path in get_routes {
            let (status, _, _) =
                send(app, &a.host, &b.cookies, Request::get(path), String::new()).await;
            assert!(
                [StatusCode::FORBIDDEN, StatusCode::UNAUTHORIZED].contains(&status),
                "{path}: {status}"
            );
        }
        for (action, fields) in post_routes {
            let (status, _, _) = send(
                app,
                &a.host,
                &b.cookies,
                Request::post(action),
                fields.to_string(),
            )
            .await;
            assert!(
                [StatusCode::FORBIDDEN, StatusCode::UNAUTHORIZED].contains(&status),
                "{action}: {status}"
            );
        }
        assert_eq!(stored(app, a.tenant, "theme_settings.harbour").await, None);
        assert_eq!(stored(app, a.tenant, "theme_default").await, None);
    });
}

#[test]
fn every_post_needs_its_csrf_token() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "csrf").await;
        let own_save = format!(
            "theme=harbour&op=save&{}",
            own("#f7fbfd", "#162631", "#0f5c80")
        );
        for (action, fields) in [
            (USE, "theme=harbour"),
            (
                CUSTOMISE,
                "theme=harbour&op=save&palette=burrasca&accent=&scheme=dark",
            ),
            (CUSTOMISE, &own_save),
            (CUSTOMISE, "theme=harbour&op=reset"),
            (PREVIEW, DARK_BURRASCA),
        ] {
            let (status, _, _) = send(
                app,
                &b.host,
                &b.cookies,
                Request::post(action),
                format!("_token=forged&{fields}"),
            )
            .await;
            assert!(status.is_client_error(), "{action}: {status}");
        }
        assert_eq!(stored(app, b.tenant, "theme_default").await, None);
        assert_eq!(stored(app, b.tenant, "theme_settings.harbour").await, None);
    });
}

#[test]
fn the_screen_has_one_status_region_empty_from_load_and_no_script_that_announces() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "status").await;
        let (_, html) = get(app, &b, &format!("{CUSTOMISE}?theme=harbour")).await;
        // The screen is what lies between its back link and its script; the
        // administration shell around it has banners of its own.
        let screen = html.split("Back to the themes").nth(1).unwrap();
        let html = &screen[..screen.find("customise.js").unwrap()];
        let regions: Vec<_> = html.match_indices("role=\"status\"").collect();
        assert_eq!(regions.len(), 1, "one status region");
        for live in ["aria-live", "role=\"alert\"", "role=\"log\""] {
            assert!(!html.contains(live), "{live} would announce on its own");
        }
        let tag_end = html[regions[0].0..].find("</div>").unwrap() + regions[0].0;
        let region = &html[regions[0].0..tag_end];
        assert!(region.ends_with('>'), "empty from load: {region}");

        let script = std::fs::read_to_string(common::project_root().join("static/js/customise.js"))
            .expect("the screen's script is a static file");
        for announces in [
            "aria-live",
            "alert(",
            "role=",
            "setAttribute(\"role\"",
            "setAttribute('role'",
        ] {
            assert!(
                !script.contains(announces),
                "customise.js must not use {announces}"
            );
        }
        assert_eq!(
            script
                .matches("getElementById(\"appearance-status\")")
                .count(),
            1
        );
    });
}

#[test]
fn an_unknown_scheme_is_refused_and_nothing_is_stored() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "scheme").await;
        let page = format!("{CUSTOMISE}?theme=harbour");

        let (status, location, _) = press(
            app,
            &b,
            &page,
            CUSTOMISE,
            "theme=harbour&op=save&palette=burrasca&scheme=invalid",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(location, None);
        assert_eq!(stored(app, b.tenant, "theme_settings.harbour").await, None);
    });
}

/// The form fields that choose own colours.
fn own(page: &str, text: &str, accent: &str) -> String {
    format!(
        "colours=own&own_page={}&own_text={}&own_accent={}",
        urlencoding::encode(page),
        urlencoding::encode(text),
        urlencoding::encode(accent)
    )
}

/// What `ThemeSettings::validate` makes of harbour's defaults with `changes`.
fn validated(changes: &[(&str, Value)]) -> Value {
    let schema = app().state.theme().theme("harbour").unwrap().schema;
    let mut wanted = schema.defaults.to_stored()["values"].clone();
    for (key, value) in changes {
        wanted[*key] = value.clone();
    }
    ThemeSettings::validate(&schema, &wanted)
        .unwrap()
        .to_stored()
}

#[test]
fn own_colours_save_stores_what_validate_returns() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "own").await;
        let page = format!("{CUSTOMISE}?theme=harbour");
        let fields = format!(
            "theme=harbour&op=save&palette=burrasca&accent=&scheme=device&{}",
            own("#F7FBFD", "#162631", "#0f5c80")
        );
        let (status, location, body) = press(app, &b, &page, CUSTOMISE, &fields).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            location.as_deref(),
            Some("/admin/appearance/customise?theme=harbour&said=saved")
        );
        let custom = json!({ "page": "#F7FBFD", "text": "#162631", "accent": "#0f5c80" });
        assert_eq!(
            stored(app, b.tenant, "theme_settings.harbour").await,
            Some(validated(&[
                ("palette", json!("burrasca")),
                ("accent", json!("")),
                ("scheme", json!("device")),
                ("custom_palette", custom),
            ]))
        );

        // The screen opens on them, each with its hex value and name.
        let (_, html) = get(app, &b, &page).await;
        assert!(
            html.contains("name=\"colours\" value=\"own\" checked"),
            "{html}"
        );
        for hex in ["#f7fbfd", "#162631", "#0f5c80"] {
            assert!(html.contains(&format!("<code>{hex}</code>")), "{hex}");
        }
    });
}

#[test]
fn an_adjusted_set_shows_both_colours_and_the_sentence_before_saving() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "adjusted").await;
        let asked = ("#ffb3c6", "#000000", "#c2185b");
        let derived = trovato_kernel::theme::derive::derive(
            &trovato_kernel::theme::settings::CustomPalette {
                page: asked.0.into(),
                text: asked.1.into(),
                accent: asked.2.into(),
            },
        )
        .unwrap();
        let used = trovato_kernel::theme::colour_name::hex(derived.palette.light.page);
        assert_ne!(used, asked.0);

        let (status, html) = get(
            app,
            &b,
            &format!(
                "{CUSTOMISE}/accent?theme=harbour&{}",
                own(asked.0, asked.1, asked.2)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let compare = &html[html.find("id=\"accent-compare\"").unwrap()..];
        let (at_asked, at_used) = (
            compare.find(&format!("<code>{}</code>", asked.0)).unwrap(),
            compare.find(&format!("<code>{used}</code>")).unwrap(),
        );
        assert!(at_asked < at_used, "asked, then used, side by side");
        for sentence in &derived.moved {
            assert!(compare.contains(sentence), "{sentence}");
        }
        assert_eq!(stored(app, b.tenant, "theme_settings.harbour").await, None);
    });
}

#[test]
fn a_refused_set_keeps_the_saved_value_and_shows_the_reason() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "refused").await;
        let page = format!("{CUSTOMISE}?theme=harbour");
        let save =
            |colours: String| format!("theme=harbour&op=save&accent=&scheme=light&{colours}");
        press(
            app,
            &b,
            &page,
            CUSTOMISE,
            &save(own("#f7fbfd", "#162631", "#0f5c80")),
        )
        .await;
        let before = stored(app, b.tenant, "theme_settings.harbour").await;
        assert!(before.is_some());

        let (status, location, html) = press(
            app,
            &b,
            &page,
            CUSTOMISE,
            &save(own("#222222", "#eeeeee", "#ffcc00")),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(location, None);
        assert!(
            html.contains("Your page colour must be lighter than your text colour"),
            "{html}"
        );
        // The screen comes back with the colours as posted, ready to correct.
        assert!(html.contains("<code>#222222</code>"), "{html}");
        assert_eq!(
            stored(app, b.tenant, "theme_settings.harbour").await,
            before
        );
    });
}

#[test]
fn switching_back_to_the_themes_palettes_clears_own_colours() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "back").await;
        let page = format!("{CUSTOMISE}?theme=harbour");
        let save = |colours: String| {
            format!("theme=harbour&op=save&palette=burrasca&accent=&scheme=light&{colours}")
        };
        press(
            app,
            &b,
            &page,
            CUSTOMISE,
            &save(own("#f7fbfd", "#162631", "#0f5c80")),
        )
        .await;
        let on = stored(app, b.tenant, "theme_settings.harbour")
            .await
            .unwrap();
        assert!(on["values"]["custom_palette"].is_object(), "{on}");
        let (status, _, body) =
            press(app, &b, &page, CUSTOMISE, &save("colours=theme".into())).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            stored(app, b.tenant, "theme_settings.harbour").await,
            Some(validated(&[
                ("palette", json!("burrasca")),
                ("accent", json!("")),
                ("scheme", json!("light")),
                ("custom_palette", json!("")),
            ]))
        );
    });
}

/// Post `fields` from the customise screen as the unsaved settings, with the
/// token in the header a script sends it in.
async fn preview(app: &TestApp, b: &Blog, fields: &str) -> StatusCode {
    let (_, html) = get(app, b, &format!("{CUSTOMISE}?theme=harbour")).await;
    let request = Request::post(PREVIEW).header("x-csrf-token", hidden(&html, "_token"));
    send(app, &b.host, &b.cookies, request, fields.to_string())
        .await
        .0
}

async fn fetch(
    app: &TestApp,
    host: &str,
    cookies: &str,
    path: &str,
) -> (StatusCode, HeaderMap, String) {
    exchange(app, host, cookies, Request::get(path), String::new()).await
}

fn header_of<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).map_or("", |v| v.to_str().unwrap())
}

/// The public hashed sheet a page links.
fn linked_sheet(html: &str) -> String {
    let from = html.find("/_theme/").expect("a linked site sheet");
    html[from..from + "/_theme/".len() + 64 + ".css".len()].to_string()
}

/// `harbour`'s sheet for its defaults with `values` set, validated and
/// compiled as a save does.
fn compiled_harbour(app: &TestApp, values: Value) -> String {
    let schema = app.state.theme().theme("harbour").unwrap().schema;
    let mut wanted = schema.defaults.to_stored()["values"].clone();
    for (key, value) in values.as_object().unwrap() {
        wanted[key] = value.clone();
    }
    let settings = ThemeSettings::validate(&schema, &wanted).unwrap();
    compile(
        &settings,
        SheetPalette::new(&schema, &settings).as_ref(),
        schema.font_code,
    )
}

#[test]
fn a_preview_is_checked_like_a_save_and_kept_only_in_the_session() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "prev").await;

        assert_eq!(
            preview(app, &b, DARK_BURRASCA).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(stored(app, b.tenant, "theme_settings.harbour").await, None);
        assert_eq!(stored(app, b.tenant, "theme_default").await, None);

        let expected = compiled_harbour(
            app,
            json!({ "palette": "burrasca", "accent": "", "scheme": "dark" }),
        );
        let (status, headers, css) = fetch(app, &b.host, &b.cookies, PREVIEW_SHEET).await;
        assert_eq!(status, StatusCode::OK, "{css}");
        assert_eq!(header_of(&headers, "cache-control"), "no-store, private");
        assert_eq!(css, expected);

        let hash = trovato_kernel::theme::compile::sheet_hash(&css);
        let (_, headers, public) = fetch(app, &b.host, "", &format!("/_theme/{hash}.css")).await;
        assert_ne!(public, css, "the public URL serves the saved sheet");
        assert_eq!(header_of(&headers, "cache-control"), "private, max-age=300");
        assert!(!app.state.theme().sheets().contains(b.tenant, &hash));

        for refused in [
            "theme=cove&palette=&accent=&scheme=dark",
            "theme=harbour&palette=nope&accent=&scheme=dark",
            "theme=harbour&palette=burrasca&accent=&scheme=dusk",
        ] {
            let status = preview(app, &b, refused).await;
            assert!(status.is_client_error(), "{refused}: {status}");
        }
        let (_, _, css) = fetch(app, &b.host, &b.cookies, PREVIEW_SHEET).await;
        assert_eq!(css, expected, "a refused preview leaves the last one");
    });
}

#[test]
fn only_the_sites_owner_sees_its_preview() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (a, b) = (blog(app, "seen-a").await, blog(app, "seen-b").await);
        preview(app, &a, DARK_BURRASCA).await;
        for path in [PREVIEW_PAGE, PREVIEW_SHEET] {
            for (who, cookies) in [("anonymous", ""), ("B's owner", b.cookies.as_str())] {
                let (status, headers, _) = fetch(app, &a.host, cookies, path).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{who}: {path}");
                assert_eq!(
                    header_of(&headers, "x-frame-options"),
                    "DENY",
                    "{who}: {path}"
                );
            }
        }
    });
}

#[test]
fn the_preview_page_is_the_front_page_in_the_unsaved_theme() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "page").await;
        let marker = format!("promotile{}", Uuid::now_v7().simple());
        let tile = trovato_kernel::tenant_scope::scope(
            trovato_kernel::tenant_scope::Scope {
                tenant: b.tenant,
                network_host: false,
            },
            Tile::create(
                &app.db,
                CreateTile {
                    machine_name: marker.clone(),
                    label: format!("Label {marker}"),
                    region: Some("promo".to_string()),
                    tile_type: Some("custom_html".to_string()),
                    config: Some(json!({ "body": marker, "format": "plain_text" })),
                    visibility: None,
                    weight: Some(0),
                    status: Some(1),
                    plugin: None,
                    stage_id: Some(LIVE_STAGE_ID),
                },
            ),
        )
        .await
        .unwrap();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = Tile::delete(&db, tile.id).await;
        });

        let (status, headers, public) = fetch(app, &b.host, &b.cookies, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(header_of(&headers, "x-frame-options"), "DENY");
        assert!(!public.contains(&marker), "stock does not declare promo");
        let public_sheet = linked_sheet(&public);

        assert_eq!(
            preview(app, &b, "theme=promo&scheme=light").await,
            StatusCode::NO_CONTENT
        );
        let (status, headers, page) = fetch(app, &b.host, &b.cookies, PREVIEW_PAGE).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert!(page.contains(&marker), "promo declares promo");
        assert!(page.contains(&format!("href=\"{PREVIEW_SHEET}\"")));
        assert!(!page.contains(&public_sheet));
        assert!(!page.contains(" style=") && !page.contains("<style"));
        assert_eq!(header_of(&headers, "cache-control"), "no-store, private");
        assert!(headers.get("x-trovato-page-cache").is_none());
        assert_eq!(header_of(&headers, "x-frame-options"), "SAMEORIGIN");
        let csp = header_of(&headers, "content-security-policy");
        assert!(
            csp.contains("frame-ancestors 'self'") && !csp.contains("frame-ancestors 'none'"),
            "{csp}"
        );

        preview(app, &b, DARK_BURRASCA).await;
        let (_, _, page) = fetch(app, &b.host, &b.cookies, PREVIEW_PAGE).await;
        assert!(page.contains("/static/themes/harbour/css/harbour.css"));
        assert!(page.contains("data-scheme-default=\"dark\""));
        assert!(!page.contains(&marker), "harbour does not declare promo");
        let (_, _, public) = fetch(app, &b.host, &b.cookies, "/").await;
        assert!(
            !public.contains("harbour.css"),
            "the public page is unchanged"
        );
    });
}

#[test]
fn every_other_route_refuses_to_be_framed_for_the_owner_too() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "frame").await;
        preview(app, &b, DARK_BURRASCA).await;
        let (_, _, front) = fetch(app, &b.host, &b.cookies, "/").await;

        let mut paths: std::collections::BTreeSet<String> = route_walk::registered_routes()
            .iter()
            .map(|route| route_walk::concrete_path(&route.path))
            .collect();
        assert!(
            paths.remove(PREVIEW_PAGE),
            "the walk lists the preview page"
        );
        // The screens around the preview, whose paths the source builds with
        // `format!`, so the walk does not find them.
        paths.extend([
            linked_sheet(&front),
            GALLERY.to_string(),
            format!("{CUSTOMISE}?theme=harbour"),
            format!("{CUSTOMISE}/accent?theme=harbour"),
        ]);
        // Signed out halfway, the walk would ask the rest anonymously.
        let (logout, paths): (Vec<String>, Vec<String>) =
            paths.into_iter().partition(|p| p.contains("logout"));
        let mut framed = Vec::new();
        for path in paths.iter().chain(&logout) {
            let (_, headers, _) = fetch(app, &b.host, &b.cookies, path).await;
            let csp = header_of(&headers, "content-security-policy");
            if header_of(&headers, "x-frame-options") != "DENY"
                || !csp.contains("frame-ancestors 'none'")
            {
                framed.push(format!("{path}: {headers:?}"));
            }
        }
        assert!(paths.len() > 100, "{} routes", paths.len());
        assert!(framed.is_empty(), "{}", framed.join("\n"));
    });
}

#[test]
fn save_discard_and_logout_each_end_the_preview() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "end").await;
        let page = format!("{CUSTOMISE}?theme=harbour");
        let (_, _, front) = fetch(app, &b.host, &b.cookies, "/").await;
        let (_, _, saved) = fetch(app, &b.host, "", &linked_sheet(&front)).await;

        for op in [
            "op=save&palette=bonaccia&accent=&scheme=light",
            "op=discard",
        ] {
            preview(app, &b, DARK_BURRASCA).await;
            let (_, _, css) = fetch(app, &b.host, &b.cookies, PREVIEW_SHEET).await;
            assert_ne!(css, saved, "{op}: previewing");
            let (status, _, _) =
                press(app, &b, &page, CUSTOMISE, &format!("theme=harbour&{op}")).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{op}");
            let (_, _, css) = fetch(app, &b.host, &b.cookies, PREVIEW_SHEET).await;
            assert_eq!(css, saved, "{op} ends the preview");
        }

        preview(app, &b, DARK_BURRASCA).await;
        let (status, _, _) = press(app, &b, &page, "/user/logout", "").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let (status, _, _) = fetch(app, &b.host, &b.cookies, PREVIEW_SHEET).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "logout ends the session");
    });
}

#[test]
fn a_path_to_preview_is_not_offered_yet() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "path").await;
        for query in ["?path=/", "?path=", "?%70ath=%2Fabout"] {
            let (status, headers, _) =
                fetch(app, &b.host, &b.cookies, &format!("{PREVIEW_PAGE}{query}")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{query}");
            assert_eq!(header_of(&headers, "x-frame-options"), "DENY", "{query}");
        }
    });
}

#[test]
fn the_preview_configured_as_the_front_page_never_frames_it() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "front").await;
        SiteConfig::set_for_tenant(&app.db, "site_front_page", json!(PREVIEW_PAGE), b.tenant)
            .await
            .unwrap();
        app.state.front_page().clear();
        defer_cleanup(move || async move { app.state.front_page().clear() });

        let (status, headers, _) = fetch(app, &b.host, &b.cookies, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(header_of(&headers, "x-frame-options"), "DENY");
        let csp = header_of(&headers, "content-security-policy");
        assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    });
}

/// A session whose device index entry is gone (revoked while the store kept
/// its record) is ended on its next preview request, as on any page.
#[test]
fn a_revoked_session_cannot_go_on_previewing() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "revoked").await;
        let owner: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&b.owner)
            .fetch_one(&app.db)
            .await
            .unwrap();
        fetch(app, &b.host, &b.cookies, "/").await;
        assert!(
            !app.state
                .session_registry()
                .list(owner)
                .await
                .unwrap()
                .is_empty(),
            "the session is indexed"
        );
        let mut redis = app
            .state
            .redis()
            .get_multiplexed_async_connection()
            .await
            .unwrap();
        let _: () = redis::AsyncCommands::del(&mut redis, format!("user_sessions:{owner}"))
            .await
            .unwrap();

        let (status, _, _) = fetch(app, &b.host, &b.cookies, PREVIEW_PAGE).await;
        assert_eq!(status, StatusCode::OK, "answered, and the session ended");
        let (status, _, _) = fetch(app, &b.host, &b.cookies, PREVIEW_PAGE).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    });
}

/// B547: the Layout box turns the sticky bar on and off with no code. The
/// box is on the form (`sticky_bar_shown`), so an unticked box posts off;
/// on, the stored settings say so and every page of the site draws the bar
/// (Menu, the `sticky_bar` region, Back to top) and its module; off is
/// stored as off (so it holds over a theme that defaults the bar on) and
/// no page draws it.
#[test]
fn the_layout_box_turns_the_sticky_bar_on_and_off() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "sticky").await;
        let page = format!("{CUSTOMISE}?theme=harbour");
        let (_, html) = get(app, &b, &page).await;
        assert!(html.contains("name=\"sticky_bar_shown\""), "{html}");
        assert!(!html.contains("id=\"customise-sticky-bar\" name=\"sticky_bar\" value=\"on\" class=\"form-checkbox\" aria-describedby=\"customise-sticky-bar-help\" checked"));

        let (status, _, body) = press(
            app,
            &b,
            &page,
            CUSTOMISE,
            "theme=harbour&op=save_use&palette=burrasca&accent=&scheme=light&sticky_bar_shown=1&sticky_bar=on",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let saved = stored(app, b.tenant, "theme_settings.harbour")
            .await
            .unwrap();
        assert_eq!(saved["values"]["sticky_bar"], json!(true), "{saved}");
        let (_, front) = get(app, &b, "/").await;
        assert!(front.contains("data-sticky-bar hidden"), "{front}");
        assert!(front.contains("class=\"sticky-bar__button sticky-bar__menu\" aria-expanded=\"false\" aria-controls=\"sticky-bar-menu\""));
        assert!(front.contains("/static/js/sticky-bar.js"));
        let (_, html) = get(app, &b, &page).await;
        assert!(
            html.contains("aria-describedby=\"customise-sticky-bar-help\" checked"),
            "the box shows it on"
        );

        let (status, _, body) = press(
            app,
            &b,
            &page,
            CUSTOMISE,
            "theme=harbour&op=save&palette=burrasca&accent=&scheme=light&sticky_bar_shown=1",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let saved = stored(app, b.tenant, "theme_settings.harbour")
            .await
            .unwrap();
        // Off is stored, so it holds over a theme that defaults it on.
        assert_eq!(saved["values"]["sticky_bar"], json!(false), "{saved}");
        let (_, front) = get(app, &b, "/").await;
        assert!(!front.contains("data-sticky-bar"), "{front}");
        assert!(!front.contains("sticky-bar.js"));
    });
}

/// The radio buttons called `name` on `html`: each value, and the one checked.
fn radios(html: &str, name: &str) -> (Vec<String>, Option<String>) {
    let marker = format!("type=\"radio\" name=\"{name}\" value=\"");
    let mut checked = None;
    let values = html
        .split(&marker)
        .skip(1)
        .map(|rest| {
            let value = rest[..rest.find('"').unwrap()].to_string();
            if rest[..rest.find('>').unwrap()].contains(" checked") {
                checked = Some(value.clone());
            }
            value
        })
        .collect();
    (values, checked)
}

async fn customise_page(app: &TestApp, b: &Blog, theme: &str) -> String {
    let (status, html) = get(app, b, &format!("{CUSTOMISE}?theme={theme}")).await;
    assert_eq!(status, StatusCode::OK, "{html}");
    html
}

/// Save `fields` for `theme` from its customise screen.
async fn save(
    app: &TestApp,
    b: &Blog,
    theme: &str,
    fields: &str,
) -> (StatusCode, Option<String>, String) {
    let page = format!("{CUSTOMISE}?theme={theme}");
    let fields = format!("theme={theme}&op=save&{fields}");
    press(app, b, &page, CUSTOMISE, &fields).await
}

#[test]
fn each_group_shows_only_what_the_theme_offers() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "groups").await;
        for theme in ["bolina", "cronaca", "foglio", "locanda", "stock"] {
            let html = customise_page(app, &b, theme).await;
            let schema = app.state.theme().theme(theme).unwrap().schema;
            let offered = json!(schema.options);
            let set = schema.defaults.values();
            for option in ["post_list", "sidebar", "header_style", "featured_images"] {
                let mut values: Vec<String> =
                    serde_json::from_value(offered[option].clone()).unwrap();
                // One value is no choice.
                if values.len() < 2 {
                    values.clear();
                }
                let chosen = set.get(option).filter(|_| !values.is_empty());
                assert_eq!(
                    radios(&html, option),
                    (values, chosen.map(|v| v.as_str().unwrap().to_string())),
                    "{theme}: {option}"
                );
            }
            let fonts: Vec<String> = serde_json::from_value(offered["fonts"].clone()).unwrap();
            assert_eq!(radios(&html, "font_body").0, fonts, "{theme}: fonts");
            for option in ["text_size", "line_length", "density"] {
                assert!(radios(&html, option).1.is_some(), "{theme}: {option}");
            }
        }
    });
}

#[test]
fn text_sizes_read_as_words() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "sizes").await;
        let html = customise_page(app, &b, "bolina").await;
        assert_eq!(
            radios(&html, "text_size"),
            (
                ["1", "1.05", "1.1", "1.15", "1.2", "1.25"]
                    .map(String::from)
                    .to_vec(),
                Some("1".to_string())
            )
        );
        let mut rest = &html[html.find("name=\"text_size\"").unwrap()..];
        for words in [
            "Default",
            "A little larger",
            "Larger",
            "Larger still",
            "Very large",
            "Largest",
        ] {
            let at = rest
                .find(&format!(">{words}<"))
                .unwrap_or_else(|| panic!("{words} is missing or out of order"));
            rest = &rest[at + 1..];
        }
    });
}

const CODE_SWITCHED: &str =
    "Code now uses your device's monospace font, so the page still loads only two fonts.";

#[test]
fn two_web_fonts_in_a_theme_with_a_code_font_move_code_to_the_device() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "code").await;
        let code_font = || async {
            let schema = app.state.theme().theme("cronaca").unwrap().schema;
            let saved = stored(app, b.tenant, "theme_settings.cronaca").await;
            let settings = ThemeSettings::read(&schema, &saved.unwrap()).0;
            let css = compile(&settings, None, schema.font_code);
            css.lines()
                .find_map(|l| l.trim().strip_prefix("--font-code: "))
                .unwrap()
                .to_string()
        };
        let pair = "font_heading=public-sans&font_body=atkinson-hyperlegible-next";

        // Before the save, as the controls change.
        let (_, html) = get(app, &b, &format!("{CUSTOMISE}/accent?theme=cronaca&{pair}")).await;
        assert!(html.contains(CODE_SWITCHED), "{html}");

        let (status, location, body) = save(app, &b, "cronaca", pair).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert!(code_font().await.starts_with("ui-monospace"));
        let (_, html) = get(app, &b, &location.unwrap()).await;
        let said = &html[html.find("id=\"appearance-status\"").unwrap()..];
        let said = &said[..said.find('>').unwrap()];
        assert!(said.contains(CODE_SWITCHED), "{said}");

        // One family for both frees the second for code again.
        let (status, _, body) = save(
            app,
            &b,
            "cronaca",
            "font_heading=&font_body=atkinson-hyperlegible-next",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert!(code_font().await.contains("JetBrains Mono"));
        let saved = stored(app, b.tenant, "theme_settings.cronaca").await;
        assert_eq!(
            saved.unwrap()["values"]["font_heading"],
            json!("atkinson-hyperlegible-next"),
            "the headings follow the text"
        );
        let html = customise_page(app, &b, "cronaca").await;
        assert!(!html.contains(CODE_SWITCHED));
        assert!(html.contains("Text font"), "one picker for both");

        // Given up with nothing gained, as `trovato theme set` may store it.
        choice::write(
            &app.db,
            app.state.theme(),
            b.tenant,
            Writer::NetworkAdmin,
            "theme_settings.cronaca",
            json!({ "system_code_font": true }),
        )
        .await
        .unwrap();
        let used = format!("{CUSTOMISE}?theme=cronaca&said=used");
        let (status, html) = get(app, &b, &used).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(!html.contains(CODE_SWITCHED));
    });
}

#[test]
fn fonts_over_the_themes_budget_are_refused_in_plain_words() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "budget").await;
        let (status, _, html) = save(
            app,
            &b,
            "bolina",
            "font_heading=source-serif-4&font_body=literata",
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            html.contains("These fonts load 274 KB, over this theme's font budget of 250 KB."),
            "{html}"
        );
        assert_eq!(
            radios(&html, "font_heading").1.as_deref(),
            Some("source-serif-4"),
            "the controls as posted"
        );
        assert_eq!(stored(app, b.tenant, "theme_settings.bolina").await, None);
    });
}

#[test]
fn a_save_stores_every_option_of_the_screen() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let b = blog(app, "look").await;
        let (status, _, body) = save(
            app,
            &b,
            "bolina",
            "font_heading=system-serif&font_body=system-sans&text_size=1.1&line_length=wide\
             &density=airy&sidebar=right&header_style=photo&post_list=cards&featured_images=off",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let saved = stored(app, b.tenant, "theme_settings.bolina")
            .await
            .unwrap();
        for (option, value) in [
            ("font_heading", json!("system-serif")),
            ("font_body", json!("system-sans")),
            ("text_size", json!(1.1)),
            ("line_length", json!("wide")),
            ("density", json!("airy")),
            ("sidebar", json!("right")),
            ("header_style", json!("photo")),
            ("post_list", json!("cards")),
            ("featured_images", json!("off")),
        ] {
            assert_eq!(saved["values"][option], value, "{option}");
        }

        let (status, _, _) = save(app, &b, "bolina", "text_size=1.5").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let (status, _, _) = save(app, &b, "bolina", "sidebar=left").await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "bolina offers no left"
        );
        assert_eq!(
            stored(app, b.tenant, "theme_settings.bolina").await,
            Some(saved)
        );
    });
}
