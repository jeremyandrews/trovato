#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Themes part (b): each site's own theme in one process, no default tenant
//! fallback, `base` inheritance served end to end, and the theme key write
//! path (`docs/design/themes.md`, "Settings schema (part (b))" and
//! "Inheritance (part (b))").
//!
//! Fixture themes: `tests/fixtures/themes/lakeside` and
//! `tests/fixtures/bg27b_themes`: `harbour` (settings, palettes, its own
//! stylesheet in `base.html`), `cove` (a child of harbour, `extra_only`, no
//! templates of its own) and `loopy` (its base is itself: refused).
//!
//! Requires Postgres + Redis. Builds its own app in `host` resolution mode,
//! once for the file.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::SiteConfig;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::theme::registry;

const NETWORK_HOST: &str = "network.theme-choice-test.invalid";
const BASE_DOMAIN: &str = "theme-choice-test.invalid";
const DOMAIN_CHECK_SECRET: &str = "theme-choice-test-domain-check-secret-0123456789";

const LAKESIDE_CSS: &str = "/static/themes/lakeside/css/lakeside.css";
const HARBOUR_CSS: &str = "/static/themes/harbour/css/harbour.css";

/// Every theme key a test here writes. The network keys and the default
/// tenant's rows are shared by the whole file, so the tests take turns.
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
                    config.themes_dirs = vec![
                        root.join("crates/kernel/tests/fixtures/themes"),
                        root.join("crates/kernel/tests/fixtures/bg27b_themes"),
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
        .expect("theme choice test app init thread panicked")
    })
}

/// Take the file's lock, and when the test ends delete every theme row it
/// may have written (the default tenant's and the sites'), reload the map,
/// and let any late generation bump land while the lock is still held.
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
            "DELETE FROM site_config WHERE key = ANY($1) OR starts_with(key, 'theme_settings.') \
             OR (tenant_id = $2 AND starts_with(key, 'theme_css.'))",
        )
        .bind(THEME_KEYS.iter().map(|k| k.to_string()).collect::<Vec<_>>())
        .bind(DEFAULT_TENANT_ID)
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

/// A site through the production service, routed; removed with its own
/// `site_config` rows when the test ends.
async fn seed_site(app: &'static TestApp, label: &str) -> (String, uuid::Uuid) {
    let suffix = &uuid::Uuid::now_v7().simple().to_string()[16..];
    let machine_name = format!("{label}-{suffix}");
    let owner_name = format!("bg27b-owner-{suffix}");
    app.create_test_user(
        &owner_name,
        "test-password-123",
        &format!("{owner_name}@example.com"),
    )
    .await;
    let owner: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&owner_name)
        .fetch_one(&app.db)
        .await
        .unwrap();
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
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(owner)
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

/// `GET path` on `host`, the body with `/` unescaped.
async fn page(app: &TestApp, host: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request(
            Request::get(path)
                .header("host", host)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
    )
}

