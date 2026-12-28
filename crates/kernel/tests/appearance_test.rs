#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Theme switching (B108): the theme registry, `/admin/appearance`, the
//! template loader applying the chosen theme without a restart, and the
//! fallback to the stock theme for a template a theme does not provide.
//!
//! The fixture theme is `tests/fixtures/themes/lakeside`: a `theme.toml`, a
//! `base.html` that adds its stylesheet, and the stylesheet. Every other
//! template comes from the stock theme.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, user_holding};
use trovato_kernel::models::SiteConfig;
use trovato_kernel::routes::feed::FeedLink;
use trovato_kernel::theme::registry::{self, ADMIN_THEME_KEY, DEFAULT_THEME_KEY};
use trovato_kernel::theme::{ActiveThemes, ThemeEngine, scope_request};

/// The fixture theme's stylesheet link: present exactly when a page is drawn
/// by the Lakeside theme.
const LAKESIDE_CSS: &str = "/static/themes/lakeside/css/lakeside.css";

fn themes_dir() -> std::path::PathBuf {
    common::project_root().join("crates/kernel/tests/fixtures/themes")
}

/// A second theme root holding `cracked`, whose `base.html` does not parse
/// (B138).
fn broken_themes_dir() -> std::path::PathBuf {
    common::project_root().join("crates/kernel/tests/fixtures/broken_themes")
}

/// Theme settings are site-wide, so the tests that change them take turns, in
/// every process on the database. The name is the one `theme_sheet_test` and
/// `theme_choice_test` lock the same keys under.
static THEMES: common::SiteLock = common::SiteLock::new("theme_test:site_config_theme_keys");

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// An app whose `THEMES_DIR` holds the fixture theme.
fn themed_app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let root = common::project_root();
                TestApp::with_config(|config| {
                    config.templates_dirs = vec![root.join("templates")];
                    config.themes_dirs = vec![themes_dir(), broken_themes_dir()];
                })
                .await
            })
        })
        .join()
        .expect("themed app init thread panicked")
    })
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, body_string(response).await)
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

