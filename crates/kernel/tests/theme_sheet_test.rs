#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Themes part (c): each site's settings compiled to its own stylesheet,
//! served at `/_theme/{sha256}.css` on the site's own host, linked by
//! `base.html` after the theme sheets along the `base` chain, and theme
//! static files versioned by content hash (`docs/design/themes.md`,
//! "Compilation (part (c))" and the part (c) rows of "Tests and CI for later
//! parts").
//!
//! Fixture themes: `tests/fixtures/bg27c_themes`: `mast` (its own
//! `static/css/mast.css`, no templates) and `keel` (a child of mast, its
//! own `keel.css` and `img/mark.txt`, no templates), so both render the
//! stock `base.html`.
//!
//! Requires Postgres + Redis. Builds its own app in `host` resolution mode,
//! once for the file.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use sha2::Digest;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::SiteConfig;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::theme::choice::{self, WriteError, Writer};
use trovato_kernel::theme::registry;

const NETWORK_HOST: &str = "network.theme-sheet-test.invalid";
const BASE_DOMAIN: &str = "theme-sheet-test.invalid";
const DOMAIN_CHECK_SECRET: &str = "theme-sheet-test-domain-check-secret-0123456789";

const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const ONE_DAY: &str = "public, max-age=86400";
const PRIVATE: &str = "private, max-age=300";

/// The network only theme keys a test here may write; the default tenant's
/// rows are shared by the whole file, so the tests take turns.
const THEME_KEYS: &[&str] = &[
    "theme_default",
    "theme_admin",
    "themes_offered",
    "theme_network_default",
    "themes_extra",
];

static THEMES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let root = common::project_root();
                TestApp::with_config(|config| {
                    config.templates_dirs = vec![root.join("templates")];
                    config.themes_dirs =
                        vec![root.join("crates/kernel/tests/fixtures/bg27c_themes")];
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.runtime.domain_check_secret = Some(DOMAIN_CHECK_SECRET.to_string());
                })
                .await
            })
        })
        .join()
        .expect("theme sheet test app init thread panicked")
    })
}

/// Take the file's lock, and when the test ends delete every theme row the
/// default tenant may have been given, reload the map, and let any late
/// generation bump land while the lock is still held.
async fn take_turn(app: &'static TestApp) {
    common::hold_until_cleanup(THEMES.lock().await);
    // The theme keys are shared with the other theme test binary and with a
    // second copy of this one (the flake gate runs two at once).
    common::hold_across_processes(&app.db, "theme_test:site_config_theme_keys").await;
    // The last holder may have been another process, whose cleanup deletes
    // rows without telling this one: start from what is stored, not from a
    // map this process rebuilt while that turn ran.
    registry::load_active(&app.db, app.state.theme()).await;
    defer_cleanup(move || async move {
        let _ = sqlx::query(
            "DELETE FROM site_config WHERE (tenant_id = $1 AND (key = ANY($2) \
             OR starts_with(key, 'theme_settings.') OR starts_with(key, 'theme_css.')))",
        )
        .bind(DEFAULT_TENANT_ID)
        .bind(THEME_KEYS.iter().map(|k| k.to_string()).collect::<Vec<_>>())
        .execute(&app.db)
        .await;
        common::delete_default_site_theme(&app.db).await;
        registry::load_active(&app.db, app.state.theme()).await;
        common::settle_cache_generations().await;
    });
}

