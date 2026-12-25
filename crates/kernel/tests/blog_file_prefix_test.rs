#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every file a blog writes lives under the blog's own prefix (hosted
//! tenancy part S16, `docs/design/hosted-tenancy.md`, "Files per site").
//!
//! On a `host` mode install an import's `file` record is stored at
//! `{blog}/{record.path}` and still serves at the address its content names
//! (`file_managed.public_path`), an image derivative goes under its
//! original's prefix, a config export carries each file's storage URI and
//! public path into the next import, and a path with no `file_managed` row
//! answers only on the network host. A single site install serves all of
//! these as it did before.
//!
//! Requires Postgres and Redis, and the `trovato_image_styles` plugin built
//! (`./scripts/ci-build-plugins.sh`). The two apps here are this file's own,
//! each with a files directory of its own; every test removes the sites, rows
//! and stored objects it makes.

mod common;

use std::path::{Path, PathBuf};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::json;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::import::{ImportReport, import_with};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg57s16-files.invalid";
const BASE_DOMAIN: &str = "bg57s16-files.invalid";
const IMAGE_STYLES: &str = "trovato_image_styles";
const Y2019: i64 = 1_554_112_800;

/// An app and the directory its file store writes to.
struct Fixture {
    app: TestApp,
    uploads: PathBuf,
}

/// A `host` mode network and a single site, both serving unmanaged files.
struct Fixtures {
    host: Fixture,
    single: Fixture,
}

static FIXTURES: std::sync::OnceLock<Fixtures> = std::sync::OnceLock::new();

fn fixtures() -> &'static Fixtures {
    FIXTURES.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_fixtures()))
            .join()
            .expect("the test apps start")
    })
}

fn host() -> &'static Fixture {
    &fixtures().host
}

fn single() -> &'static Fixture {
    &fixtures().single
}

