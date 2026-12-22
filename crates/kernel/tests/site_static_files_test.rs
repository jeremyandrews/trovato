#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BG85h: a site on a hosted network serves its own static files.
//!
//! `trovato site static import <site> <directory>` stores a directory's files
//! in the install's file store under the site's own prefix, and
//! `/static/<path>` answers them on that site's addresses only, after the
//! install's own `STATIC_DIR`.
//!
//! Every test runs the `trovato` binary for the import and asks a `host` mode
//! app for the files, as an operator and a visitor would. The serving tests
//! run twice: with the files in a directory, and in an S3 bucket (MinIO in
//! CI, the in-process fake elsewhere).
//!
//! Each test makes sites of its own. Its cleanup removes the site, which
//! removes the site's rows, and then the stored objects.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/fake_s3.rs"]
mod fake_s3;

use std::io::Read;
use std::path::Path;
use std::process::Stdio;

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use trovato_kernel::file::{S3Config, StorageConfig};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::telemetry::RequestProfileSnapshot;
use uuid::Uuid;

const NETWORK_HOST: &str = "network.site-static-test.invalid";
const BASE_DOMAIN: &str = "site-static-test.invalid";
const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";

/// A `host` mode app and the environment that points the command at the same
/// file store.
struct Fixture {
    app: TestApp,
    store_env: Vec<(&'static str, String)>,
}

static LOCAL: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();
static S3: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();
static SINGLE: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();

fn build(mode: TenantResolution, storage: StorageConfig, uploads: std::path::PathBuf) -> TestApp {
    // Counts each request's statements, as `performance_test` does.
    static COUNTS: std::sync::Once = std::sync::Once::new();
    COUNTS.call_once(|| {
        use tracing_subscriber::layer::SubscriberExt;
        let _ = tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
        );
    });
    let handle = common::shared_runtime_handle();
    std::thread::spawn(move || {
        handle.block_on(TestApp::with_config(|config| {
            config.runtime.tenant_resolution = mode;
            config.runtime.network_host = Some(NETWORK_HOST.to_string());
            config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
            config.runtime.serve_unmanaged_files = true;
            config.file_storage = storage;
            config.uploads_dir = uploads;
        }))
    })
    .join()
    .expect("the test app starts")
}

/// Files in a directory.
fn local() -> &'static Fixture {
    LOCAL.get_or_init(|| {
        let uploads = std::env::temp_dir().join(format!("trovato-site-static-{}", Uuid::now_v7()));
        Fixture {
            store_env: vec![("UPLOADS_DIR", uploads.display().to_string())],
            app: build(TenantResolution::Host, StorageConfig::Local, uploads),
        }
    })
}

/// A single site install, files in a directory.
fn single() -> &'static Fixture {
    SINGLE.get_or_init(|| {
        let uploads = std::env::temp_dir().join(format!("trovato-site-static-{}", Uuid::now_v7()));
        Fixture {
            store_env: vec![("UPLOADS_DIR", uploads.display().to_string())],
            app: build(TenantResolution::Default, StorageConfig::Local, uploads),
        }
    })
}

/// Files in a bucket.
fn s3() -> &'static Fixture {
    S3.get_or_init(|| {
        trovato_test_utils::env::load_dotenv();
        let (endpoint, bucket) = match (
            std::env::var("TROVATO_TEST_S3_ENDPOINT"),
            std::env::var("TROVATO_TEST_S3_BUCKET"),
        ) {
            (Ok(endpoint), Ok(bucket)) => (endpoint, bucket),
            _ => fake_s3::ensure("trovato-site-static-fake"),
        };
        let prefix = format!("site-static-{}", Uuid::now_v7().simple());
        let config = S3Config {
            bucket: bucket.clone(),
            region: Some("us-east-1".to_string()),
            allow_http: endpoint.starts_with("http://"),
            endpoint: Some(endpoint.clone()),
            prefix: Some(prefix.clone()),
        };
        let key = |name| std::env::var(name).expect("the test store's credentials");
        let uploads = std::env::temp_dir().join(format!("trovato-site-static-{}", Uuid::now_v7()));
        Fixture {
            store_env: vec![
                ("FILE_STORAGE", "s3".to_string()),
                ("S3_BUCKET", bucket),
                ("S3_REGION", "us-east-1".to_string()),
                ("S3_ALLOW_HTTP", "true".to_string()),
                ("S3_ENDPOINT", endpoint),
                ("S3_PREFIX", prefix),
                ("AWS_ACCESS_KEY_ID", key("AWS_ACCESS_KEY_ID")),
                ("AWS_SECRET_ACCESS_KEY", key("AWS_SECRET_ACCESS_KEY")),
                ("UPLOADS_DIR", uploads.display().to_string()),
            ],
            app: build(TenantResolution::Host, StorageConfig::S3(config), uploads),
        }
    })
}