/// Wait until the running directory routes `hostname` to `tenant`.
async fn wait_for_route(app: &TestApp, hostname: &str, tenant: uuid::Uuid) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(hostname).map(|t| t.id) != Some(tenant) {
        assert!(
            std::time::Instant::now() < deadline,
            "{hostname} never routed to {tenant}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A user, removed when the test ends.
async fn seed_user(app: &'static TestApp, name: &str) -> uuid::Uuid {
    app.create_test_user(name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(name)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// A site through the production service, routed; removed with its own
/// `site_config` rows when the test ends.
async fn seed_site(app: &'static TestApp, label: &str) -> (String, uuid::Uuid) {
    let suffix = &uuid::Uuid::now_v7().simple().to_string()[16..];
    let machine_name = format!("{label}-{suffix}");
    let owner = seed_user(app, &format!("bg27c-owner-{suffix}")).await;
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine_name,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM site_config WHERE tenant_id = $1")
            .bind(tenant)
            .execute(&db)
            .await;
        let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(tenant)
            .execute(&db)
            .await;
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    let hostname = created.primary_domain.expect("a primary domain");
    wait_for_route(app, &hostname, tenant).await;
    (hostname, tenant)
}

/// A response's status, headers and body.
struct Got {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: String,
}

impl Got {
    fn header(&self, name: header::HeaderName) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// `GET path` on `host` with `cookie`, the body with `/` unescaped.
async fn get(app: &TestApp, host: &str, path: &str, cookie: Option<&str>) -> Got {
    let mut request = Request::get(path).header("host", host);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    let response = app.request(request.body(Body::empty()).unwrap()).await;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    Got {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
    }
}

/// The per site sheet a page links: `/_theme/<hash>.css`, the hash.
fn linked_sheet(page: &str) -> String {
    let start = page
        .find("href=\"/_theme/")
        .unwrap_or_else(|| panic!("no per site sheet linked in:\n{page}"))
        + "href=\"/_theme/".len();
    let hash = &page[start..start + 64];
    assert_eq!(&page[start + 64..start + 69], ".css\"", "{page}");
    hash.to_string()
}

fn sha256(body: &str) -> String {
    hex::encode(sha2::Sha256::digest(body.as_bytes()))
}

/// The `theme_css.<theme>` row a site has, if any.
async fn css_row(app: &TestApp, tenant: uuid::Uuid, theme: &str) -> Option<serde_json::Value> {
    SiteConfig::get_own_for_tenant(&app.db, &format!("theme_css.{theme}"), tenant)
        .await
        .unwrap()
}

/// Wait until `tenant`'s `theme_css.stock` row holds `hash`.
async fn wait_for_row(app: &TestApp, tenant: uuid::Uuid, hash: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let row = css_row(app, tenant, "stock").await;
        if row.as_ref().and_then(|r| r["sha256"].as_str()) == Some(hash) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{tenant}'s row never held {hash}: {row:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Wait until `tenant`'s `theme_css.stock` row was written by `compiler`.
async fn wait_for_row_compiler(app: &TestApp, tenant: uuid::Uuid, compiler: u32) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let row = css_row(app, tenant, "stock").await;
        if row.as_ref().and_then(|r| r["compiler"].as_u64()) == Some(u64::from(compiler)) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{tenant}'s row was never written by compiler {compiler}: {row:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A single site install with no saved settings: the stock theme links its
/// sheets as before plus the per site sheet, whose values are the kernel
/// defaults (the same as `base.css` declares, checked by the compiler's own
/// test), served as the current hash.
#[test]
fn a_site_with_no_saved_settings_links_the_stock_defaults_sheet() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let page = get(app, NETWORK_HOST, "/user/login", None).await;
        assert_eq!(page.status, StatusCode::OK);
        let hash = linked_sheet(&page.body);
        let base = page.body.find("/static/css/base.css?v=").unwrap();
        let theme = page.body.find("/static/css/theme.css?v=").unwrap();
        let site = page.body.find("/_theme/").unwrap();
        assert!(
            base < theme && theme < site,
            "base.css, theme.css, then the site's"
        );
        assert!(
            !page.body.contains("/static/themes/"),
            "stock links no theme sheet"
        );

        let sheet = get(app, NETWORK_HOST, &format!("/_theme/{hash}.css"), None).await;
        assert_eq!(sheet.status, StatusCode::OK);
        assert_eq!(sheet.header(header::CACHE_CONTROL), Some(IMMUTABLE));
        assert_eq!(
            sheet.header(header::CONTENT_TYPE),
            Some("text/css; charset=utf-8")
        );
        assert_eq!(sha256(&sheet.body), hash, "named by its own bytes");
        for (name, value) in [
            ("--text-scale", "1"),
            ("--measure", "62ch"),
            ("--leading", "1.6"),
            ("--space-scale", "1"),
        ] {
            assert!(
                sheet.body.contains(&format!("    {name}: {value};\n")),
                "{name} in\n{}",
                sheet.body
            );
        }
        let schema = trovato_kernel::theme::settings::ThemeSchema::default();
        let palette =
            trovato_kernel::theme::compile::SheetPalette::new(&schema, &schema.defaults).unwrap();
        assert_eq!(
            hash,
            trovato_kernel::theme::compile::sheet_hash(&trovato_kernel::theme::compile::compile(
                &schema.defaults,
                Some(&palette),
                None,
            ))
        );
    });
}

/// The site's sheets keep the exact bytes the head has always had: each
/// line of `base.html` that prints nothing still leaves its indent and
/// newline, so a page that draws no component that fails is byte for byte
/// what it was.
#[test]
fn the_site_sheets_keep_the_head_bytes_they_always_had() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let page = get(app, NETWORK_HOST, "/user/login", None).await;
        assert_eq!(page.status, StatusCode::OK);
        let hash = linked_sheet(&page.body);
        let at =
            page.body.find("/static/css/base.css?v=").unwrap() + "/static/css/base.css?v=".len();
        let version = &page.body[at..at + page.body[at..].find('"').unwrap()];
        let expected = format!(
            "trovato-appicon-180.png\">\n    \n    \
             <link rel=\"stylesheet\" href=\"/static/css/base.css?v={version}\">\n    \n    \n    \
             <link rel=\"stylesheet\" href=\"/static/css/theme.css?v={version}\">\n    \n    \n    \n    \n    \
             <link rel=\"stylesheet\" href=\"/_theme/{hash}.css\"><script src=\"/static/js/scheme.js?v={version}\"></script>\n"
        );
        assert!(page.body.contains(&expected), "{}", page.body);
    });
}