/// Both apps, built inside one window in which `trovato_image_styles` is
/// enabled: `AppState` builds its image style service only for a plugin
/// enabled when it is made. The plugin's status is put back the way it was
/// found once both exist, so other test binaries sharing the database are
/// unaffected.
async fn build_fixtures() -> Fixtures {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("connect for the fixture");
    let before: Option<i16> =
        sqlx::query_scalar("SELECT status FROM plugin_status WHERE name = $1")
            .bind(IMAGE_STYLES)
            .fetch_optional(&pool)
            .await
            .expect("read the plugin's status");
    trovato_kernel::plugin::status::install_plugin(&pool, IMAGE_STYLES, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{IMAGE_STYLES}': {e:#}"));

    let build = |mode: TenantResolution| async move {
        let uploads = std::env::temp_dir().join(format!("trovato-bg57s16-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&uploads).expect("the files directory");
        let dir = uploads.clone();
        let app = TestApp::with_config(move |config| {
            config.database_max_connections = 8;
            config.runtime.tenant_resolution = mode;
            if mode == TenantResolution::Host {
                config.runtime.network_host = Some(NETWORK_HOST.to_string());
                config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
            }
            config.runtime.serve_unmanaged_files = true;
            config.uploads_dir = dir;
        })
        .await;
        assert!(
            app.state.image_styles().is_some(),
            "the fixture must construct ImageStyleService"
        );
        Fixture { app, uploads }
    };
    let host = build(TenantResolution::Host).await;
    let single = build(TenantResolution::Default).await;

    match before {
        Some(status) => {
            sqlx::query("UPDATE plugin_status SET status = $2 WHERE name = $1")
                .bind(IMAGE_STYLES)
                .bind(status)
                .execute(&pool)
                .await
                .expect("restore the plugin's status");
        }
        None => {
            sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                .bind(IMAGE_STYLES)
                .execute(&pool)
                .await
                .expect("remove the plugin's status");
        }
    }
    pool.close().await;
    Fixtures { host, single }
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

/// A blog with its own domain, owned by a new account.
struct Blog {
    host: String,
    id: Uuid,
    machine: String,
    owner: Uuid,
}

impl Blog {
    /// The blog's prefix in the file store.
    fn prefix(&self) -> String {
        self.id.simple().to_string()
    }
}

/// A blog made through the production service and routed by the app. When
/// the test ends its rows go, then everything stored under its prefix and
/// any derivative of its files outside it.
async fn seed_blog(label: &str) -> Blog {
    let f = host();
    let suffix = &Uuid::now_v7().simple().to_string()[16..];
    let machine = format!("{label}-{suffix}");
    let owner = format!("s16owner{suffix}");
    let created = trovato_kernel::services::tenant_service::create_site_with_new_owner(
        &f.app.db,
        label,
        &machine,
        &owner,
        &format!("{owner}@bg57s16-files.invalid"),
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create the blog");
    let id = created.tenant.id;
    let db = f.app.db.clone();
    let uploads = f.uploads.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM file_reference WHERE tenant_id = $1",
            "UPDATE item SET current_revision_id = NULL WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE tenant_id = $1)",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM file_managed WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&db).await;
        }
        remove_stored(&uploads, id);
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
    Blog {
        host,
        id,
        machine,
        owner: created.owner_id,
    }
}

/// Remove the blog's prefix and the derivatives of its files the previous
/// layout kept outside it (`styles/<style>/<blog>/...`).
fn remove_stored(uploads: &Path, blog: Uuid) {
    let prefix = blog.simple().to_string();
    let _ = std::fs::remove_dir_all(uploads.join(&prefix));
    if let Ok(styles) = std::fs::read_dir(uploads.join("styles")) {
        for style in styles.flatten() {
            let _ = std::fs::remove_dir_all(style.path().join(&prefix));
        }
    }
}

/// Write `data` at `key` in a fixture's file store.
fn place(f: &Fixture, key: &str, data: &[u8]) {
    let full = f.uploads.join(key);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, data).unwrap();
}

/// An 8 by 8 PNG of one colour.
fn png(rgb: [u8; 3]) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(8, 8, image::Rgb(rgb));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .expect("encode png");
    buf.into_inner()
}

fn file_line(id: Uuid, owner: Uuid, path: &str) -> serde_json::Value {
    json!({
        "type": "file", "id": id, "owner_id": owner, "path": path,
        "filename": "logo.png", "mime_type": "image/png", "created": Y2019,
    })
}

/// A published page whose body names `src`, so an anonymous visitor may
/// fetch the file it references.
fn page_line(id: Uuid, author: Uuid, src: &str) -> serde_json::Value {
    json!({
        "type": "item", "id": id, "item_type": "page", "title": "Logo",
        "author_id": author, "created": Y2019, "changed": Y2019, "status": 1,
        "fields": {"body": {"value": format!("<p><img src=\"{src}\"></p>"), "format": "filtered_html"}}
    })
}

/// `trovato import`, in `tenant`'s scope when there is one.
async fn import_lines(
    f: &Fixture,
    tenant: Option<Uuid>,
    lines: &[serde_json::Value],
) -> anyhow::Result<ImportReport> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    let run = import_with(&f.app.state, text.as_bytes(), false, Default::default());
    match tenant {
        Some(tenant) => tenant_scope::scope(scope_of(tenant), run).await,
        None => run.await,
    }
}

/// A file's storage URI and public path.
async fn stored(f: &Fixture, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT uri, public_path FROM file_managed WHERE id = $1")
        .bind(id)
        .fetch_one(&f.app.db)
        .await
        .expect("the file's row")
}

/// A file's storage URI, a query a single site's schema before S16 answers.
async fn stored_uri(f: &Fixture, id: Uuid) -> String {
    sqlx::query_scalar("SELECT uri FROM file_managed WHERE id = $1")
        .bind(id)
        .fetch_one(&f.app.db)
        .await
        .expect("the file's row")
}