/// Two sites on two hosts render their own themes in the same process, and
/// the network host its own: one site's choice never reaches another, and a
/// site with no choice of its own does not get the default tenant's.
#[test]
fn two_sites_on_two_hosts_render_their_own_themes() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (host_a, site_a) = seed_site(app, "bg27b-a").await;
        let (host_b, site_b) = seed_site(app, "bg27b-b").await;
        let (host_c, _) = seed_site(app, "bg27b-c").await;

        SiteConfig::set_for_tenant(&app.db, "theme_default", "lakeside".into(), site_a)
            .await
            .unwrap();
        SiteConfig::set_for_tenant(&app.db, "theme_default", "harbour".into(), site_b)
            .await
            .unwrap();
        SiteConfig::set(&app.db, "theme_default", "harbour".into())
            .await
            .unwrap();
        registry::load_active(&app.db, app.state.theme()).await;

        let (status, a) = page(app, &host_a, "/user/login").await;
        assert_eq!(status, StatusCode::OK);
        assert!(a.contains(LAKESIDE_CSS), "site A draws Lakeside");
        assert!(!a.contains(HARBOUR_CSS), "and nothing of Harbour");

        let (_, b) = page(app, &host_b, "/user/login").await;
        assert!(b.contains(HARBOUR_CSS), "site B draws Harbour");
        assert!(!b.contains(LAKESIDE_CSS), "and nothing of Lakeside");
        // Harbour replaces base.html and has palettes: its template links
        // the site's sheet after its own and carries the colour scheme.
        let own = b.find(HARBOUR_CSS).unwrap();
        let sheet = b
            .find("href=\"/_theme/")
            .expect("site B links its own sheet");
        assert!(sheet > own, "after Harbour's sheet, so it wins");
        assert!(b.contains("data-scheme-default=\"device\""));
        assert!(b.contains("/static/js/scheme.js"));
        assert!(b.contains("<fieldset class=\"scheme-choice\" hidden>"));
        assert!(
            !a.contains("scheme-choice") && !a.contains("scheme.js"),
            "Lakeside has no palettes"
        );

        // Site C stores nothing: the network default, which is unset, so
        // stock; never the default tenant's Harbour.
        let (_, c) = page(app, &host_c, "/user/login").await;
        assert!(!c.contains(HARBOUR_CSS), "no default tenant fallback");
        assert!(!c.contains(LAKESIDE_CSS));
        assert!(
            !c.contains("theme-harbour") && !c.contains("theme-lakeside"),
            "stock's base.html"
        );

        // The network host is the default tenant.
        let (_, network) = page(app, NETWORK_HOST, "/user/login").await;
        assert!(network.contains(HARBOUR_CSS), "the default tenant's own");

        // And again A, after the others: no state carried between requests.
        let (_, a) = page(app, &host_a, "/user/login").await;
        assert!(a.contains(LAKESIDE_CSS) && !a.contains(HARBOUR_CSS));
    });
}

/// A render with no site in scope (a background task) uses stock, never
/// the default tenant's theme.
#[test]
fn a_render_with_no_site_in_scope_is_stock() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        SiteConfig::set(&app.db, "theme_default", "lakeside".into())
            .await
            .unwrap();
        registry::load_active(&app.db, app.state.theme()).await;

        let mut context = tera::Context::new();
        context.insert("title", "Probe");
        context.insert("content", "<p>probe</p>");
        let render = || {
            app.state
                .theme()
                .tera()
                .render("base.html", &context)
                .unwrap()
                .replace("&#x2F;", "/")
        };
        let inside = trovato_kernel::theme::scope_request("/", async { render() }).await;
        assert!(
            inside.contains(LAKESIDE_CSS),
            "a request on the default tenant"
        );
        let outside = render();
        assert!(
            !outside.contains(LAKESIDE_CSS),
            "outside any scope: stock, not the default tenant's Lakeside"
        );
        assert!(outside.contains("/static/css/theme.css"));
    });
}

/// `base`: a child's templates and static files fall back along the chain
/// to stock; a theme whose base chain is a cycle is refused and listed with
/// its reason.
#[test]
fn a_child_theme_falls_back_along_its_base_and_a_cycle_is_refused() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        // Cove is extra_only: offered to the default tenant through its own
        // themes_extra.
        SiteConfig::set(&app.db, "themes_extra", serde_json::json!(["cove"]))
            .await
            .unwrap();
        SiteConfig::set(&app.db, "theme_default", "cove".into())
            .await
            .unwrap();
        registry::load_active(&app.db, app.state.theme()).await;

        let (status, html) = page(app, NETWORK_HOST, "/user/login").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains(HARBOUR_CSS),
            "Cove has no base.html: Harbour's draws it"
        );
        assert!(
            html.contains(r#"<body class="theme-harbour">"#),
            "Harbour's base.html, not stock's"
        );

        let (status, css) = page(app, NETWORK_HOST, "/static/themes/cove/css/cove.css").await;
        assert_eq!(status, StatusCode::OK);
        assert!(css.contains(".theme-cove"));
        let (status, css) = page(app, NETWORK_HOST, "/static/themes/cove/css/harbour.css").await;
        assert_eq!(status, StatusCode::OK, "a base's static file");
        assert!(css.contains(".theme-harbour"));
        let (status, _) = page(app, NETWORK_HOST, "/static/themes/cove/css/base.css").await;
        assert_eq!(status, StatusCode::OK, "stock's, at the end of the chain");
        let (status, _) = page(
            app,
            NETWORK_HOST,
            "/static/themes/cove/../harbour/theme.toml",
        )
        .await;
        assert_ne!(status, StatusCode::OK);

        assert!(app.state.theme().theme("loopy").is_none(), "never loaded");
        let reason = app
            .state
            .theme()
            .refusal("loopy")
            .expect("listed as refused");
        assert!(reason.contains("cycle"), "{reason}");
    });
}