/// A page preloads its site's saved body face, its roman file once, and
/// nothing when the body face is a system stack or the theme is stock; the
/// site's sheet loads that file and the preloaded URL is served.
#[test]
fn a_page_preloads_the_sites_web_body_face_once() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (host, site) = seed_site(app, "bg27eb-preload").await;
        let preloads = |body: &str| body.matches("rel=\"preload\"").count();
        let stock = get(app, &host, "/user/login", None).await;
        assert_eq!(preloads(&stock.body), 0, "stock preloads nothing");

        let write = |key: &'static str, value: serde_json::Value| async move {
            choice::write(&app.db, engine, site, Writer::SiteRole, key, value).await
        };
        write(
            "theme_settings.stock",
            serde_json::json!({ "font_body": "atkinson-hyperlegible-next" }),
        )
        .await
        .unwrap();
        let stock = get(app, &host, "/user/login", None).await;
        assert_eq!(
            preloads(&stock.body),
            0,
            "stock preloads nothing, saved or not"
        );

        write("theme_default", "mast".into()).await.unwrap();
        write(
            "theme_settings.mast",
            serde_json::json!({ "font_body": "public-sans" }),
        )
        .await
        .unwrap();
        let roman =
            std::fs::read(common::project_root().join("static/fonts/public-sans/roman.woff2"))
                .unwrap();
        let url = format!(
            "/static/fonts/public-sans/roman.woff2?v={}",
            &hex::encode(sha2::Sha256::digest(&roman))[..16]
        );
        let page = get(app, &host, "/user/login", None).await;
        assert_eq!(preloads(&page.body), 1, "{}", page.body);
        assert!(
            page.body.contains(&format!(
                "<link rel=\"preload\" as=\"font\" type=\"font/woff2\" crossorigin href=\"{url}\">"
            )),
            "{}",
            page.body
        );
        let sheet = get(
            app,
            &host,
            &format!("/_theme/{}.css", linked_sheet(&page.body)),
            None,
        )
        .await;
        assert!(
            sheet.body.contains(&format!("src: url({url})")),
            "{}",
            sheet.body
        );
        assert_eq!(get(app, &host, &url, None).await.status, StatusCode::OK);

        write(
            "theme_settings.mast",
            serde_json::json!({ "font_body": "system-sans" }),
        )
        .await
        .unwrap();
        let page = get(app, &host, "/user/login", None).await;
        assert_eq!(preloads(&page.body), 0, "a system stack preloads nothing");
    });
}

/// `base.html` links, after `base.css`, each theme's own sheet along the
/// `base` chain from the farthest base to the rendering theme, versioned by
/// content, then the site's sheet, and adds no inline style or script.
#[test]
fn a_child_theme_links_its_chain_then_the_sites_sheet() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (host, site) = seed_site(app, "bg27c-link").await;
        choice::write(
            &app.db,
            app.state.theme(),
            site,
            Writer::SiteRole,
            "theme_default",
            "keel".into(),
        )
        .await
        .unwrap();
        let page = get(app, &host, "/user/login", None).await;
        assert_eq!(page.status, StatusCode::OK);
        let at = |needle: &str| {
            page.body
                .find(needle)
                .unwrap_or_else(|| panic!("{needle} not linked in\n{}", page.body))
        };
        let mast_css = std::fs::read(
            common::project_root()
                .join("crates/kernel/tests/fixtures/bg27c_themes/mast/static/css/mast.css"),
        )
        .unwrap();
        let mast_v = &hex::encode(sha2::Sha256::digest(&mast_css))[..16];
        let mast = at(&format!("/static/themes/mast/css/mast.css?v={mast_v}\""));
        let keel = at("/static/themes/keel/css/keel.css?v=");
        let base = at("/static/css/base.css?v=");
        let sheet = at("/_theme/");
        assert!(base < mast && mast < keel && keel < sheet, "{}", page.body);
        assert!(
            !page.body.contains("/static/css/theme.css"),
            "stock look only for stock"
        );
        assert!(!page.body.contains("<style"), "no inline style");
        for script in page.body.split("<script").skip(1) {
            let tag = &script[..script.find('>').unwrap()];
            assert!(tag.contains("src="), "an inline script: <script{tag}>");
        }

        // Every versioned URL is served, under any version: the file's name
        // never changes, so no hashed name 404s.
        for url in [
            format!("/static/themes/mast/css/mast.css?v={mast_v}"),
            "/static/themes/keel/css/keel.css?v=0000000000000000".to_string(),
        ] {
            let got = get(app, &host, &url, None).await;
            assert_eq!(got.status, StatusCode::OK, "{url}");
        }
    });
}