/// `GET path` on `host` (none on a single site), anonymously.
async fn get(f: &Fixture, host: Option<&str>, path: &str) -> (StatusCode, Vec<u8>) {
    let mut request = Request::get(path);
    if let Some(host) = host {
        request = request.header("host", host);
    }
    let response = f.app.request(request.body(Body::empty()).unwrap()).await;
    let status = response.status();
    let body = to_bytes(response.into_body(), 8 << 20).await.unwrap();
    (status, body.to_vec())
}

/// Every file under `dir`, as paths relative to it.
fn files_under(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// (a) Two blogs each import a file record at `kt/logo.png`: each object is
/// read from and registered under its own blog's prefix, each blog serves its
/// own bytes at `/files/kt/logo.png`, and no other host serves either.
#[test]
fn two_blogs_import_one_path_and_each_serves_its_own() {
    run_test(async {
        let f = host();
        let (a, b, c) = (
            seed_blog("s16a").await,
            seed_blog("s16b").await,
            seed_blog("s16c").await,
        );
        let (bytes_a, bytes_b) = (png([200, 30, 30]), png([30, 30, 200]));
        place(f, &format!("{}/kt/logo.png", a.prefix()), &bytes_a);
        place(f, &format!("{}/kt/logo.png", b.prefix()), &bytes_b);

        let (file_a, file_b) = (Uuid::now_v7(), Uuid::now_v7());
        for (blog, file) in [(&a, file_a), (&b, file_b)] {
            let lines = [
                file_line(file, blog.owner, "kt/logo.png"),
                page_line(Uuid::now_v7(), blog.owner, "/files/kt/logo.png"),
            ];
            let report = import_lines(f, Some(blog.id), &lines)
                .await
                .unwrap_or_else(|e| panic!("import into {}: {e:#}", blog.machine));
            assert_eq!(report.of("file").created, 1, "{report:?}");
            assert_eq!(
                stored(f, file).await,
                (
                    format!("local://{}/kt/logo.png", blog.prefix()),
                    Some("/files/kt/logo.png".to_string())
                ),
                "the object is the blog's, the address the record's"
            );
            let again = import_lines(f, Some(blog.id), &lines[..1])
                .await
                .expect("rerun");
            assert_eq!(again.changes(), 0, "a rerun changes nothing");
        }

        assert_eq!(
            get(f, Some(&a.host), "/files/kt/logo.png").await,
            (StatusCode::OK, bytes_a.clone())
        );
        assert_eq!(
            get(f, Some(&b.host), "/files/kt/logo.png").await,
            (StatusCode::OK, bytes_b.clone())
        );
        for host in [c.host.as_str(), NETWORK_HOST] {
            let (status, _) = get(f, Some(host), "/files/kt/logo.png").await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{host}");
        }
        // A blog's storage key answers on its own host only.
        let key_a = format!("/files/{}/kt/logo.png", a.prefix());
        assert_eq!(
            get(f, Some(&a.host), &key_a).await,
            (StatusCode::OK, bytes_a)
        );
        for host in [b.host.as_str(), c.host.as_str()] {
            let (status, _) = get(f, Some(host), &key_a).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{host} {key_a}");
        }
    });
}

/// (b) A derivative of a blog's upload, and of a file its import placed, is
/// written under the blog's prefix, and nothing of it outside.
#[test]
fn a_blogs_derivatives_are_under_its_prefix() {
    run_test(async {
        let f = host();
        let a = seed_blog("s16d").await;
        let upload = tenant_scope::scope(
            scope_of(a.id),
            f.app
                .state
                .files()
                .upload(a.owner, "pic.png", "image/png", &png([10, 200, 10])),
        )
        .await
        .expect("upload");
        let key = upload.uri.strip_prefix("local://").unwrap().to_string();
        let rest = key
            .strip_prefix(&format!("{}/", a.prefix()))
            .expect("an upload is under its blog's prefix")
            .to_string();
        place(f, &format!("{}/kt/logo.png", a.prefix()), &png([1, 2, 3]));
        let lines = [
            file_line(Uuid::now_v7(), a.owner, "kt/logo.png"),
            page_line(Uuid::now_v7(), a.owner, &format!("/files/{key}")),
            page_line(Uuid::now_v7(), a.owner, "/files/kt/logo.png"),
        ];
        import_lines(f, Some(a.id), &lines)
            .await
            .expect("import the pages");

        for path in [key.as_str(), "kt/logo.png"] {
            let (status, body) = get(f, Some(&a.host), &format!("/files/styles/w400/{path}")).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(image::load_from_memory(&body).is_ok(), "{path}");
        }

        let made = files_under(&f.uploads.join(a.prefix()).join("styles"));
        for path in [rest.as_str(), "kt/logo.png"] {
            assert!(
                made.iter()
                    .any(|m| m.starts_with("w400.") && m.ends_with(&format!("/{path}"))),
                "{path}'s derivative is under the blog's prefix: {made:?}"
            );
        }
        let outside: Vec<String> = files_under(&f.uploads.join("styles"))
            .into_iter()
            .filter(|m| m.contains(&a.prefix()))
            .collect();
        assert!(
            outside.is_empty(),
            "derivatives outside the prefix: {outside:?}"
        );
        // The plain route never reaches the derivatives under a prefix.
        for m in &made {
            let (status, _) = get(
                f,
                Some(&a.host),
                &format!("/files/{}/styles/{m}", a.prefix()),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{m}");
        }
    });
}

/// (c) `config export --site` then `config import --site` into a fresh blog
/// keeps each file's place under the prefix and its public path.
#[test]
fn a_config_export_keeps_each_files_uri_and_public_path() {
    run_test(async {
        let f = host();
        let a = seed_blog("s16e").await;
        let upload = tenant_scope::scope(scope_of(a.id), async {
            let up = f
                .app
                .state
                .files()
                .upload(a.owner, "pic.png", "image/png", &png([90, 90, 9]))
                .await
                .expect("upload");
            f.app.state.files().mark_permanent(up.id).await.unwrap();
            up
        })
        .await;
        place(f, &format!("{}/kt/logo.png", a.prefix()), &png([4, 5, 6]));
        let imported = Uuid::now_v7();
        import_lines(
            f,
            Some(a.id),
            &[file_line(imported, a.owner, "kt/logo.png")],
        )
        .await
        .expect("import the file");

        let storage =
            || DirectConfigStorage::new(f.app.db.clone()).with_files(f.app.state.files().clone());
        let out = tempfile::tempdir().expect("the export directory");
        let scope = tenant_scope::of_site(&f.app.db, &a.machine).await.unwrap();
        tenant_scope::scope(
            scope,
            config_yaml::export_config(&storage(), &f.app.db, out.path(), false),
        )
        .await
        .expect("export");
        let exported = std::fs::read_to_string(out.path().join(format!("file.{imported}.yml")))
            .expect("the file's entity");
        assert!(
            exported.contains(&format!("local://{}/kt/logo.png", a.prefix())),
            "{exported}"
        );
        assert!(exported.contains("/files/kt/logo.png"), "{exported}");

        let b = seed_blog("s16f").await;
        let scope = tenant_scope::of_site(&f.app.db, &b.machine).await.unwrap();
        tenant_scope::scope(
            scope,
            config_yaml::import_config(&storage(), &f.app.db, out.path(), false),
        )
        .await
        .expect("import into the fresh blog");

        let rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT uri, public_path FROM file_managed WHERE tenant_id = $1 ORDER BY uri",
        )
        .bind(b.id)
        .fetch_all(&f.app.db)
        .await
        .unwrap();
        let rest = upload
            .uri
            .strip_prefix(&format!("local://{}/", a.prefix()))
            .unwrap();
        let mut wanted = vec![
            (format!("local://{}/{rest}", b.prefix()), None),
            (
                format!("local://{}/kt/logo.png", b.prefix()),
                Some("/files/kt/logo.png".to_string()),
            ),
        ];
        wanted.sort();
        assert_eq!(rows, wanted, "the fresh blog's files keep their places");
        for (uri, _) in &rows {
            let key = uri.strip_prefix("local://").unwrap();
            assert!(f.uploads.join(key).is_file(), "{key} is stored");
        }
    });
}

/// (d) With `SERVE_UNMANAGED_FILES` on, a path with no `file_managed` row
/// answers on the network host and on no blog's host.
#[test]
fn an_unmanaged_file_answers_on_the_network_host_only() {
    run_test(async {
        let f = host();
        let a = seed_blog("s16g").await;
        let dir = format!("s16-loose-{}", Uuid::now_v7().simple());
        let uploads = f.uploads.clone();
        let removed = dir.clone();
        defer_cleanup(move || async move {
            let _ = std::fs::remove_dir_all(uploads.join(removed));
        });
        place(f, &format!("{dir}/note.txt"), b"placed by hand");
        place(
            f,
            &format!("{}/loose/note.txt", a.prefix()),
            b"placed for a",
        );

        let path = format!("/files/{dir}/note.txt");
        assert_eq!(
            get(f, Some(NETWORK_HOST), &path).await,
            (StatusCode::OK, b"placed by hand".to_vec())
        );
        let (status, _) = get(f, Some(&a.host), &path).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "an unregistered path on a blog"
        );
        let own = format!("/files/{}/loose/note.txt", a.prefix());
        let (status, _) = get(f, Some(&a.host), &own).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "an unregistered path under the blog's own prefix"
        );
    });
}