struct Site {
    machine: String,
    host: String,
    id: Uuid,
}

/// A site made through the production service and routed by the app.
async fn seed_site(f: &'static Fixture, label: &str) -> Site {
    let suffix = &Uuid::now_v7().simple().to_string()[16..];
    let machine = format!("{label}-{suffix}");
    let owner = format!("bg85h-owner-{suffix}");
    let db = f.app.db.clone();
    let created = trovato_kernel::services::tenant_service::create_site_with_new_owner(
        &db,
        label,
        &machine,
        &owner,
        &format!("{owner}@site-static-test.invalid"),
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let id = created.tenant.id;
    defer_cleanup(move || async move {
        erase_site(f, id).await;
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    let host = created.primary_domain.expect("a domain under BASE_DOMAIN");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while f.app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(id) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Site { machine, host, id }
}

/// The stored objects of a site's static files, by path.
async fn objects(f: &Fixture, site: Uuid) -> Vec<(String, String)> {
    sqlx::query_as("SELECT path, uri FROM site_static_file WHERE tenant_id = $1 ORDER BY path")
        .bind(site)
        .fetch_all(&f.app.db)
        .await
        .expect("the site's static files")
}

/// Remove a site and every row it holds, then the objects the database queued
/// for removal with them.
async fn erase_site(f: &Fixture, site: Uuid) {
    let uris: Vec<String> = objects(f, site).await.into_iter().map(|(_, u)| u).collect();
    for sql in [
        "DELETE FROM user_tenant_role WHERE tenant_id = $1",
        "DELETE FROM user_tenant WHERE tenant_id = $1",
        "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
        "DELETE FROM roles WHERE tenant_id = $1",
        "DELETE FROM users WHERE tenant_id = $1",
        "DELETE FROM site_config WHERE tenant_id = $1",
        "DELETE FROM tenant WHERE id = $1",
    ] {
        sqlx::query(sql)
            .bind(site)
            .execute(&f.app.db)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    sweep(f, &uris).await;
}

/// Remove the queued objects `uris` with the production sweep, on a queue of
/// this call's own: the database's holds other tests' objects, which are in
/// stores this fixture does not have.
async fn sweep(f: &Fixture, uris: &[String]) {
    sqlx::query("DELETE FROM pending_file_erasure WHERE uri = ANY($1)")
        .bind(uris)
        .execute(&f.app.db)
        .await
        .unwrap();
    // A temporary table hides the real one on its connection, the pool's only.
    let queue = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect(&std::env::var("DATABASE_URL").unwrap())
        .await
        .unwrap();
    sqlx::query(
        "CREATE TEMPORARY TABLE pending_file_erasure \
         (LIKE public.pending_file_erasure INCLUDING ALL)",
    )
    .execute(&queue)
    .await
    .unwrap();
    sqlx::query("INSERT INTO pending_file_erasure (uri) SELECT unnest($1::text[])")
        .bind(uris)
        .execute(&queue)
        .await
        .unwrap();
    let storage = f.app.state.files().storage().clone();
    let files = trovato_kernel::file::FileService::new(queue.clone(), storage);
    let removed = files.erase_pending_files().await.unwrap();
    queue.close().await;
    assert_eq!(removed, uris.len() as u64);
    for uri in uris {
        assert!(!files.storage().exists(uri).await.unwrap(), "{uri} is left");
    }
}

fn write(dir: &Path, path: &str, body: &str) {
    let file = dir.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, body).unwrap();
}

/// Run `trovato site static <args>`: whether it succeeded, and what it said.
async fn site_static(f: &Fixture, args: &[&str]) -> (bool, String) {
    let work = tempfile::tempdir().unwrap();
    let root = common::project_root();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", std::env::var("DATABASE_URL").unwrap())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("PLUGINS_DIR", work.path().join("plugins"))
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("STATIC_DIR", root.join("static"))
        .env("COOKIE_SECURE", "never")
        .envs(f.store_env.iter().map(|(k, v)| (k, v)))
        .args(["site", "static"])
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), said)
}

async fn import(f: &Fixture, site: &Site, dir: &Path) -> String {
    let (ok, said) = site_static(f, &["import", &site.machine, dir.to_str().unwrap()]).await;
    assert!(ok, "the import failed:\n{said}");
    said
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
    queries: u32,
}

impl Answer {
    fn header(&self, name: impl header::AsHeaderName) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
}

async fn get(f: &Fixture, host: &str, path: &str, extra: &[(&str, &str)]) -> Answer {
    let mut request = Request::get(path).header("host", host);
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let response = f.app.request(request.body(Body::empty()).unwrap()).await;
    let queries = response
        .extensions()
        .get::<RequestProfileSnapshot>()
        .map_or(0, |p| p.queries);
    Answer {
        status: response.status(),
        headers: response.headers().clone(),
        body: to_bytes(response.into_body(), 8 << 20)
            .await
            .unwrap()
            .to_vec(),
        queries,
    }
}

/// Two sites import a file at one path: each serves its own bytes, and no
/// other address of the install serves either.
async fn each_site_serves_its_own(f: &'static Fixture) {
    let (a, b, c) = (
        seed_site(f, "static-a").await,
        seed_site(f, "static-b").await,
        seed_site(f, "static-c").await,
    );
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(dir_a.path(), "art/icon.svg", SVG);
    write(
        dir_a.path(),
        "docs/raw/install.md",
        &"# Install è\n".repeat(20),
    );
    write(dir_b.path(), "art/icon.svg", "<svg id=\"b\"/>");
    import(f, &a, dir_a.path()).await;
    import(f, &b, dir_b.path()).await;

    let icon = "/static/art/icon.svg";
    let from_a = get(f, &a.host, icon, &[]).await;
    assert_eq!(from_a.status, StatusCode::OK);
    assert_eq!(from_a.body, SVG.as_bytes());
    let from_b = get(f, &b.host, icon, &[]).await;
    assert_eq!(from_b.status, StatusCode::OK);
    assert_eq!(from_b.body, b"<svg id=\"b\"/>");
    for host in [c.host.as_str(), NETWORK_HOST] {
        let other = get(f, host, icon, &[]).await;
        assert_eq!(other.status, StatusCode::NOT_FOUND, "{host}");
    }

    // The stored object is under the site's prefix, and the upload route,
    // which serves unmanaged files here, answers it nowhere.
    for (_, uri) in objects(f, a.id).await {
        let key = uri.strip_prefix("local://").unwrap();
        assert!(key.starts_with(&format!("{}/", a.id.simple())), "{uri}");
        for host in [a.host.as_str(), b.host.as_str(), NETWORK_HOST] {
            let raw = get(f, host, &format!("/files/{key}"), &[]).await;
            assert_eq!(raw.status, StatusCode::NOT_FOUND, "{host} {key}");
        }
    }

    // Decision 5: no script runs when the SVG is opened, and no type is
    // guessed. The caching headers are those of any static file.
    let policy = from_a.header("content-security-policy");
    assert!(policy.contains("default-src 'none'"), "{policy}");
    assert!(policy.contains("sandbox"), "{policy}");
    assert!(!policy.contains("script-src"), "{policy}");
    assert_eq!(from_a.header("x-content-type-options"), "nosniff");
    assert_eq!(from_a.header(header::CONTENT_TYPE), "image/svg+xml");
    assert_eq!(
        from_a.header(header::CACHE_CONTROL),
        "public, max-age=86400"
    );
    assert_eq!(from_a.header(header::VARY), "Accept-Encoding");
    let modified = from_a.header(header::LAST_MODIFIED);
    assert!(modified.ends_with(" GMT"), "Last-Modified: {modified}");
    let etag = from_a.header(header::ETAG);
    assert!(etag.starts_with('"'), "a strong tag unencoded: {etag}");
    let again = get(f, &a.host, icon, &[("if-none-match", etag)]).await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    assert!(again.body.is_empty());
    assert!(
        again
            .header("content-security-policy")
            .contains("default-src 'none'"),
        "a cache takes the 304's headers"
    );

    let raw = "/static/docs/raw/install.md";
    let zipped = get(f, &a.host, raw, &[("accept-encoding", "gzip")]).await;
    assert_eq!(zipped.status, StatusCode::OK);
    assert_eq!(zipped.header(header::CONTENT_ENCODING), "gzip");
    assert!(zipped.header(header::ETAG).starts_with("W/\""));
    assert_eq!(
        zipped.header(header::CONTENT_TYPE),
        "text/markdown; charset=utf-8"
    );
    assert!(
        !zipped.header("content-security-policy").contains("sandbox"),
        "only an SVG has the policy"
    );
    let mut text = String::new();
    flate2::read::GzDecoder::new(zipped.body.as_slice())
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "# Install è\n".repeat(20));
}

