#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every file a site writes lives under the site's own prefix (hosted
//! tenancy part S16, `docs/design/hosted-tenancy.md`, "Files per site").
//!
//! On a `host` mode install an import's `file` record is stored at
//! `{site}/{record.path}` and still serves at the address its content names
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

/// Both apps, each booted with `trovato_image_styles` enabled
/// (`common::boot_with_plugins_enabled`): `AppState` builds its image style
/// service only for a plugin enabled when it is made. The helper takes the
/// suites' boot lock, so no other process sees the plugin's status change or
/// changes it under this boot, and puts the status back once the app exists; the
/// plugin's status turn does the same for the targets that enable it without the
/// helper.
async fn build_fixtures() -> Fixtures {
    let build = |mode: TenantResolution| async move {
        let uploads = std::env::temp_dir().join(format!("trovato-bg57s16-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&uploads).expect("the files directory");
        let dir = uploads.clone();
        let app = common::plugin_turns::in_plugin_status_turns(
            &[IMAGE_STYLES],
            common::boot_with_plugins_enabled(&[IMAGE_STYLES], move |config| {
                config.database_max_connections = 8;
                config.runtime.tenant_resolution = mode;
                if mode == TenantResolution::Host {
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                }
                config.runtime.serve_unmanaged_files = true;
                config.uploads_dir = dir;
            }),
        )
        .await;
        assert!(
            app.state.image_styles().is_some(),
            "the fixture must construct ImageStyleService"
        );
        Fixture { app, uploads }
    };
    let host = build(TenantResolution::Host).await;
    let single = build(TenantResolution::Default).await;
    Fixtures { host, single }
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

/// A site with its own domain, owned by a new account.
struct Site {
    host: String,
    id: Uuid,
    machine: String,
    owner: Uuid,
}

impl Site {
    /// The site's prefix in the file store.
    fn prefix(&self) -> String {
        self.id.simple().to_string()
    }
}

/// A site made through the production service and routed by the app. When
/// the test ends its rows go, then everything stored under its prefix and
/// any derivative of its files outside it.
async fn seed_site(label: &str) -> Site {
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
    .expect("create the site");
    let id = created.tenant.id;
    let db = f.app.db.clone();
    let uploads = f.uploads.clone();
    defer_cleanup(move || async move {
        for sql in [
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
    Site {
        host,
        id,
        machine,
        owner: created.owner_id,
    }
}

/// Remove the site's prefix and the derivatives of its files the previous
/// layout kept outside it (`styles/<style>/<site>/...`).
fn remove_stored(uploads: &Path, site: Uuid) {
    let prefix = site.simple().to_string();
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

/// (a) Two sites each import a file record at `kt/logo.png`: each object is
/// read from and registered under its own site's prefix, each site serves its
/// own bytes at `/files/kt/logo.png`, and no other host serves either.
#[test]
fn two_sites_import_one_path_and_each_serves_its_own() {
    run_test(async {
        let f = host();
        let (a, b, c) = (
            seed_site("s16a").await,
            seed_site("s16b").await,
            seed_site("s16c").await,
        );
        let (bytes_a, bytes_b) = (png([200, 30, 30]), png([30, 30, 200]));
        place(f, &format!("{}/kt/logo.png", a.prefix()), &bytes_a);
        place(f, &format!("{}/kt/logo.png", b.prefix()), &bytes_b);

        let (file_a, file_b) = (Uuid::now_v7(), Uuid::now_v7());
        for (site, file) in [(&a, file_a), (&b, file_b)] {
            let lines = [
                file_line(file, site.owner, "kt/logo.png"),
                page_line(Uuid::now_v7(), site.owner, "/files/kt/logo.png"),
            ];
            let report = import_lines(f, Some(site.id), &lines)
                .await
                .unwrap_or_else(|e| panic!("import into {}: {e:#}", site.machine));
            assert_eq!(report.of("file").created, 1, "{report:?}");
            assert_eq!(
                stored(f, file).await,
                (
                    format!("local://{}/kt/logo.png", site.prefix()),
                    Some("/files/kt/logo.png".to_string())
                ),
                "the object is the site's, the address the record's"
            );
            let again = import_lines(f, Some(site.id), &lines[..1])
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
        // A site's storage key answers on its own host only.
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

/// (b) A derivative of a site's upload, and of a file its import placed, is
/// written under the site's prefix, and nothing of it outside.
#[test]
fn a_sites_derivatives_are_under_its_prefix() {
    run_test(async {
        let f = host();
        let a = seed_site("s16d").await;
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
            .expect("an upload is under its site's prefix")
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
                "{path}'s derivative is under the site's prefix: {made:?}"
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

/// (c) `config export --site` then `config import --site` into a fresh site
/// keeps each file's place under the prefix and its public path.
#[test]
fn a_config_export_keeps_each_files_uri_and_public_path() {
    run_test(async {
        let f = host();
        let a = seed_site("s16e").await;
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

        let b = seed_site("s16f").await;
        let scope = tenant_scope::of_site(&f.app.db, &b.machine).await.unwrap();
        tenant_scope::scope(
            scope,
            config_yaml::import_config(&storage(), &f.app.db, out.path(), false),
        )
        .await
        .expect("import into the fresh site");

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
        // The upload is stored under the fresh site's prefix and still answers
        // at the address the exported content names it by, its key on `a`.
        let mut wanted = vec![
            (
                format!("local://{}/{rest}", b.prefix()),
                Some(format!("/files/{}/{rest}", a.prefix())),
            ),
            (
                format!("local://{}/kt/logo.png", b.prefix()),
                Some("/files/kt/logo.png".to_string()),
            ),
        ];
        wanted.sort();
        assert_eq!(rows, wanted, "the fresh site's files keep their places");
        for (uri, _) in &rows {
            let key = uri.strip_prefix("local://").unwrap();
            assert!(f.uploads.join(key).is_file(), "{key} is stored");
        }
    });
}

/// (d) With `SERVE_UNMANAGED_FILES` on, a path with no `file_managed` row
/// answers on the network host and on no site's host.
#[test]
fn an_unmanaged_file_answers_on_the_network_host_only() {
    run_test(async {
        let f = host();
        let a = seed_site("s16g").await;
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
            "an unregistered path on a site"
        );
        let own = format!("/files/{}/loose/note.txt", a.prefix());
        let (status, _) = get(f, Some(&a.host), &own).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "an unregistered path under the site's own prefix"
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
            // The page, and the media item a save gave the file.
            let media: Option<Uuid> =
                sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
                    .bind(file)
                    .fetch_optional(&db)
                    .await
                    .expect("read the file's media item")
                    .flatten();
            let items: Vec<Uuid> = std::iter::once(page).chain(media).collect();
            for sql in [
                "UPDATE item SET current_revision_id = NULL WHERE id = ANY($1)",
                "DELETE FROM item_revision WHERE item_id = ANY($1)",
                "DELETE FROM item WHERE id = ANY($1)",
            ] {
                sqlx::query(sql)
                    .bind(&items)
                    .execute(&db)
                    .await
                    .unwrap_or_else(|e| panic!("{sql}: {e}"));
            }
            sqlx::query("DELETE FROM file_managed WHERE id = $1")
                .bind(file)
                .execute(&db)
                .await
                .expect("remove the file's row");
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

/// A text that names a site's file by its public path is decided as one that
/// names it by its storage key: a writer who may not view the file is refused
/// before anything is written, and its uploader may attach it.
#[test]
fn a_file_named_by_its_public_path_is_decided_before_it_is_attached() {
    use trovato_kernel::models::CreateItem;
    use trovato_kernel::tap::UserContext;
    run_test(async {
        let f = host();
        let a = seed_site("s16h").await;
        place(f, &format!("{}/kt/logo.png", a.prefix()), &png([3, 3, 3]));
        let file = Uuid::now_v7();
        import_lines(f, Some(a.id), &[file_line(file, a.owner, "kt/logo.png")])
            .await
            .expect("import the file");

        let name = common::username("s16writer");
        f.app
            .create_test_user(&name, "test-password-123", &format!("{name}@example.test"))
            .await;
        f.app.put_account_on_host(&name, &a.host).await;
        let writer = common::user_id_of(&f.app, &name).await;
        let perms = vec!["access content".to_string(), "create content".to_string()];
        let page = |author: Uuid, src: &str| CreateItem {
            item_type: "page".to_string(),
            title: "Logo".to_string(),
            author_id: author,
            status: Some(0),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(json!({
                "body": {"value": format!("<p><img src=\"{src}\"></p>"), "format": "filtered_html"}
            })),
            stage_id: None,
            language: None,
            log: None,
        };
        let key = format!("/files/{}/kt/logo.png", a.prefix());
        for src in ["/files/kt/logo.png", key.as_str()] {
            let refusal = tenant_scope::scope(
                scope_of(a.id),
                f.app.state.items().create(
                    page(writer, src),
                    &UserContext::authenticated(writer, perms.clone()),
                ),
            )
            .await
            .expect_err("a file the writer may not view");
            assert_eq!(
                refusal.downcast_ref::<trovato_kernel::content::WriteDenied>(),
                Some(&trovato_kernel::content::WriteDenied::Files),
                "{src}: {refusal:#}"
            );
        }
        let held: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_reference r JOIN file_managed f \
                 ON f.media_id = r.target_id WHERE f.id = $1",
        )
        .bind(file)
        .fetch_one(&f.app.db)
        .await
        .unwrap();
        assert_eq!(held, 0, "nothing was attached");

        let item = tenant_scope::scope(
            scope_of(a.id),
            f.app.state.items().create(
                page(a.owner, "/files/kt/logo.png"),
                &UserContext::authenticated(a.owner, perms.clone()),
            ),
        )
        .await
        .expect("the uploader attaches the file by its public path");
        let held: Vec<Uuid> = sqlx::query_scalar(
            "SELECT r.source_id FROM item_reference r JOIN file_managed f \
                 ON f.media_id = r.target_id WHERE f.id = $1",
        )
        .bind(file)
        .fetch_all(&f.app.db)
        .await
        .unwrap();
        assert_eq!(held, vec![item.id]);
    });
}

/// `config import --site` of another site's export keeps every address the
/// exported content names: an upload under the source's prefix and a file
/// stored outside any prefix before S16 both serve the fresh site's bytes at
/// the URLs its restored page holds, with the source's objects gone.
#[test]
fn a_restored_sites_content_finds_its_files_at_their_old_addresses() {
    run_test(async {
        let f = host();
        let a = seed_site("s16i").await;
        let (upload_bytes, legacy_bytes) = (png([11, 120, 13]), png([140, 15, 160]));
        let upload = tenant_scope::scope(scope_of(a.id), async {
            let up = f
                .app
                .state
                .files()
                .upload(a.owner, "pic.png", "image/png", &upload_bytes)
                .await
                .expect("upload");
            f.app.state.files().mark_permanent(up.id).await.unwrap();
            up
        })
        .await;
        // A file a site stored outside its prefix before S16, at a path its
        // content names: its row has no public path.
        let dir = format!("s16-legacy-{}", Uuid::now_v7().simple());
        let legacy_key = format!("{dir}/old.png");
        let uploads = f.uploads.clone();
        let removed = dir.clone();
        defer_cleanup(move || async move {
            let _ = std::fs::remove_dir_all(uploads.join(removed));
        });
        place(f, &legacy_key, &legacy_bytes);
        sqlx::query(
            "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
             created, changed, tenant_id) VALUES ($1, $2, 'old.png', $3, 'image/png', $4, 1, $5, $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(a.owner)
        .bind(format!("local://{legacy_key}"))
        .bind(legacy_bytes.len() as i64)
        .bind(Y2019)
        .bind(a.id)
        .execute(&f.app.db)
        .await
        .expect("the legacy file's row");
        let upload_key = upload.uri.strip_prefix("local://").unwrap().to_string();
        let (upload_url, legacy_url) = (
            format!("/files/{upload_key}"),
            format!("/files/{legacy_key}"),
        );
        let both = json!({
            "type": "item", "id": Uuid::now_v7(), "item_type": "page", "title": "Both",
            "author_id": a.owner, "created": Y2019, "changed": Y2019, "status": 1,
            "fields": {"body": {"value": format!(
                "<p><img src=\"{upload_url}\"><img src=\"{legacy_url}\"></p>"
            ), "format": "filtered_html"}}
        });
        import_lines(f, Some(a.id), &[both])
            .await
            .expect("the page");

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
        let b = seed_site("s16j").await;
        let scope = tenant_scope::of_site(&f.app.db, &b.machine).await.unwrap();
        tenant_scope::scope(
            scope,
            config_yaml::import_config(&storage(), &f.app.db, out.path(), false),
        )
        .await
        .expect("import into the fresh site");

        // Only the fresh site's objects are left to serve.
        std::fs::remove_file(f.uploads.join(&upload_key)).unwrap();
        std::fs::remove_file(f.uploads.join(&legacy_key)).unwrap();
        for (url, bytes) in [(&upload_url, &upload_bytes), (&legacy_url, &legacy_bytes)] {
            assert_eq!(
                get(f, Some(&b.host), url).await,
                (StatusCode::OK, bytes.clone()),
                "{url} on the fresh site"
            );
        }
        let outside: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM file_managed WHERE tenant_id = $1 AND uri NOT LIKE $2",
        )
        .bind(b.id)
        .bind(format!("local://{}/%", b.prefix()))
        .fetch_one(&f.app.db)
        .await
        .unwrap();
        assert_eq!(
            outside, 0,
            "every file of the fresh site is under its prefix"
        );
    });
}

/// Deleting a site's file, through the file service or an import's `delete`
/// record, removes its derivatives too, so a file stored at the same key
/// afterwards is never served a derivative made of the old bytes.
#[test]
fn a_deleted_files_derivatives_go_with_it() {
    run_test(async {
        let f = host();
        let a = seed_site("s16k").await;
        let derivatives_of = |rest: &str| -> Vec<String> {
            files_under(&f.uploads.join(a.prefix()).join("styles"))
                .into_iter()
                .filter(|m| m.ends_with(&format!("/{rest}")))
                .collect()
        };

        // An import's delete record, then new bytes at the same path.
        place(f, &format!("{}/kt/logo.png", a.prefix()), &png([250, 0, 0]));
        let old = Uuid::now_v7();
        import_lines(
            f,
            Some(a.id),
            &[
                file_line(old, a.owner, "kt/logo.png"),
                page_line(Uuid::now_v7(), a.owner, "/files/kt/logo.png"),
            ],
        )
        .await
        .expect("import the file");
        let (status, _) = get(f, Some(&a.host), "/files/styles/w400/kt/logo.png").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            !derivatives_of("kt/logo.png").is_empty(),
            "a derivative was made"
        );
        import_lines(
            f,
            Some(a.id),
            &[json!({"type": "delete", "kind": "file", "id": old})],
        )
        .await
        .expect("delete the file");
        assert_eq!(derivatives_of("kt/logo.png"), Vec::<String>::new());
        place(f, &format!("{}/kt/logo.png", a.prefix()), &png([0, 0, 250]));
        import_lines(
            f,
            Some(a.id),
            &[
                file_line(Uuid::now_v7(), a.owner, "kt/logo.png"),
                page_line(Uuid::now_v7(), a.owner, "/files/kt/logo.png"),
            ],
        )
        .await
        .expect("import new bytes at the path");
        let (status, body) = get(f, Some(&a.host), "/files/styles/w400/kt/logo.png").await;
        assert_eq!(status, StatusCode::OK);
        let pixel = image::load_from_memory(&body).unwrap().to_rgb8();
        let [r, _, b] = pixel.get_pixel(0, 0).0;
        assert!(
            b > 200 && r < 50,
            "made of the new bytes: {:?}",
            pixel.get_pixel(0, 0)
        );

        // The file service's delete.
        let upload = tenant_scope::scope(
            scope_of(a.id),
            f.app
                .state
                .files()
                .upload(a.owner, "pic.png", "image/png", &png([5, 200, 5])),
        )
        .await
        .expect("upload");
        let key = upload.uri.strip_prefix("local://").unwrap().to_string();
        let rest = key
            .strip_prefix(&format!("{}/", a.prefix()))
            .unwrap()
            .to_string();
        import_lines(
            f,
            Some(a.id),
            &[page_line(Uuid::now_v7(), a.owner, &format!("/files/{key}"))],
        )
        .await
        .expect("a page naming the upload");
        let (status, _) = get(f, Some(&a.host), &format!("/files/styles/w400/{key}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!derivatives_of(&rest).is_empty(), "a derivative was made");
        let deleted = tenant_scope::scope(scope_of(a.id), f.app.state.files().delete(upload.id))
            .await
            .expect("delete the upload");
        assert!(deleted);
        assert_eq!(derivatives_of(&rest), Vec::<String>::new());
    });
}

/// On a single site a first directory shaped like a site's id is an ordinary
/// directory: its derivatives are under `styles/` as before, and an original
/// under `{that}/styles/` is served by the `/files/` route.
#[test]
fn a_single_site_reads_no_prefix_into_its_paths() {
    run_test(async {
        let f = single();
        let name = common::username("s16hex");
        f.app
            .create_test_user(&name, "test-password-123", &format!("{name}@example.test"))
            .await;
        let owner = common::user_id_of(&f.app, &name).await;
        let (file, page) = (Uuid::now_v7(), Uuid::now_v7());
        let dir = Uuid::now_v7().simple().to_string();
        let path = format!("{dir}/logo.png");
        let (db, uploads, removed) = (f.app.db.clone(), f.uploads.clone(), dir.clone());
        defer_cleanup(move || async move {
            // The page, and the media item a save gave the file.
            let media: Option<Uuid> =
                sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
                    .bind(file)
                    .fetch_optional(&db)
                    .await
                    .expect("read the file's media item")
                    .flatten();
            let items: Vec<Uuid> = std::iter::once(page).chain(media).collect();
            for sql in [
                "UPDATE item SET current_revision_id = NULL WHERE id = ANY($1)",
                "DELETE FROM item_revision WHERE item_id = ANY($1)",
                "DELETE FROM item WHERE id = ANY($1)",
            ] {
                sqlx::query(sql)
                    .bind(&items)
                    .execute(&db)
                    .await
                    .unwrap_or_else(|e| panic!("{sql}: {e}"));
            }
            sqlx::query("DELETE FROM file_managed WHERE id = $1")
                .bind(file)
                .execute(&db)
                .await
                .expect("remove the file's row");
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
        place(f, &path, &png([9, 99, 199]));
        place(f, &format!("{dir}/styles/note.txt"), b"an original");
        import_lines(
            f,
            None,
            &[
                file_line(file, owner, &path),
                page_line(page, owner, &format!("/files/{path}")),
            ],
        )
        .await
        .expect("import");
        assert_eq!(stored_uri(f, file).await, format!("local://{path}"));

        let (status, _) = get(f, None, &format!("/files/styles/w400/{path}")).await;
        assert_eq!(status, StatusCode::OK);
        let made = files_under(&f.uploads.join("styles"));
        assert!(
            made.iter()
                .any(|m| m.starts_with("w400.") && m.ends_with(&format!("/{path}"))),
            "the derivative is under styles/: {made:?}"
        );
        assert_eq!(
            files_under(&f.uploads.join(&dir)),
            vec!["logo.png".to_string(), "styles/note.txt".to_string()],
            "nothing was written under the directory"
        );
        assert_eq!(
            get(f, None, &format!("/files/{dir}/styles/note.txt")).await,
            (StatusCode::OK, b"an original".to_vec())
        );
    });
}

/// A config import keeps an exported URI only where the store holds nothing:
/// two imports keeping one URI at once each end with their own bytes behind
/// their own row, and an object already at the URI, even one of the same
/// bytes, is never written over or removed.
#[test]
fn a_kept_uri_never_takes_another_object() {
    use trovato_kernel::file::{FileStatus, KeptPlace, MetadataChoice, StoreFile};
    run_test(async {
        let f = host();
        let a = seed_site("s16l").await;
        let files = f.app.state.files();
        let kept = format!("local://{}/kt/shared.png", a.prefix());
        let store = |id: Uuid, data: Vec<u8>| {
            let kept = kept.clone();
            async move {
                files
                    .store_within_ceiling_at(
                        StoreFile {
                            id,
                            owner_id: a.owner,
                            filename: "shared.png",
                            mime_type: "image/png",
                            data: &data,
                            status: FileStatus::Permanent,
                            tenant_id: Some(a.id),
                            metadata: MetadataChoice::SiteDefault,
                        },
                        KeptPlace {
                            uri: Some(&kept),
                            public_path: None,
                        },
                    )
                    .await
                    .map(|stored| (stored.uri, data))
            }
        };
        let (one, two) = (Uuid::now_v7(), Uuid::now_v7());
        let (first, second) = tokio::join!(
            tenant_scope::scope(scope_of(a.id), store(one, png([1, 100, 1]))),
            tenant_scope::scope(scope_of(a.id), store(two, png([100, 1, 1]))),
        );
        let (first, second) = (first.expect("first"), second.expect("second"));
        assert_ne!(first.0, second.0, "one URI, one file");
        assert!(
            first.0 == kept || second.0 == kept,
            "one keeps the URI: {first:?} {second:?}"
        );
        for (uri, data) in [&first, &second] {
            let key = uri.strip_prefix("local://").unwrap();
            assert_eq!(&std::fs::read(f.uploads.join(key)).unwrap(), data, "{uri}");
        }

        // An object no row names, of the very bytes a third file brings.
        let orphan = format!("{}/kt/orphan.png", a.prefix());
        let bytes = png([7, 7, 70]);
        place(f, &orphan, &bytes);
        let third = tenant_scope::scope(scope_of(a.id), async {
            files
                .store_within_ceiling_at(
                    StoreFile {
                        id: Uuid::now_v7(),
                        owner_id: a.owner,
                        filename: "orphan.png",
                        mime_type: "image/png",
                        data: &bytes,
                        status: FileStatus::Permanent,
                        tenant_id: Some(a.id),
                        metadata: MetadataChoice::SiteDefault,
                    },
                    KeptPlace {
                        uri: Some(&format!("local://{orphan}")),
                        public_path: Some("/files/kt/orphan.png"),
                    },
                )
                .await
        })
        .await
        .expect("third");
        assert_ne!(
            third.uri,
            format!("local://{orphan}"),
            "a held URI is not kept"
        );
        assert_eq!(std::fs::read(f.uploads.join(&orphan)).unwrap(), bytes);
    });
}