/// BG30q: a theme's own sheet is kept a day only under its own content hash;
/// a stock file reached through the theme, under the install's version. The
/// install's version does not vouch for a theme's file, which can change
/// without it.
#[test]
fn a_theme_sheet_is_kept_a_day_only_under_its_own_version() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let page = get(app, NETWORK_HOST, "/user/login", None).await;
        let at =
            page.body.find("/static/css/base.css?v=").unwrap() + "/static/css/base.css?v=".len();
        let install = &page.body[at..at + page.body[at..].find('"').unwrap()];
        let mast = std::fs::read(
            common::project_root()
                .join("crates/kernel/tests/fixtures/bg27c_themes/mast/static/css/mast.css"),
        )
        .unwrap();
        let own = &hex::encode(sha2::Sha256::digest(&mast))[..16];
        for (address, expected) in [
            (format!("/static/themes/mast/css/mast.css?v={own}"), ONE_DAY),
            ("/static/themes/mast/css/mast.css".to_string(), "no-cache"),
            (
                "/static/themes/mast/css/mast.css?v=0000000000000000".to_string(),
                "no-cache",
            ),
            (
                format!("/static/themes/mast/css/mast.css?v={install}"),
                "no-cache",
            ),
            (
                format!("/static/themes/mast/css/base.css?v={install}"),
                ONE_DAY,
            ),
        ] {
            let sheet = get(app, NETWORK_HOST, &address, None).await;
            assert_eq!(sheet.status, StatusCode::OK, "{address}");
            assert_eq!(
                sheet.header(header::CACHE_CONTROL),
                Some(expected),
                "{address}"
            );
        }
    });
}

/// `theme_asset(path=…)` versions a theme's own file by its content hash,
/// computed at start; a file the theme does not have falls back to the
/// install's version; a path that would need escaping is refused.
#[test]
fn theme_asset_versions_a_theme_file_by_its_content() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (host, site) = seed_site(app, "bg27c-asset").await;
        choice::write(
            &app.db,
            app.state.theme(),
            site,
            Writer::SiteRole,
            "theme_default",
            "keel".into(),
        )
        .await
        .unwrap();
        let render = |template: &'static str| async move {
            trovato_kernel::theme::scope_request_for("/", site, async {
                let mut tera = app.state.theme().tera().clone();
                tera.render_str(template, &tera::Context::new())
            })
            .await
        };
        let mark = std::fs::read(
            common::project_root()
                .join("crates/kernel/tests/fixtures/bg27c_themes/keel/static/img/mark.txt"),
        )
        .unwrap();
        let v = &hex::encode(sha2::Sha256::digest(&mark))[..16];
        let url = render("{{ theme_asset(path='img/mark.txt') | safe }}")
            .await
            .unwrap();
        assert_eq!(url, format!("/static/themes/keel/img/mark.txt?v={v}"));
        assert_eq!(get(app, &host, &url, None).await.status, StatusCode::OK);
        // Inherited from its base: the base's file, by the same rule.
        let inherited = render("{{ theme_asset(path='css/mast.css') | safe }}")
            .await
            .unwrap();
        assert!(inherited.starts_with("/static/themes/keel/css/mast.css?v="));
        assert_eq!(
            get(app, &host, &inherited, None).await.status,
            StatusCode::OK
        );
        let missing = render("{{ theme_asset(path='css/base.css') | safe }}")
            .await
            .unwrap();
        assert_eq!(
            missing,
            format!(
                "/static/themes/keel/css/base.css?v={}",
                render("{{ asset_version() }}").await.unwrap()
            ),
            "a stock file the theme falls back to: the install's version"
        );
        assert!(!missing.contains(trovato_kernel::update_status::running_version()));
        for bad in [
            "{{ theme_asset(path='../x.css') }}",
            "{{ theme_asset(path='img/mark..old.txt') }}",
            "{{ theme_asset(path='/etc/passwd') }}",
            "{{ theme_asset(path='a\"b.css') }}",
            "{{ theme_asset(path='') }}",
        ] {
            assert!(render(bad).await.is_err(), "{bad}");
        }
    });
}