#[test]
fn each_site_serves_its_own_files_from_a_directory() {
    run_test(each_site_serves_its_own(local()));
}

#[test]
fn each_site_serves_its_own_files_from_a_bucket() {
    run_test(each_site_serves_its_own(s3()));
}

/// A second import of the same directory changes nothing; a changed file is
/// replaced and a dropped one removed, objects included.
async fn an_import_makes_the_files_match(f: &'static Fixture) {
    let site = seed_site(f, "static-match").await;
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "keep.txt", "keep");
    write(dir.path(), "change.txt", "before");
    write(dir.path(), "drop.txt", "drop");
    let said = import(f, &site, dir.path()).await;
    assert!(said.contains("3 stored, 0 unchanged, 0 removed"), "{said}");
    let first = objects(f, site.id).await;

    let said = import(f, &site, dir.path()).await;
    assert!(said.contains("0 stored, 3 unchanged, 0 removed"), "{said}");
    assert_eq!(objects(f, site.id).await, first, "nothing is written again");

    // An object the store lost is stored again, though the file is the same.
    let storage = f.app.state.files().storage();
    let lost = &first.iter().find(|(p, _)| p == "change.txt").unwrap().1;
    storage.delete(lost).await.unwrap();
    let missing = get(f, &site.host, "/static/change.txt", &[]).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let said = import(f, &site, dir.path()).await;
    assert!(said.contains("1 stored, 2 unchanged, 0 removed"), "{said}");
    let repaired = get(f, &site.host, "/static/change.txt", &[]).await;
    assert_eq!(repaired.body, b"before");
    assert_eq!(repaired.header("content-length"), "6");

    write(dir.path(), "change.txt", "after");
    std::fs::remove_file(dir.path().join("drop.txt")).unwrap();
    let said = import(f, &site, dir.path()).await;
    assert!(said.contains("1 stored, 1 unchanged, 1 removed"), "{said}");
    let changed = get(f, &site.host, "/static/change.txt", &[]).await;
    assert_eq!(changed.body, b"after");
    let kept = get(f, &site.host, "/static/keep.txt", &[]).await;
    assert_eq!(kept.body, b"keep");
    let dropped = get(f, &site.host, "/static/drop.txt", &[]).await;
    assert_eq!(dropped.status, StatusCode::NOT_FOUND);
    for (path, uri) in &first {
        assert_eq!(
            storage.exists(uri).await.unwrap(),
            path == "keep.txt",
            "the first object of {path}"
        );
    }

    let (ok, listed) = site_static(f, &["list", &site.machine]).await;
    assert!(ok, "{listed}");
    let paths: Vec<&str> = listed
        .lines()
        .filter_map(|l| l.split('\t').next())
        .filter(|p| p.ends_with(".txt"))
        .collect();
    assert_eq!(paths, ["change.txt", "keep.txt"], "{listed}");
}