fn form_pairs(html: &str, action: &str) -> String {
    let at = html
        .find(&format!(r#"action="{action}""#))
        .unwrap_or_else(|| panic!("a form posting to {action}"));
    let scoped = &html[html[..at].rfind("<form").unwrap()..];
    let scoped = &scoped[..scoped.find("</form>").unwrap()];
    format!(
        "_token={}&_form_build_id={}",
        urlencoding::encode(&input_value(scoped, "_token").unwrap()),
        urlencoding::encode(&input_value(scoped, "_form_build_id").unwrap()),
    )
}

/// Put the stock theme back when the test ends.
fn restore_stock_on_exit(app: &'static TestApp) {
    common::defer_cleanup(move || async move {
        for key in [DEFAULT_THEME_KEY, ADMIN_THEME_KEY] {
            let _ = SiteConfig::delete(&app.db, key).await;
        }
        common::delete_default_site_theme(&app.db).await;
        app.state.theme().set_active(ActiveThemes::default());
        // A theme the test saved bumped the themes cache, and every server
        // reloads the active theme from the database when it sees the bump,
        // on its next poll. Seen after the lock is handed on, that reload
        // read the keys deleted above and put stock back over the theme the
        // next test had just made active. Let it land while the lock is held.
        common::settle_cache_generations().await;
    });
}

/// The engine, without a server: a page the theme provides a template for
/// is drawn by it, the admin path by the admin theme, a template the theme
/// lacks by the stock theme, and an unknown theme name is the stock theme.
#[test]
fn the_engine_renders_the_active_theme_and_falls_back_to_stock() {
    run_test(async {
        let root = common::project_root();
        let stock_dirs = vec![root.join("templates")];
        let themes = registry::discover(&[themes_dir()]);
        assert_eq!(
            themes
                .iter()
                .map(|t| t.machine_name.as_str())
                .collect::<Vec<_>>(),
            vec!["stock", "lakeside"]
        );
        let lakeside = &themes[1];
        assert_eq!(lakeside.name, "Lakeside");
        let engine = ThemeEngine::new(&stock_dirs, None, Default::default())
            .unwrap()
            .with_themes(themes.clone(), &stock_dirs, None);

        let render = |name: &'static str| {
            let mut context = tera::Context::new();
            context.insert("title", "Probe");
            context.insert("content", "<p>probe</p>");
            engine.tera().render(name, &context)
        };

        // Stock until a theme is chosen.
        let html = scope_request("/", async { render("base.html") })
            .await
            .unwrap();
        assert!(!html.contains(LAKESIDE_CSS));

        engine.set_active(ActiveThemes {
            default: "lakeside".into(),
            admin: "stock".into(),
        });
        let html = scope_request("/", async { render("base.html") })
            .await
            .unwrap();
        assert!(
            html.contains(LAKESIDE_CSS),
            "the default theme draws a front page"
        );
        let html = scope_request("/admin/content", async { render("base.html") })
            .await
            .unwrap();
        assert!(!html.contains(LAKESIDE_CSS), "the admin theme draws /admin");

        // Lakeside has no page.html or maintenance.html: the stock ones are
        // used, and they extend Lakeside's base.html.
        assert!(
            !themes_dir()
                .join("lakeside/templates/maintenance.html")
                .exists()
        );
        let mut context = tera::Context::new();
        context.insert("site_name", "Club");
        context.insert("maintenance_message", "Back soon");
        let html = scope_request("/", async {
            engine.tera().render("maintenance.html", &context)
        })
        .await
        .unwrap();
        assert!(html.contains("Back soon"), "the stock template renders");
        assert!(html.contains(LAKESIDE_CSS), "inside the theme's base");

        // `render_page` (plugin pages, error pages) uses the active theme too.
        let mut context = tera::Context::new();
        let html = scope_request("/blog", async {
            engine.render_page("/blog", "Blog", "<p>posts</p>", &mut context)
        })
        .await
        .unwrap();
        assert!(html.contains("<p>posts</p>"));
        assert!(
            html.contains(LAKESIDE_CSS),
            "render_page draws in the theme"
        );

        // An unknown theme is the stock theme.
        engine.set_active(ActiveThemes {
            default: "no_such_theme".into(),
            admin: "stock".into(),
        });
        assert_eq!(engine.active().default, "stock");
        let html = scope_request("/", async { render("base.html") })
            .await
            .unwrap();
        assert!(!html.contains(LAKESIDE_CSS));
    });
}

/// B173: lakeside's `base.html` carried only the RSS autodiscovery link, so a
/// reader whose theme was lakeside never saw the Atom alternative stock pages
/// advertise. Both `<link rel="alternate">` tags a feed declares must survive
/// a theme that only overrides `base.html` to add its stylesheet.
#[test]
fn a_themes_base_html_carries_both_feed_autodiscovery_links() {
    run_test(async {
        let root = common::project_root();
        let stock_dirs = vec![root.join("templates")];
        let themes = registry::discover(&[themes_dir()]);
        let engine = ThemeEngine::new(&stock_dirs, None, Default::default())
            .unwrap()
            .with_themes(themes, &stock_dirs, None);

        let render = || {
            let mut context = tera::Context::new();
            context.insert("title", "Probe");
            context.insert("content", "<p>probe</p>");
            context.insert(
                "feeds",
                &vec![FeedLink {
                    path: "/blog/feed.xml".to_string(),
                    atom_path: "/blog/feed.atom".to_string(),
                    title: "Blog".to_string(),
                }],
            );
            engine.tera().render("base.html", &context)
        };

        // Tera autoescapes `/` in an attribute value, as it does on every page.
        let rss = r#"<link rel="alternate" type="application/rss+xml" title="Blog" href="&#x2F;blog&#x2F;feed.xml">"#;
        let atom = r#"<link rel="alternate" type="application/atom+xml" title="Blog" href="&#x2F;blog&#x2F;feed.atom">"#;

        let stock_html = scope_request("/", async { render() }).await.unwrap();
        assert!(stock_html.contains(rss), "{stock_html}");
        assert!(stock_html.contains(atom), "{stock_html}");

        engine.set_active(ActiveThemes {
            default: "lakeside".into(),
            admin: "stock".into(),
        });
        let lakeside_html = scope_request("/", async { render() }).await.unwrap();
        assert!(lakeside_html.contains(LAKESIDE_CSS), "drawn by lakeside");
        assert!(
            lakeside_html.contains(rss),
            "lakeside's base.html: {lakeside_html}"
        );
        assert!(
            lakeside_html.contains(atom),
            "lakeside's base.html must carry the Atom link too: {lakeside_html}"
        );
    });
}

/// Every route refuses an anonymous visitor and a signed-in user without
/// `administer themes`, GET and POST.
#[test]
fn the_appearance_screen_refuses_anonymous_and_plain_users() {
    run_test(async {
        let app = shared_app().await;
        let (_, plain) =
            user_holding(app, "b108aplain", &["access content", "administer site"]).await;
        for (who, cookies) in [
            ("an anonymous visitor", ""),
            ("a plain user", plain.as_str()),
        ] {
            for uri in ["/admin/appearance", "/admin/appearance/stock/screenshot"] {
                let (status, _) = get(app, cookies, uri).await;
                assert!(
                    status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED,
                    "GET {uri} for {who}: {status}"
                );
            }
            let response = post_form(
                app,
                cookies,
                "/admin/appearance",
                "default_theme=stock&admin_theme=stock".into(),
            )
            .await;
            let status = response.status();
            assert!(
                status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED,
                "POST for {who}: {status}"
            );
        }
        let (status, _) = get(app, &plain, "/admin/appearance").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    });
}

/// **The finding.** A user holding `administer themes` lists the themes,
/// makes Lakeside the default, and the next front page request is drawn by
/// it, with no restart, while `/admin` keeps the stock theme; then makes it
/// the admin theme too, and back.
#[test]
fn switching_the_default_theme_applies_without_a_restart() {
    run_test(async {
        let app = themed_app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        let (_, cookies) = user_holding(app, "b108atheme", &["administer themes"]).await;

        let (status, html) = get(app, &cookies, "/admin/appearance").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("Lakeside") && html.contains("Trovato"),
            "both themes are listed"
        );
        assert!(
            html.contains("/admin/appearance/lakeside/screenshot"),
            "with its screenshot"
        );

        // Without the token nothing changes.
        let response = post_form(
            app,
            &cookies,
            "/admin/appearance",
            "default_theme=lakeside&admin_theme=stock".into(),
        )
        .await;
        assert!(!response.status().is_redirection());
        assert_eq!(app.state.theme().active().default, "stock");

        // An unknown theme is refused.
        let pairs = form_pairs(&html, "/admin/appearance");
        let response = post_form(
            app,
            &cookies,
            "/admin/appearance",
            format!("{pairs}&default_theme=nope&admin_theme=stock"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            body_string(response)
                .await
                .contains("There is no theme named nope")
        );

        let (_, html) = get(app, &cookies, "/admin/appearance").await;
        let pairs = form_pairs(&html, "/admin/appearance");
        let response = post_form(
            app,
            &cookies,
            "/admin/appearance",
            format!("{pairs}&default_theme=lakeside&admin_theme=stock"),
        )
        .await;
        assert!(
            response.status().is_redirection(),
            "saved: {}",
            response.status()
        );
        let stored = SiteConfig::get(&app.db, DEFAULT_THEME_KEY).await.unwrap();
        assert_eq!(
            stored,
            Some(serde_json::json!("lakeside")),
            "stored in site_config"
        );

        let (status, front) = get(app, "", "/user/login").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            front.contains(LAKESIDE_CSS),
            "a public page is drawn by Lakeside"
        );
        let (_, admin) = get(app, &cookies, "/admin/appearance").await;
        assert!(
            !admin.contains(LAKESIDE_CSS),
            "the admin pages keep the stock theme"
        );
        assert!(admin.contains("Default theme"));

        // The theme's own files are served.
        let (status, css) = get(app, "", LAKESIDE_CSS).await;
        assert_eq!(status, StatusCode::OK);
        assert!(css.contains(".theme-lakeside"));
        let (status, _) = get(app, "", "/static/themes/lakeside/../theme.toml").await;
        assert_ne!(status, StatusCode::OK, "no traversal out of static/");
        let (status, _) = get(app, "", "/static/themes/lakeside/theme.toml").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "only static/ is served");

        // Admin theme too.
        let pairs = form_pairs(&admin, "/admin/appearance");
        let response = post_form(
            app,
            &cookies,
            "/admin/appearance",
            format!("{pairs}&default_theme=lakeside&admin_theme=lakeside"),
        )
        .await;
        assert!(response.status().is_redirection());
        let (_, admin) = get(app, &cookies, "/admin/appearance").await;
        assert!(
            admin.contains(LAKESIDE_CSS),
            "now /admin is drawn by Lakeside"
        );

        // And back to stock.
        let pairs = form_pairs(&admin, "/admin/appearance");
        let response = post_form(
            app,
            &cookies,
            "/admin/appearance",
            format!("{pairs}&default_theme=stock&admin_theme=stock"),
        )
        .await;
        assert!(response.status().is_redirection());
        let (_, front) = get(app, "", "/user/login").await;
        assert!(!front.contains(LAKESIDE_CSS), "stock again");
    });
}