/// A settings save stores the sheet's hash beside the settings, in the same
/// transaction, and bumps `settings_rev`; the page links that hash and the
/// route serves it as immutable. `theme_css.*` is the kernel's: written
/// through the write path by anyone, it is refused.
#[test]
fn a_settings_save_stores_its_sheet_hash_in_the_same_transaction() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (host, site) = seed_site(app, "bg27c-save").await;
        let write = |key: &'static str, value: serde_json::Value| async move {
            choice::write(&app.db, engine, site, Writer::SiteRole, key, value).await
        };
        write("theme_default", "mast".into()).await.unwrap();
        assert!(
            css_row(app, site, "mast").await.is_none(),
            "nothing saved yet"
        );

        write(
            "theme_settings.mast",
            serde_json::json!({ "text_size": 1.15, "line_length": "wide", "font_body": "public-sans" }),
        )
        .await
        .unwrap();
        let row = css_row(app, site, "mast")
            .await
            .expect("theme_css.mast stored");
        assert_eq!(row["compiler"], trovato_kernel::theme::compile::COMPILER);
        assert_eq!(row["settings_rev"], 1);
        let hash = row["sha256"].as_str().unwrap().to_string();
        // The two rows were written by one transaction: NOW() is the
        // transaction's start, so they carry the same time.
        let times: Vec<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
            "SELECT updated FROM site_config WHERE tenant_id = $1 \
             AND key IN ('theme_settings.mast', 'theme_css.mast')",
        )
        .bind(site)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(times.len(), 2);
        assert_eq!(times[0], times[1], "settings and hash in one transaction");

        let page = get(app, &host, "/user/login", None).await;
        assert_eq!(linked_sheet(&page.body), hash);
        let sheet = get(app, &host, &format!("/_theme/{hash}.css"), None).await;
        assert_eq!(sheet.header(header::CACHE_CONTROL), Some(IMMUTABLE));
        assert_eq!(sha256(&sheet.body), hash);
        assert!(sheet.body.contains("--text-scale: 1.15;"), "{}", sheet.body);
        assert!(sheet.body.contains("--measure: 75ch;"), "{}", sheet.body);

        write(
            "theme_settings.mast",
            serde_json::json!({ "density": "airy" }),
        )
        .await
        .unwrap();
        let row = css_row(app, site, "mast").await.unwrap();
        assert_eq!(row["settings_rev"], 2, "every save bumps the revision");
        assert_ne!(row["sha256"], hash);

        for writer in [Writer::SiteRole, Writer::NetworkAdmin] {
            let e = choice::write(
                &app.db,
                engine,
                site,
                writer,
                "theme_css.mast",
                serde_json::json!({ "sha256": "0".repeat(64), "compiler": 1, "settings_rev": 9 }),
            )
            .await
            .unwrap_err();
            assert!(matches!(e, WriteError::NotAllowed(_)), "{e}");
        }
        assert_eq!(css_row(app, site, "mast").await.unwrap()["settings_rev"], 2);
    });
}