#[test]
fn an_import_makes_the_files_match_in_a_directory() {
    run_test(an_import_makes_the_files_match(local()));
}

#[test]
fn an_import_makes_the_files_match_in_a_bucket() {
    run_test(an_import_makes_the_files_match(s3()));
}

/// Erasing a site removes its rows and its stored objects, and leaves
/// another site's.
async fn erasing_a_site(f: &'static Fixture) {
    let (gone, stays) = (
        seed_site(f, "static-gone").await,
        seed_site(f, "static-stays").await,
    );
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.txt", "a");
    import(f, &gone, dir.path()).await;
    import(f, &stays, dir.path()).await;
    let (theirs, others) = (objects(f, gone.id).await, objects(f, stays.id).await);
    assert_eq!((theirs.len(), others.len()), (1, 1));
    // Panics unless the objects go too.
    erase_site(f, gone.id).await;
    assert!(objects(f, gone.id).await.is_empty(), "the rows went");
    let storage = f.app.state.files().storage();
    assert!(!storage.exists(&theirs[0].1).await.unwrap());
    assert!(storage.exists(&others[0].1).await.unwrap());
}

#[test]
fn erasing_a_site_removes_its_files_from_a_directory() {
    run_test(erasing_a_site(local()));
}

#[test]
fn erasing_a_site_removes_its_files_from_a_bucket() {
    run_test(erasing_a_site(s3()));
}