/// What every server does when it sees a `Themes` bump (reload the stored
/// choice), racing a save on the same server, never leaves the older choice
/// active once both are done. The reload here gets its own one-connection
/// pool that holds it between reading the default theme and reading the admin
/// theme, which is where a reload waiting for a connection in CI sat while a
/// save stored and applied stock; it then applied the Lakeside it had read,
/// and `switching_the_default_theme_applies_without_a_restart` saw Lakeside
/// right after switching back to stock.
#[test]
fn a_reload_racing_a_save_never_undoes_it() {
    run_test(async {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Semaphore;
        let app = themed_app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        let lakeside = ActiveThemes {
            default: "lakeside".into(),
            admin: "stock".into(),
        };
        registry::save_active(&app.db, app.state.theme(), &lakeside)
            .await
            .unwrap();

        // The reload's first read returns its connection and stops there
        // until `go`, so its second read waits for the connection.
        let (paused, go) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let releases = Arc::new(AtomicUsize::new(0));
        let pool = {
            let (paused, go, releases) = (paused.clone(), go.clone(), releases.clone());
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .after_release(move |_, _| {
                    let (paused, go, releases) = (paused.clone(), go.clone(), releases.clone());
                    Box::pin(async move {
                        if releases.fetch_add(1, Ordering::SeqCst) == 0 {
                            paused.add_permits(1);
                            go.acquire().await.unwrap().forget();
                        }
                        Ok(true)
                    })
                })
                .connect_with((*app.db.connect_options()).clone())
                .await
                .unwrap()
        };
        let reload = tokio::spawn({
            let pool = pool.clone();
            async move { registry::load_active(&pool, app.state.theme()).await }
        });
        paused.acquire().await.unwrap().forget();

        // The reload has read Lakeside. Save stock while it is held, and let
        // the reload go once the save has either finished (nothing ordered it
        // after the reload, which then applies the Lakeside it read) or is
        // waiting for the reload to apply. Both are events, not a moment, so
        // the outcome does not depend on how long the save takes.
        let stock = ActiveThemes::default();
        let save =
            tokio::spawn(
                async move { registry::save_active(&app.db, app.state.theme(), &stock).await },
            );
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while !save.is_finished() && app.state.theme().waiting_to_apply() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the save neither finished nor waited for the reload");
        go.add_permits(1);
        reload.await.unwrap();
        save.await.unwrap().unwrap();

        assert_eq!(
            app.state.theme().active().default,
            "stock",
            "the reload that read Lakeside before the save applied it after"
        );
        pool.close().await;
    });
}