/// The route's cache rules: site B's hash asked on site A's host gets A's
/// sheet as `private` and nothing is cached under B's hash; a malformed name
/// is 404; a save on one site leaves the other's cached sheet in place.
#[test]
fn another_sites_hash_gets_this_sites_sheet_privately() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (host_a, site_a) = seed_site(app, "bg27c-a").await;
        let (host_b, site_b) = seed_site(app, "bg27c-b").await;
        for (site, size) in [(site_a, 1.05), (site_b, 1.25)] {
            choice::write(
                &app.db,
                engine,
                site,
                Writer::SiteRole,
                "theme_settings.stock",
                serde_json::json!({ "text_size": size }),
            )
            .await
            .unwrap();
        }
        let hash_a = linked_sheet(&get(app, &host_a, "/user/login", None).await.body);
        let hash_b = linked_sheet(&get(app, &host_b, "/user/login", None).await.body);
        assert_ne!(hash_a, hash_b);
        let own_b = get(app, &host_b, &format!("/_theme/{hash_b}.css"), None).await;
        assert_eq!(own_b.header(header::CACHE_CONTROL), Some(IMMUTABLE));
        let own_a = get(app, &host_a, &format!("/_theme/{hash_a}.css"), None).await;
        assert_eq!(own_a.header(header::CACHE_CONTROL), Some(IMMUTABLE));

        let cached_before = engine.sheets().len();
        let cross = get(app, &host_a, &format!("/_theme/{hash_b}.css"), None).await;
        assert_eq!(cross.status, StatusCode::OK);
        assert_eq!(cross.header(header::CACHE_CONTROL), Some(PRIVATE));
        assert_eq!(cross.body, own_a.body, "site A's sheet, from the host");
        assert!(cross.body.contains("--text-scale: 1.05;"));
        assert!(
            !engine.sheets().contains(site_a, &hash_b),
            "nothing under B's hash"
        );
        assert_eq!(engine.sheets().len(), cached_before, "nothing inserted");
        let unknown = "a".repeat(64);
        let other = get(app, &host_a, &format!("/_theme/{unknown}.css"), None).await;
        assert_eq!(other.header(header::CACHE_CONTROL), Some(PRIVATE));
        assert_eq!(other.body, own_a.body);
        assert!(!engine.sheets().contains(site_a, &unknown));

        for bad in [
            format!("/_theme/{}.css", hash_a.to_uppercase()),
            format!("/_theme/{}.css", &hash_a[1..]),
            format!("/_theme/{hash_a}"),
            format!("/_theme/{hash_a}.css.map"),
            format!("/_theme/{hash_a}x.css"),
        ] {
            let got = get(app, &host_a, &bad, None).await;
            assert_eq!(got.status, StatusCode::NOT_FOUND, "{bad}");
            assert_ne!(got.header(header::CACHE_CONTROL), Some(IMMUTABLE), "{bad}");
        }
        // No name at all: the trailing slash redirect, never a sheet.
        let bare = get(app, &host_a, "/_theme/", None).await;
        assert_ne!(bare.status, StatusCode::OK);
        assert!(!bare.body.contains("--text-scale"));

        // A save on A: B's cached sheet stays; A's new sheet is its own.
        assert!(engine.sheets().contains(site_b, &hash_b));
        choice::write(
            &app.db,
            engine,
            site_a,
            Writer::SiteRole,
            "theme_settings.stock",
            serde_json::json!({ "text_size": 1.1 }),
        )
        .await
        .unwrap();
        assert!(
            engine.sheets().contains(site_b, &hash_b),
            "B's entry survives A's save"
        );
        let new_a = linked_sheet(&get(app, &host_a, "/user/login", None).await.body);
        assert_ne!(new_a, hash_a);
        let old_a = get(app, &host_a, &format!("/_theme/{hash_a}.css"), None).await;
        assert_eq!(
            old_a.header(header::CACHE_CONTROL),
            Some(PRIVATE),
            "a page cached before the save gets the new sheet, privately"
        );
        assert!(old_a.body.contains("--text-scale: 1.1;"));
    });
}

/// A stored hash the settings beside it do not compile to is never linked
/// nor served as `immutable`: neither one a config import wrote back beside
/// other settings, while the old sheet is still in the memory cache, nor
/// one another compiler wrote. The page links this binary's compilation of
/// the settings, the old hash gets that sheet as `private`, and the row is
/// brought up to date on the first serve.
#[test]
fn a_stale_hash_after_a_compiler_change_is_never_immutable() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (host, site) = seed_site(app, "bg27c-stale").await;
        choice::write(
            &app.db,
            engine,
            site,
            Writer::SiteRole,
            "theme_settings.stock",
            serde_json::json!({ "density": "compact" }),
        )
        .await
        .unwrap();
        let old = linked_sheet(&get(app, &host, "/user/login", None).await.body);
        let got = get(app, &host, &format!("/_theme/{old}.css"), None).await;
        assert_eq!(got.header(header::CACHE_CONTROL), Some(IMMUTABLE));
        assert!(
            engine.sheets().contains(site, &old),
            "the old sheet is cached"
        );

        // A config import: other settings, and the old row written back.
        let compiler = trovato_kernel::theme::compile::COMPILER;
        SiteConfig::set_for_tenant(
            &app.db,
            "theme_settings.stock",
            serde_json::json!({ "v": 1, "values": { "density": "airy" } }),
            site,
        )
        .await
        .unwrap();
        SiteConfig::set_for_tenant(
            &app.db,
            "theme_css.stock",
            serde_json::json!({ "sha256": old, "compiler": compiler, "settings_rev": 1 }),
            site,
        )
        .await
        .unwrap();
        registry::load_active(&app.db, engine).await;
        let new = linked_sheet(&get(app, &host, "/user/login", None).await.body);
        assert_ne!(new, old, "the stored hash of other settings is not linked");
        let stale = get(app, &host, &format!("/_theme/{old}.css"), None).await;
        assert_eq!(stale.status, StatusCode::OK);
        assert_eq!(stale.header(header::CACHE_CONTROL), Some(PRIVATE));
        assert_eq!(sha256(&stale.body), new, "the current sheet");
        assert!(stale.body.contains("--leading: 1.7;"), "{}", stale.body);
        let now = get(app, &host, &format!("/_theme/{new}.css"), None).await;
        assert_eq!(now.header(header::CACHE_CONTROL), Some(IMMUTABLE));
        assert_eq!(sha256(&now.body), new);
        wait_for_row(app, site, &new).await;
        let row = css_row(app, site, "stock").await.unwrap();
        assert_eq!(row["settings_rev"], 1, "at the revision it compiled");
        assert_eq!(row["compiler"], compiler);

        // An older compiler's row for these very bytes, with the sheet
        // already in the memory cache: the next request for it repairs the
        // row, with no restart and no save.
        assert!(engine.sheets().contains(site, &new));
        SiteConfig::set_for_tenant(
            &app.db,
            "theme_css.stock",
            serde_json::json!({ "sha256": new, "compiler": 0, "settings_rev": 1 }),
            site,
        )
        .await
        .unwrap();
        registry::load_active(&app.db, engine).await;
        assert!(engine.site_theme(site).sheet.needs_store);
        let warm = get(app, &host, &format!("/_theme/{new}.css"), None).await;
        assert_eq!(warm.header(header::CACHE_CONTROL), Some(IMMUTABLE));
        wait_for_row_compiler(app, site, compiler).await;
        assert_eq!(
            css_row(app, site, "stock").await.unwrap()["sha256"],
            new.as_str()
        );

        // A row another compiler wrote: the page links this binary's hash,
        // and the other one is private.
        let other = "b".repeat(64);
        SiteConfig::set_for_tenant(
            &app.db,
            "theme_css.stock",
            serde_json::json!({ "sha256": other, "compiler": compiler + 1, "settings_rev": 1 }),
            site,
        )
        .await
        .unwrap();
        registry::load_active(&app.db, engine).await;
        assert_eq!(engine.site_theme(site).sheet.sha256, new);
        let got = get(app, &host, &format!("/_theme/{other}.css"), None).await;
        assert_eq!(got.header(header::CACHE_CONTROL), Some(PRIVATE));
        assert!(!engine.sheets().contains(site, &other));
    });
}