/// The rows' removal queues the objects in the same transaction, whatever
/// removes them: a site's erasure needs no step of its own.
#[test]
fn removing_a_row_queues_its_object() {
    run_test(async {
        let f = local();
        let site = seed_site(f, "static-queue").await;
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.txt", "a");
        import(f, &site, dir.path()).await;
        let uri = objects(f, site.id).await[0].1.clone();
        let mut tx = f.app.db.begin().await.unwrap();
        sqlx::query("DELETE FROM site_static_file WHERE tenant_id = $1")
            .bind(site.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let queued: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pending_file_erasure WHERE uri = $1)")
                .bind(&uri)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        tx.rollback().await.unwrap();
        assert!(queued);
    });
}

/// The install's file wins a path both have, the import says so, and only a
/// miss in `STATIC_DIR` asks the database.
#[test]
fn the_installs_file_wins_a_collision() {
    run_test(async {
        let f = local();
        let site = seed_site(f, "static-collide").await;
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "brand/trovato-favicon.svg",
            "<svg id=\"site\"/>",
        );
        write(dir.path(), "own.txt", "own");
        let said = import(f, &site, dir.path()).await;
        assert!(
            said.contains("the install already serves brand/trovato-favicon.svg"),
            "{said}"
        );
        assert!(!said.contains("already serves own.txt"), "{said}");
        let installs =
            std::fs::read(common::project_root().join("static/brand/trovato-favicon.svg")).unwrap();
        let hit = get(f, &site.host, "/static/brand/trovato-favicon.svg", &[]).await;
        assert_eq!(hit.body, installs);
        assert!(!hit.header("content-security-policy").contains("sandbox"));

        assert_eq!(hit.queries, 0, "a hit asks nothing");
        let own = get(f, &site.host, "/static/own.txt", &[]).await;
        assert_eq!(own.body, b"own");
        assert_eq!(own.queries, 1, "a miss asks once");
    });
}

/// One refused file refuses the directory: nothing is stored, and what is
/// refused is named.
#[test]
fn a_refused_file_stores_nothing() {
    run_test(async {
        let f = local();
        let site = seed_site(f, "static-refuse").await;
        for path in [
            "page.html",
            "app.js",
            "site.css",
            "font.woff2",
            "noextension",
            "pagefind/x.txt",
            "themes/x/x.svg",
            "plugins/x/x.png",
            ".hidden.txt",
            ".git/x.txt",
        ] {
            let dir = tempfile::tempdir().unwrap();
            write(dir.path(), "good.txt", "good");
            write(dir.path(), path, "refused");
            let (ok, said) =
                site_static(f, &["import", &site.machine, dir.path().to_str().unwrap()]).await;
            assert!(!ok, "{path} was accepted:\n{said}");
            let named = if path.starts_with(".git") {
                ".git"
            } else {
                path
            };
            assert!(said.contains(named), "{path} is not named:\n{said}");
            assert!(!said.contains("good.txt"), "{said}");
            assert!(objects(f, site.id).await.is_empty(), "{path}");
        }
        // A link out of the directory.
        let (dir, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(outside.path(), "secret.txt", "secret");
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), dir.path().join("a.txt"))
            .unwrap();
        let (ok, said) =
            site_static(f, &["import", &site.machine, dir.path().to_str().unwrap()]).await;
        assert!(!ok && said.contains("a.txt"), "{said}");
        assert!(objects(f, site.id).await.is_empty());
    });
}

/// The one site of an install that is not a network can have its own files
/// too, imported as `default`.
#[test]
fn a_single_site_serves_what_it_imported() {
    static DEFAULT_FILES: common::SiteLock = common::SiteLock::new("site_static_default");
    run_test(async {
        let f = single();
        DEFAULT_FILES.hold().await;
        defer_cleanup(move || async move {
            let uris: Vec<String> = sqlx::query_scalar(
                "DELETE FROM site_static_file WHERE tenant_id = $1 RETURNING uri",
            )
            .bind(DEFAULT_TENANT_ID)
            .fetch_all(&f.app.db)
            .await
            .unwrap();
            sweep(f, &uris).await;
        });
        let missing = get(f, "single.invalid", "/static/bg85h-single.txt", &[]).await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "bg85h-single.txt", "single");
        let (ok, said) = site_static(f, &["import", "default", dir.path().to_str().unwrap()]).await;
        assert!(ok, "{said}");
        let own = get(f, "single.invalid", "/static/bg85h-single.txt", &[]).await;
        assert_eq!(own.body, b"single");
    });
}