/// The two theme keys are stored together or not at all.
///
/// A save wrote the default theme and then the admin theme as two separate
/// statements. Any other server reading between them saw a pair no one chose,
/// and a failed second write left half the new choice stored for good. Here
/// the admin row is locked by another transaction, so the save stops at its
/// second write; while it waits there, the default theme it has written must
/// not be visible.
#[test]
fn a_theme_save_stores_both_keys_together() {
    run_test(async {
        let app = themed_app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        let before = ActiveThemes {
            default: "stock".into(),
            admin: "stock".into(),
        };
        registry::save_active(&app.db, app.state.theme(), &before)
            .await
            .unwrap();

        let mut blocker = app.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM site_config WHERE key = $1 FOR UPDATE")
            .bind(ADMIN_THEME_KEY)
            .execute(&mut *blocker)
            .await
            .unwrap();

        let after = ActiveThemes {
            default: "lakeside".into(),
            admin: "lakeside".into(),
        };
        let save =
            tokio::spawn(
                async move { registry::save_active(&app.db, app.state.theme(), &after).await },
            );

        // Wait until the save is blocked on the locked admin row: by then it
        // has written the default theme, in whatever transaction it uses.
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let mut watch = trovato_test_utils::login_role::activity_watcher(&app.db).await;
            loop {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_stat_activity \
                     WHERE datname = current_database() AND wait_event_type = 'Lock' \
                       AND query LIKE '%INSERT INTO site_config%'",
                )
                .fetch_one(&mut watch)
                .await
                .unwrap();
                if waiting > 0 || save.is_finished() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the save never reached the locked admin row");

        let default: Option<serde_json::Value> =
            SiteConfig::get(&app.db, DEFAULT_THEME_KEY).await.unwrap();
        blocker.rollback().await.unwrap();
        save.await.unwrap().unwrap();

        assert_eq!(
            default,
            Some(serde_json::json!("stock")),
            "half the new choice was visible before the save had stored the other half"
        );
        assert_eq!(
            SiteConfig::get(&app.db, ADMIN_THEME_KEY).await.unwrap(),
            Some(serde_json::json!("lakeside"))
        );
        assert_eq!(
            SiteConfig::get(&app.db, DEFAULT_THEME_KEY).await.unwrap(),
            Some(serde_json::json!("lakeside"))
        );
    });
}