/// The compare and swap: a recompile stores its hash only where the row
/// still holds the revision it compiled and no newer compiler wrote it.
#[test]
fn a_recompile_never_overwrites_a_later_save_or_a_newer_compiler() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (_, site) = seed_site(app, "bg27c-cas").await;
        let save = |size: f64| async move {
            choice::write(
                &app.db,
                engine,
                site,
                Writer::SiteRole,
                "theme_settings.stock",
                serde_json::json!({ "text_size": size }),
            )
            .await
            .unwrap();
        };
        let compiler = trovato_kernel::theme::compile::COMPILER;
        let recompile = |sha: &'static str, rev: i64, compiler: u32| async move {
            choice::store_recompiled(&app.db, site, "stock", &sha.repeat(64), rev, compiler)
                .await
                .unwrap()
        };

        // No row yet (settings saved before part (c)): a recompile inserts.
        assert!(recompile("1", 0, compiler).await);
        assert_eq!(
            css_row(app, site, "stock").await.unwrap()["settings_rev"],
            0
        );

        save(1.05).await; // rev 1
        let saved = css_row(app, site, "stock").await.unwrap();
        assert_eq!(saved["settings_rev"], 1);
        // A recompile that read the settings at rev 0, landing after the save:
        // refused, the save keeps its own hash.
        assert!(!recompile("2", 0, compiler).await);
        assert_eq!(css_row(app, site, "stock").await.unwrap(), saved);

        // At the current revision: stored.
        assert!(recompile("3", 1, compiler).await);
        assert_eq!(
            css_row(app, site, "stock").await.unwrap()["sha256"],
            "3".repeat(64)
        );
        // The same again changes nothing.
        assert!(!recompile("3", 1, compiler).await);

        // A newer compiler's row: an older binary never overwrites it, and
        // the newer one may repair its own.
        assert!(recompile("4", 1, compiler + 1).await);
        assert!(!recompile("5", 1, compiler).await);
        let row = css_row(app, site, "stock").await.unwrap();
        assert_eq!(row["sha256"], "4".repeat(64));
        assert_eq!(row["compiler"], compiler + 1);
        assert!(recompile("6", 1, compiler + 1).await);

        // A save always writes its own hash, whatever compiler wrote last.
        save(1.2).await;
        let row = css_row(app, site, "stock").await.unwrap();
        assert_eq!(row["settings_rev"], 2);
        assert_eq!(row["compiler"], compiler);
        assert!(
            choice::store_recompiled(&app.db, site, "stock", "not a hash", 2, compiler)
                .await
                .is_err()
        );
    });
}

