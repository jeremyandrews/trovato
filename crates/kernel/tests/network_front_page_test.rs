#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The hosting network's own front page (`deploy/network-site/`), loaded as
//! `deploy/aws/scripts/load-network.sh` loads it: `trovato config import` of
//! the config, then `trovato site static import` of the pictures.
//!
//! On a fresh hosted install the network's host serves the landing page at
//! `/` on Manuale in the network's own colours, with one `<h1>` and none of
//! Manuale's own landing; another site keeps its theme, its settings and its
//! front page; and loading the same files again changes nothing.
//!
//! Requires Postgres, Redis and the built plugins. Everything is in a scratch
//! database of its own.

mod common;

use std::path::Path;
use std::process::Stdio;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test};
use serde_json::{Value, json};
use tokio::process::Command;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::theme::choice::{self, Writer};
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

const NETWORK_HOST: &str = "network-front.test";

/// `trovato <args>` on the scratch install, which must succeed: its stdout.
async fn trovato(url: &str, uploads: &Path, args: &[&str]) -> String {
    let root = common::project_root();
    let out = Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(uploads)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", url)
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("PLUGINS_DIR", root.join("plugins"))
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("THEMES_DIR", root.join("themes"))
        .env("UPLOADS_DIR", uploads)
        .env("TENANT_RESOLUTION_METHOD", "host")
        .env("NETWORK_HOST", NETWORK_HOST)
        .env("BASE_DOMAIN", NETWORK_HOST)
        .env("COOKIE_SECURE", "never")
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "trovato {args:?} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// The two commands of the load: what each printed.
async fn load(url: &str, uploads: &Path) -> (String, String) {
    let dir = common::project_root().join("deploy/network-site");
    let (config, files) = (dir.join("config"), dir.join("static"));
    let config = config.to_str().unwrap();
    (
        trovato(
            url,
            uploads,
            &["config", "import", config, "--skip-unchanged"],
        )
        .await,
        trovato(
            url,
            uploads,
            &[
                "site",
                "static",
                "import",
                "default",
                files.to_str().unwrap(),
            ],
        )
        .await,
    )
}

/// What the network's directory holds, read from its files so that a site
/// added to or taken off the page changes no test: the number of static files,
/// and the pictures and addresses on the page's cards.
fn shipped() -> (usize, Vec<String>, Vec<String>) {
    fn files(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .expect("read the static files")
            .map(|entry| entry.expect("a static file").path())
            .map(|path| if path.is_dir() { files(&path) } else { 1 })
            .sum()
    }
    let dir = common::project_root().join("deploy/network-site");
    let page =
        std::fs::read_to_string(dir.join("config/item.0193a5a0-0b44-7000-8000-000000000003.yml"))
            .expect("read the page's file");
    let values = |key: &str| -> Vec<String> {
        page.lines()
            .filter_map(|line| line.trim().strip_prefix(key))
            .map(|value| value.trim().to_string())
            .collect()
    };
    let (pictures, addresses) = (values("image_url:"), values("link_url:"));
    assert!(
        !pictures.is_empty() && pictures.len() == addresses.len(),
        "each site has a picture and an address: {pictures:?} {addresses:?}"
    );
    (files(&dir.join("static")), pictures, addresses)
}

/// An anonymous `GET` of `path` on `host`: the status and the body.
async fn get(app: &TestApp, host: &str, path: &str) -> (StatusCode, String) {
    let request = Request::get(path)
        .header("host", host)
        .header("accept", "text/html")
        .body(Body::empty())
        .unwrap();
    let response = app.request(request).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Every setting `tenant` holds of its own.
async fn settings(app: &TestApp, tenant: Uuid) -> Vec<(String, Value)> {
    sqlx::query_as("SELECT key, value FROM site_config WHERE tenant_id = $1 ORDER BY key")
        .bind(tenant)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

/// How many saves of any site's look there have been.
async fn look_revisions(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM site_theme_revision")
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// A hosted site of the install on Foglio, with a setting of its own: its
/// host and id.
async fn other_site(app: &TestApp) -> (String, Uuid) {
    let owner = Uuid::now_v7();
    sqlx::query("INSERT INTO users (id, name, mail, pass) VALUES ($1, 'neighbour', 'n@example.invalid', '')")
        .bind(owner)
        .execute(&app.db)
        .await
        .unwrap();
    let site = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        "Neighbour",
        "neighbour",
        owner,
        Some(NETWORK_HOST),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create a site");
    for (key, value) in [
        ("theme_settings.foglio", json!({ "text_size": 1.15 })),
        ("theme_default", json!("foglio")),
    ] {
        choice::write(
            &app.db,
            app.state.theme(),
            site.tenant.id,
            Writer::SiteRole,
            key,
            value,
        )
        .await
        .unwrap_or_else(|e| panic!("{key}: {e}"));
    }
    (site.primary_domain.expect("an address"), site.tenant.id)
}

/// A hosted site that has set nothing, so shows whatever it inherits: its
/// host.
async fn plain_site(app: &TestApp) -> String {
    let owner = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, name, mail, pass) VALUES ($1, 'plain', 'p@example.invalid', '')",
    )
    .bind(owner)
    .execute(&app.db)
    .await
    .unwrap();
    trovato_kernel::services::tenant_service::create_site(
        &app.db,
        "Plain",
        "plain",
        owner,
        Some(NETWORK_HOST),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create a site")
    .primary_domain
    .expect("an address")
}

/// The header, menu included, and the footer of a page.
fn frame(page: &str) -> [&str; 2] {
    ["header", "footer"].map(|tag| {
        let start = page.find(&format!("<{tag}")).expect("the start of it");
        let end = page.rfind(&format!("</{tag}>")).expect("the end of it");
        &page[start..end]
    })
}

#[test]
fn the_network_serves_its_landing_page_and_a_second_load_changes_nothing() {
    run_test(async {
        let root = common::project_root();
        ScratchDb::drop_stale("networkfront").await;
        let db = ScratchDb::create("networkfront").await;
        trovato_kernel::db::run_migrations(db.pool()).await.unwrap();
        let uploads = tempfile::tempdir().unwrap();
        let (url, dir) = (db.url(), uploads.path().to_path_buf());
        // Starting the server is what installs and enables the plugins that are
        // on by default, the page builder among them, as on a real install.
        let app = TestApp::with_config(|c| {
            c.database_url = url.clone();
            c.uploads_dir = dir;
            c.themes_dirs = vec![root.join("themes")];
            c.plugins_dirs = vec![root.join("plugins")];
            c.runtime.tenant_resolution = TenantResolution::Host;
            c.runtime.network_host = Some(NETWORK_HOST.to_string());
            c.runtime.base_domain = Some(NETWORK_HOST.to_string());
        })
        .await;
        let (host, site) = other_site(&app).await;
        let plain = plain_site(&app).await;
        common::settle_cache_generations().await;
        let site_before = settings(&app, site).await;
        let (_, plain_before) = get(&app, &plain, "/").await;
        assert!(
            frame(&plain_before)[0].contains("blog\""),
            "a plugin's own link in its menu: {plain_before}"
        );

        let (shipped, cards, addresses) = shipped();
        let (config, files) = load(&url, uploads.path()).await;
        assert!(!config.contains("warning"), "{config}");
        assert!(
            files.contains(&format!("{shipped} stored, 0 unchanged")),
            "{files}"
        );

        // The page, at `/` on the network's host.
        let (status, page) = get(&app, NETWORK_HOST, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("/static/themes/manuale/css/manuale.css"));
        assert_eq!(page.matches("<h1").count(), 1, "one page heading: {page}");
        assert!(page.contains("Good websites live here.</h1>"), "{page}");
        assert!(
            !page.contains("project__"),
            "none of Manuale's own landing beside the page"
        );
        assert_eq!(
            page.matches("href=\"mailto:hosting@trovato.site\"").count(),
            3
        );
        for address in addresses {
            assert!(page.contains(&format!("href=\"{address}\"")), "{address}");
        }
        assert!(!page.contains("page-layout__sidebar"), "no sidebar");
        // The plugins' own links stay out of its header, which offers the
        // way in.
        for link in ["/blog", "/media"] {
            assert!(!page.contains(&format!("href=\"{link}\"")), "{link}");
        }
        assert!(page.contains("class=\"site-nav__link\">Log in</a>"));
        // Its colours are the owner's own.
        let sheet = page
            .split("href=\"/_theme/")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("the site's sheet");
        let network = app
            .state
            .theme()
            .site_theme(trovato_kernel::models::tenant::DEFAULT_TENANT_ID);
        assert_eq!(sheet, format!("{}.css", network.sheet.sha256));
        let own = network
            .settings
            .custom_palette
            .as_ref()
            .expect("own colours");
        assert_eq!(
            [own.page.as_str(), own.text.as_str(), own.accent.as_str()],
            ["#faf5ef", "#221b16", "#b14b2e"]
        );
        // Each picture on the page is served, on the network's address only.
        let pictures: Vec<&str> = page
            .split("src=\"")
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap())
            .filter(|path| path.starts_with("/static/sites/"))
            .collect();
        assert_eq!(pictures, cards);
        for path in pictures {
            assert_eq!(get(&app, NETWORK_HOST, path).await.0, StatusCode::OK);
            assert_eq!(get(&app, &host, path).await.0, StatusCode::NOT_FOUND);
        }
        assert_eq!(get(&app, NETWORK_HOST, "/hosting").await.0, StatusCode::OK);

        // The other site is as it was.
        let (status, neighbour) = get(&app, &host, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(neighbour.contains("/static/themes/foglio/css/foglio.css"));
        assert!(!neighbour.contains("manuale") && !neighbour.contains("Good websites"));
        assert_eq!(settings(&app, site).await, site_before);
        // So is one that chose nothing, which would show what it inherited.
        let (status, bare) = get(&app, &plain, "/").await;
        assert_eq!(status, StatusCode::OK);
        for network in ["manuale", "Good websites", "hosting@trovato.site"] {
            assert!(!bare.contains(network), "{network} on another site: {bare}");
        }
        assert_eq!(frame(&bare), frame(&plain_before));

        // Loading again changes nothing.
        let looks = look_revisions(&app).await;
        let (config, files) = load(&url, uploads.path()).await;
        assert!(config.contains("Imported 0 config entities"), "{config}");
        assert!(
            files.contains(&format!("0 stored, {shipped} unchanged, 0 removed")),
            "{files}"
        );
        assert_eq!(look_revisions(&app).await, looks);
    });
}