/// A stored theme is applied when a server starts, and a stored name that is
/// no longer installed falls back to the stock theme.
#[test]
fn the_stored_theme_is_read_at_start_and_a_missing_one_is_stock() {
    run_test(async {
        let app = themed_app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        SiteConfig::set(&app.db, DEFAULT_THEME_KEY, serde_json::json!("lakeside"))
            .await
            .unwrap();
        SiteConfig::set(&app.db, ADMIN_THEME_KEY, serde_json::json!("removed_theme"))
            .await
            .unwrap();
        registry::load_active(&app.db, app.state.theme()).await;
        let active = app.state.theme().active();
        assert_eq!(active.default, "lakeside");
        assert_eq!(
            active.admin, "stock",
            "an uninstalled theme is the stock one"
        );
    });
}

/// B138: a theme whose templates do not parse is refused when the server
/// starts. The appearance screen says so and why, choosing it is refused with
/// the reason, and the theme that was active stays active.
#[test]
fn a_theme_that_does_not_parse_cannot_be_activated() {
    run_test(async {
        let app = themed_app();
        THEMES.hold().await;
        restore_stock_on_exit(app);
        let (_, cookies) = user_holding(app, "b138cracked", &["administer themes"]).await;

        // Lakeside is the default before the attempt, so "the previous theme
        // stays active" is a real theme and not just the fallback. It is stored
        // as well as applied. A theme switch made by an earlier test in this
        // binary bumps the themes generation from a background task, and every
        // server's watcher answers a bump by reloading the stored choice. With
        // nothing stored, a late reload would put stock back in the middle of
        // this test (seen in CI: left "stock", right "lakeside"). With Lakeside
        // stored, any reload, whenever it lands, restores exactly what the test
        // expects.
        SiteConfig::set(&app.db, DEFAULT_THEME_KEY, serde_json::json!("lakeside"))
            .await
            .unwrap();
        app.state.theme().set_active(ActiveThemes {
            default: "lakeside".into(),
            admin: "stock".into(),
        });

        let (status, html) = get(app, &cookies, "/admin/appearance").await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("Cracked"), "the broken theme is listed");
        assert!(
            html.contains("cannot be activated"),
            "and marked as unusable"
        );
        assert!(
            html.contains("templates/base.html"),
            "naming the file that does not parse"
        );

        let pairs = form_pairs(&html, "/admin/appearance");
        let response = post_form(
            app,
            &cookies,
            "/admin/appearance",
            format!("{pairs}&default_theme=cracked&admin_theme=stock"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "refused, not saved");
        let body = body_string(response).await;
        assert!(
            body.contains("The theme Cracked cannot be activated"),
            "the page says it cannot be activated"
        );
        assert!(
            body.contains("templates/base.html"),
            "and why: the file that does not parse"
        );
        assert_eq!(
            app.state.theme().active().default,
            "lakeside",
            "the previous theme stays active"
        );
        // What a late generation bump does on arrival: reload the stored
        // choice. Landing now, after the refusal, it must change nothing.
        registry::load_active(&app.db, app.state.theme()).await;
        assert_eq!(
            app.state.theme().active().default,
            "lakeside",
            "a reload of the stored choice keeps the previous theme"
        );
        assert_eq!(
            SiteConfig::get(&app.db, DEFAULT_THEME_KEY).await.unwrap(),
            Some(serde_json::json!("lakeside")),
            "the stored default is not replaced by the broken theme"
        );
        assert_eq!(
            SiteConfig::get(&app.db, ADMIN_THEME_KEY).await.unwrap(),
            None,
            "and nothing else is stored"
        );

        // The site still renders, on the theme that was active.
        let (status, front) = get(app, "", "/user/login").await;
        assert_eq!(status, StatusCode::OK);
        assert!(front.contains(LAKESIDE_CSS));
        assert!(!front.contains("theme-cracked"));
    });
}