// Everything below uses part (b)'s own API (`theme::choice`,
// `theme::settings`, `SiteConfig::get_own_for_tenant`), so it does not
// compile on `main`.

use trovato_kernel::theme::choice::{self, WriteError, Writer};
use trovato_kernel::theme::settings::{PostList, Scheme, ThemeSchema};

/// `get_own_for_tenant` reads a tenant's own row only: never the default
/// tenant's, and never an `env:` reference resolved, for the default tenant
/// too.
#[test]
fn get_own_for_tenant_never_falls_back_and_never_resolves() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (_, site) = seed_site(app, "bg27b-own").await;
        let key = "theme_default";
        SiteConfig::set(&app.db, key, "env:HOME".into())
            .await
            .unwrap();
        assert_eq!(
            SiteConfig::get_own_for_tenant(&app.db, key, site)
                .await
                .unwrap(),
            None,
            "the site has no row: none, not the default tenant's"
        );
        assert_eq!(
            SiteConfig::get_for_tenant(&app.db, key, site)
                .await
                .unwrap(),
            Some("env:HOME".into()),
            "unlike get_for_tenant, which falls back"
        );
        assert_eq!(
            SiteConfig::get_own_for_tenant(&app.db, key, DEFAULT_TENANT_ID)
                .await
                .unwrap(),
            Some("env:HOME".into()),
            "the default tenant's own value as stored, not resolved"
        );
        SiteConfig::set_for_tenant(&app.db, key, "literal:x".into(), site)
            .await
            .unwrap();
        assert_eq!(
            SiteConfig::get_own_for_tenant(&app.db, key, site)
                .await
                .unwrap(),
            Some("literal:x".into())
        );
    });
}

/// The site role allowlist: a site's theme choice and settings, nothing
/// network wide.
#[test]
fn the_site_role_allowlist_holds_only_the_site_theme_keys() {
    for key in ["theme_default", "theme_settings.harbour"] {
        assert!(SiteConfig::site_role_may_write(key), "{key}");
    }
    for key in [
        "themes_extra",
        "themes_offered",
        "theme_network_default",
        "theme_admin",
        "theme_css.harbour",
        "theme_settings.",
        "user_registration",
    ] {
        assert!(!SiteConfig::site_role_may_write(key), "{key}");
    }
}