/// (e) A single site imports, makes derivatives and serves unmanaged files
/// exactly as before: the record's path is the storage key, and the
/// derivatives are under `styles/`.
#[test]
fn a_single_site_is_unchanged() {
    run_test(async {
        let f = single();
        let name = common::username("s16single");
        f.app
            .create_test_user(&name, "test-password-123", &format!("{name}@example.test"))
            .await;
        let owner = common::user_id_of(&f.app, &name).await;
        let (file, page) = (Uuid::now_v7(), Uuid::now_v7());
        let dir = format!("s16-single-{}", Uuid::now_v7().simple());
        let path = format!("{dir}/logo.png");
        let (db, uploads, removed) = (f.app.db.clone(), f.uploads.clone(), dir.clone());
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM file_reference WHERE item_id = $1 OR file_id = $2",
                "UPDATE item SET current_revision_id = NULL WHERE id = $1",
                "DELETE FROM item_revision WHERE item_id = $1",
                "DELETE FROM item WHERE id = $1",
                "DELETE FROM file_managed WHERE id = $2",
            ] {
                let _ = sqlx::query(sql).bind(page).bind(file).execute(&db).await;
            }
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(owner)
                .execute(&db)
                .await;
            let _ = std::fs::remove_dir_all(uploads.join(&removed));
            if let Ok(styles) = std::fs::read_dir(uploads.join("styles")) {
                for style in styles.flatten() {
                    let _ = std::fs::remove_dir_all(style.path().join(&removed));
                }
            }
        });
        let bytes = png([7, 77, 177]);
        place(f, &path, &bytes);
        place(f, &format!("{dir}/loose.txt"), b"unmanaged");

        let report = import_lines(
            f,
            None,
            &[
                file_line(file, owner, &path),
                page_line(page, owner, &format!("/files/{path}")),
            ],
        )
        .await
        .expect("import");
        assert_eq!(report.of("file").created, 1, "{report:?}");
        assert_eq!(stored_uri(f, file).await, format!("local://{path}"));

        assert_eq!(
            get(f, None, &format!("/files/{path}")).await,
            (StatusCode::OK, bytes)
        );
        let (status, body) = get(f, None, &format!("/files/styles/w400/{path}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(image::load_from_memory(&body).is_ok());
        let made = files_under(&f.uploads.join("styles"));
        assert!(
            made.iter()
                .any(|m| m.starts_with("w400.") && m.ends_with(&format!("/{path}"))),
            "the derivative is under styles/: {made:?}"
        );
        assert_eq!(
            get(f, None, &format!("/files/{dir}/loose.txt")).await,
            (StatusCode::OK, b"unmanaged".to_vec())
        );
    });
}