/// No response on the route sets a cookie: not for a session that has just
/// signed in; and when a layer outside the route sets one anyway (the
/// session layer clearing an unknown session cookie), the response is
/// `private`, never `public`.
#[test]
fn no_sheet_response_sets_a_cookie_or_is_public_with_one() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let suffix = &uuid::Uuid::now_v7().simple().to_string()[16..];
        let name = format!("bg27c-reader-{suffix}");
        seed_user(app, &name).await;
        let ip = common::test_ip_for(&name);
        app.state.rate_limiter().reset("login", &ip).await.ok();
        let login = app
            .request(
                Request::post("/user/login/json")
                    .header("host", NETWORK_HOST)
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &ip)
                    .body(Body::from(
                        serde_json::json!({ "username": name, "password": "test-password-123" })
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(login.status(), StatusCode::OK);
        let cookie = common::extract_cookies(&login);
        assert!(!cookie.is_empty());

        let hash = linked_sheet(&get(app, NETWORK_HOST, "/user/login", None).await.body);
        let path = format!("/_theme/{hash}.css");
        for cookie in [None, Some(cookie.as_str())] {
            let got = get(app, NETWORK_HOST, &path, cookie).await;
            assert_eq!(got.status, StatusCode::OK);
            assert!(
                got.headers.get(header::SET_COOKIE).is_none(),
                "{cookie:?}: {:?}",
                got.headers
            );
            assert_eq!(got.header(header::CACHE_CONTROL), Some(IMMUTABLE));
        }

        // A cookie naming no session: the session layer answers with a
        // removal `Set-Cookie`, so the sheet goes out private.
        let unknown = format!(
            "{}=AAAAAAAAAAAAAAAAAAAAAA",
            trovato_kernel::session::SESSION_COOKIE_NAME
        );
        let got = get(app, NETWORK_HOST, &path, Some(&unknown)).await;
        assert_eq!(got.status, StatusCode::OK);
        assert!(
            got.headers.get(header::SET_COOKIE).is_some(),
            "{:?}",
            got.headers
        );
        assert_eq!(got.header(header::CACHE_CONTROL), Some(PRIVATE));
    });
}

/// `_theme` is reserved: no redirect or alias may claim it.
#[test]
fn the_theme_prefix_is_reserved() {
    use trovato_kernel::services::reserved_path::is_reserved_path;
    assert!(is_reserved_path("/_theme"));
    assert!(is_reserved_path(&format!("/_theme/{}.css", "a".repeat(64))));
    assert!(!is_reserved_path("/_themes"));
}

/// `trovato theme set` refuses what a save refuses, in the save's own words,
/// and then stores nothing; what it sets, the site's pages draw, with the
/// theme's structural options as classes on `<body>`.
#[test]
fn the_theme_command_refuses_and_sets_as_a_save_does() {
    use serde_json::json;
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (host, site) = seed_site(app, "bg27fb-cmd").await;
        let set = |theme: &'static str, settings: Option<serde_json::Value>| {
            choice::set_for_host(&app.db, engine, &host, theme, settings)
        };
        choice::write(
            &app.db,
            engine,
            DEFAULT_TENANT_ID,
            Writer::NetworkAdmin,
            "themes_offered",
            json!(["mast"]),
        )
        .await
        .unwrap();

        let invalid = json!({ "post_list": "titles" });
        let cases = [
            ("keel", None, "theme_default", json!("keel")),
            (
                "mast",
                Some(invalid.clone()),
                "theme_settings.mast",
                invalid,
            ),
        ];
        for (theme, settings, key, value) in cases {
            let saved = choice::write(&app.db, engine, site, Writer::NetworkAdmin, key, value)
                .await
                .unwrap_err();
            let refused = set(theme, settings).await.unwrap_err();
            assert!(matches!(refused, WriteError::Refused(_)), "{refused}");
            assert_eq!(refused.to_string(), saved.to_string());
        }
        assert_eq!(engine.site_theme(site).theme, "stock", "nothing stored");
        let e = choice::set_for_host(&app.db, engine, "nowhere.invalid", "mast", None)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("nowhere.invalid"), "{e}");

        assert_eq!(
            set("mast", Some(json!({ "post_list": "full" })))
                .await
                .unwrap(),
            site
        );
        assert_eq!(engine.site_theme(site).theme, "mast");
        let page = get(app, &host, "/user/login", None).await;
        assert!(
            page.body.contains("<body class=\"theme-list--full\">"),
            "{}",
            page.body
        );
        let stock = get(app, NETWORK_HOST, "/user/login", None).await;
        assert!(stock.body.contains("<body>\n"), "stock: {}", stock.body);
    });
}