/// The write checks: who may write what, offered themes, `extra_only`,
/// validation, and each write applied at once.
#[test]
fn theme_writes_are_checked_and_applied() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (_, site) = seed_site(app, "bg27b-write").await;
        let write = |tenant, writer, key: &'static str, value: serde_json::Value| async move {
            choice::write(&app.db, engine, tenant, writer, key, value).await
        };

        // A site role writes its own choice; it is applied at once.
        write(site, Writer::SiteRole, "theme_default", "harbour".into())
            .await
            .unwrap();
        assert_eq!(engine.site_theme(site).theme, "harbour");
        assert_eq!(engine.site_theme(DEFAULT_TENANT_ID).theme, "stock");

        // Network only and kernel keys are not a site role's.
        for key in [
            "themes_extra",
            "themes_offered",
            "theme_network_default",
            "theme_css.harbour",
        ] {
            let e = write(site, Writer::SiteRole, key, serde_json::json!(["cove"]))
                .await
                .unwrap_err();
            assert!(matches!(e, WriteError::NotAllowed(_)), "{key}: {e}");
        }
        // A network key is never a site's, whoever writes it.
        let e = write(
            site,
            Writer::NetworkAdmin,
            "themes_offered",
            serde_json::json!(["stock"]),
        )
        .await
        .unwrap_err();
        assert!(matches!(e, WriteError::NotAllowed(_)), "{e}");

        // An extra_only theme is not offered, nor installable network wide.
        let e = write(site, Writer::SiteRole, "theme_default", "cove".into())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("not offered"), "{e}");
        assert!(e.to_string().contains("stock, harbour, lakeside"), "{e}");
        for key in ["themes_offered", "theme_network_default"] {
            let value = if key == "themes_offered" {
                serde_json::json!(["cove"])
            } else {
                "cove".into()
            };
            let e = write(DEFAULT_TENANT_ID, Writer::NetworkAdmin, key, value)
                .await
                .unwrap_err();
            assert!(matches!(e, WriteError::Refused(_)), "{key}: {e}");
        }
        let e = write(site, Writer::SiteRole, "theme_default", "nonesuch".into())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("not installed"), "{e}");

        // Once in the site's extras, the site may choose it.
        write(
            site,
            Writer::NetworkAdmin,
            "themes_extra",
            serde_json::json!(["cove"]),
        )
        .await
        .unwrap();
        write(site, Writer::SiteRole, "theme_default", "cove".into())
            .await
            .unwrap();
        assert_eq!(engine.site_theme(site).theme, "cove");

        // Offering only lakeside: harbour is refused, naming what is offered;
        // a network default outside it is refused.
        write(
            DEFAULT_TENANT_ID,
            Writer::NetworkAdmin,
            "themes_offered",
            serde_json::json!(["lakeside"]),
        )
        .await
        .unwrap();
        let e = write(site, Writer::SiteRole, "theme_default", "harbour".into())
            .await
            .unwrap_err();
        assert_eq!(
            e.to_string(),
            "The theme harbour is not offered to this site. The themes offered are: lakeside, cove."
        );
        let e = write(
            DEFAULT_TENANT_ID,
            Writer::NetworkAdmin,
            "theme_network_default",
            "harbour".into(),
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("not offered"), "{e}");
        write(
            DEFAULT_TENANT_ID,
            Writer::NetworkAdmin,
            "theme_network_default",
            "lakeside".into(),
        )
        .await
        .unwrap();
        assert_eq!(
            engine.site_theme(uuid::Uuid::now_v7()).theme,
            "lakeside",
            "a site with no choice: the network default"
        );

        // Settings: validated, stored resolved, applied; refused when the
        // theme is not offered to the site or a value does not validate.
        let stored = write(
            site,
            Writer::SiteRole,
            "theme_settings.cove",
            serde_json::json!({ "scheme": "dark", "post_list": "full" }),
        )
        .await
        .unwrap();
        assert_eq!(stored["v"], 1);
        assert_eq!(stored["values"]["palette"], "secca", "cove's default");
        let settings = engine.site_theme(site).settings;
        assert_eq!(settings.scheme, Scheme::Dark);
        assert_eq!(settings.post_list, Some(PostList::Full));
        for (key, value) in [
            (
                "theme_settings.cove",
                serde_json::json!({ "post_list": "log" }),
            ),
            ("theme_settings.cove", serde_json::json!({ "logo": "x" })),
            ("theme_settings.cove", serde_json::json!({ "text_size": 2 })),
            (
                "theme_settings.harbour",
                serde_json::json!({ "scheme": "dark" }),
            ),
        ] {
            let e = write(site, Writer::SiteRole, key, value.clone())
                .await
                .unwrap_err();
            assert!(matches!(e, WriteError::Refused(_)), "{key} {value}: {e}");
        }
        assert_eq!(
            engine.site_theme(site).settings.post_list,
            Some(PostList::Full),
            "a refused write changes nothing"
        );
    });
}

/// The read path: a stored value that no longer validates is that field's
/// default alone; an unknown key is ignored; a site with no settings has the
/// theme's defaults, never the default tenant's.
#[test]
fn stored_settings_are_read_per_field_and_never_another_sites() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (_, site) = seed_site(app, "bg27b-read").await;
        let (_, other) = seed_site(app, "bg27b-other").await;
        for tenant in [DEFAULT_TENANT_ID, site, other] {
            SiteConfig::set_for_tenant(&app.db, "theme_default", "harbour".into(), tenant)
                .await
                .unwrap();
        }
        SiteConfig::set(
            &app.db,
            "theme_settings.harbour",
            serde_json::json!({ "v": 1, "values": { "scheme": "light", "post_list": "cards" } }),
        )
        .await
        .unwrap();
        SiteConfig::set_for_tenant(
            &app.db,
            "theme_settings.harbour",
            serde_json::json!({ "v": 1, "values": {
                "scheme": "dark", "post_list": "grid", "palette": "gone", "mystery": 1
            } }),
            site,
        )
        .await
        .unwrap();
        registry::load_active(&app.db, engine).await;

        let mine = engine.site_theme(site).settings;
        assert_eq!(mine.scheme, Scheme::Dark, "the good field is kept");
        assert_eq!(mine.post_list, Some(PostList::Log), "harbour's default");
        assert_eq!(mine.palette.as_deref(), Some("bonaccia"));
        let theirs = engine.site_theme(other).settings;
        assert_eq!(theirs.scheme, Scheme::Device, "harbour's defaults");
        assert_eq!(
            theirs.post_list,
            Some(PostList::Log),
            "not the default tenant's cards"
        );

        // No scope: stock defaults, none of the default tenant's settings.
        let outside = engine.current_settings();
        assert_eq!(outside.post_list, None);
        assert_eq!(outside.scheme, ThemeSchema::default().defaults.scheme);
        let inside =
            trovato_kernel::theme::scope_request("/", async { engine.current_settings() }).await;
        assert_eq!(
            inside.post_list,
            Some(PostList::Cards),
            "the default tenant's own"
        );
    });
}

/// A theme write bumps the `Themes` generation, and a server that did not
/// make the write picks it up from the bump without a restart: here the row
/// is written behind this server's back, as another server's write is, and
/// only the bump makes it visible.
#[test]
fn a_theme_write_bumps_the_generation_and_other_servers_pick_it_up() {
    run_test(async {
        use trovato_kernel::cache::generation::{CacheKind, bump, current};
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (_, site) = seed_site(app, "bg27b-bump").await;
        common::settle_cache_generations().await;

        let before = current(app.state.redis(), CacheKind::Themes)
            .await
            .unwrap_or(0);
        choice::write(
            &app.db,
            engine,
            site,
            Writer::SiteRole,
            "theme_default",
            "lakeside".into(),
        )
        .await
        .unwrap();
        common::settle_cache_generations().await;
        let after = current(app.state.redis(), CacheKind::Themes)
            .await
            .unwrap_or(0);
        assert!(
            after > before,
            "the write bumped Themes: {before} then {after}"
        );

        // Another server's write: the row changes, then the bump.
        sqlx::query(
            "UPDATE site_config SET value = '\"harbour\"' WHERE tenant_id = $1 AND key = 'theme_default'",
        )
        .bind(site)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(engine.site_theme(site).theme, "lakeside", "not yet seen");
        bump(CacheKind::Themes);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while engine.site_theme(site).theme != "harbour" {
            assert!(
                std::time::Instant::now() < deadline,
                "the bump did not rebuild this server's theme map within 10 s"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });
}

/// Wait until `site` renders with `theme` on this server.
async fn wait_for_site_theme(app: &TestApp, site: uuid::Uuid, theme: &str, what: &str) {
    let engine = app.state.theme();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while engine.site_theme(site).theme != theme {
        assert!(
            std::time::Instant::now() < deadline,
            "{what} did not rebuild the theme map within 10 s: {} is not {theme}",
            engine.site_theme(site).theme
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A theme key written outside `choice::write` (the site config model, a
/// config import) still rebuilds every server's theme map: the write bumps
/// `Themes`, not only the site config generation.
#[test]
fn a_theme_key_written_through_site_config_or_config_storage_rebuilds_the_map() {
    run_test(async {
        use trovato_kernel::config_storage::ConfigEntity;
        let app = app();
        take_turn(app).await;
        let (_, chooser) = seed_site(app, "bg27b-direct").await;
        let (_, bystander) = seed_site(app, "bg27b-direct-none").await;
        common::settle_cache_generations().await;
        assert_eq!(app.state.theme().site_theme(chooser).theme, registry::STOCK);

        SiteConfig::set_for_tenant(&app.db, "theme_default", "harbour".into(), chooser)
            .await
            .unwrap();
        wait_for_site_theme(app, chooser, "harbour", "SiteConfig::set_for_tenant").await;

        let storage = app.state.config_storage();
        storage
            .save(&ConfigEntity::Variable {
                key: "theme_network_default".to_string(),
                value: "harbour".into(),
            })
            .await
            .unwrap();
        wait_for_site_theme(app, bystander, "harbour", "a config storage save").await;

        storage
            .delete("variable", "theme_network_default")
            .await
            .unwrap();
        wait_for_site_theme(app, bystander, registry::STOCK, "a config storage delete").await;

        SiteConfig::set(&app.db, "theme_network_default", "harbour".into())
            .await
            .unwrap();
        wait_for_site_theme(app, bystander, "harbour", "SiteConfig::set").await;
        SiteConfig::delete(&app.db, "theme_network_default")
            .await
            .unwrap();
        wait_for_site_theme(app, bystander, registry::STOCK, "SiteConfig::delete").await;
    });
}

/// Choosing the site's theme on the appearance screen applies the settings
/// the site saved for that theme at once, not that theme's defaults until
/// the next rebuild.
#[test]
fn saving_the_active_theme_applies_its_saved_settings_at_once() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        SiteConfig::set(
            &app.db,
            "theme_settings.harbour",
            serde_json::json!({ "v": 1, "values": { "post_list": "cards" } }),
        )
        .await
        .unwrap();
        registry::save_active(
            &app.db,
            engine,
            &trovato_kernel::theme::ActiveThemes {
                default: "harbour".to_string(),
                admin: registry::STOCK.to_string(),
            },
        )
        .await
        .unwrap();
        let site = engine.site_theme(DEFAULT_TENANT_ID);
        assert_eq!(site.theme, "harbour");
        assert_eq!(
            site.settings.post_list,
            Some(PostList::Cards),
            "the saved settings, not harbour's default log"
        );
    });
}

/// The offered check the appearance screen and every theme write make: a
/// store that cannot be read refuses the choice, never offers every theme.
#[test]
fn the_offered_check_refuses_when_the_store_cannot_be_read() {
    run_test(async {
        let unreachable = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_secs(2))
            .connect_lazy("postgres://trovato:trovato@127.0.0.1:1/trovato")
            .expect("lazy pool");
        let themes = vec![registry::ThemeInfo::stock()];
        let result =
            choice::check_stored_choice(&unreachable, &themes, DEFAULT_TENANT_ID, registry::STOCK)
                .await;
        assert!(
            matches!(result, Err(WriteError::Storage(_))),
            "an unreadable store is an error: {result:?}"
        );
    });
}

/// An owner's own colours, written as their site's theme settings, reach
/// that site's sheet only, compiled in both modes with no string of theirs
/// in it; colours that cannot be made readable are refused; turning them
/// off links the very sheet the site had before.
#[test]
fn own_colours_reach_only_their_sites_sheet_and_turn_off_to_the_same_bytes() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (host, site) = seed_site(app, "bg87a-own").await;
        let (_, other) = seed_site(app, "bg87a-other").await;
        let write = |tenant, key: &'static str, value: serde_json::Value| async move {
            choice::write(&app.db, engine, tenant, Writer::SiteRole, key, value).await
        };
        for tenant in [site, other] {
            write(tenant, "theme_default", "harbour".into())
                .await
                .unwrap();
        }
        let sheet = |tenant| engine.site_theme(tenant).sheet.sha256;
        let (before, other_before) = (sheet(site), sheet(other));

        let own = serde_json::json!({ "page": "#fff8e7", "text": "#2b2118", "accent": "#b5451b" });
        write(
            site,
            "theme_settings.harbour",
            serde_json::json!({ "custom_palette": own }),
        )
        .await
        .unwrap();
        let derived =
            trovato_kernel::theme::derive::derive(&serde_json::from_value(own.clone()).unwrap())
                .unwrap()
                .palette;
        let (status, css) = page(app, &host, &format!("/_theme/{}.css", sheet(site))).await;
        assert_eq!(status, StatusCode::OK);
        for tokens in [&derived.light, &derived.dark] {
            for colour in [tokens.page, tokens.text, tokens.accent] {
                assert!(css.contains(&colour.css()), "{} in:\n{css}", colour.css());
            }
        }
        for hex in ["#fff8e7", "#2b2118", "#b5451b"] {
            assert!(!css.contains(hex), "{hex} reached the sheet");
        }
        assert_eq!(sheet(other), other_before, "another site's sheet unchanged");
        assert_eq!(engine.site_theme(other).settings.custom_palette, None);

        let e = write(
            site,
            "theme_settings.harbour",
            serde_json::json!({ "custom_palette": { "page": "#222222", "text": "#eeeeee", "accent": "#ffcc00" } }),
        )
        .await
        .unwrap_err();
        assert!(matches!(e, WriteError::Refused(_)), "{e}");
        assert!(engine.site_theme(site).settings.custom_palette.is_some());

        write(
            site,
            "theme_settings.harbour",
            serde_json::json!({ "custom_palette": "" }),
        )
        .await
        .unwrap();
        assert_eq!(
            sheet(site),
            before,
            "off: the palette's sheet, byte for byte"
        );
    });
}
