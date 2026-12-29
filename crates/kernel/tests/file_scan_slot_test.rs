#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B321a: the `file.scan` slot (`docs/design/slots.md`).
//!
//! Every file the file service stores is checked by the providers the operator
//! chose (`SLOT_FILE_SCAN`) before anyone can see it. Proven here, through the
//! real routes and services: a clean file is stored and records its verdict; a
//! file holding the EICAR test string is refused on every upload path (`/file/upload`,
//! the block editor, a plugin's multipart route, config import and
//! `trovato import`) with nothing stored (no row, no object) and a security
//! audit event; any one `infected` among several providers refuses; a provider
//! error follows `FILE_SCAN_ON_ERROR`; a file over `FILE_SCAN_MAX_BYTES` follows
//! `FILE_SCAN_OVERSIZE`; a provider that asks for the hash never receives bytes;
//! the built in provider changes nothing; and a provider that declares `db` or
//! `mail` is refused when its manifest loads.
//!
//! The scripted providers `test_file_scan` (asks for bytes) and
//! `test_file_scan_hash` (asks for the hash) answer as their `verdict` plugin
//! variable says and record what they were handed in `last`. The variables are
//! site wide, so every test here takes the one turn, across every process on
//! the database.
//!
//! Needs PostgreSQL, Redis and the plugins built by `scripts/ci-build-plugins.sh`.

mod common;

use std::path::Path;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{SiteLock, TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::config_storage::yaml::import_config;
use trovato_kernel::import::{ImportOptions, import_with};
use trovato_kernel::models::SiteConfig;
use trovato_kernel::plugin::PluginInfo;
use trovato_kernel::plugin::status;
use trovato_kernel::services::file_scan::{FileScanConfig, ScanOnError, ScanOversize};
use trovato_kernel::slots::SlotChoices;
use uuid::Uuid;

const BYTES: &str = "test_file_scan";
const HASH: &str = "test_file_scan_hash";
const EICAR: &[u8] = b"X5O!P%@AP[4\\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*";

/// The scripted providers' variables and `plugin_status` rows are site wide,
/// so tests take turns: in this process and in the other copy of this binary
/// on the same database (the flake gate's second lane), which a process-local
/// mutex never saw.
static TURN: SiteLock = SiteLock::new("plugin:test_file_scan");

/// This file's turn, then `test_plugin_api`'s: each test enables that plugin too
/// and puts its row back at the end, and other targets load it or switch it off.
async fn take_turn() {
    TURN.hold().await;
    common::plugin_turns::plugin_status_turn("test_plugin_api")
        .hold()
        .await;
}

/// Set a plugin variable for the test, and remove it (and the call record) after.
async fn set_var(db: &sqlx::PgPool, plugin: &str, name: &str, value: &str) {
    let key = format!("plugin.{plugin}.{name}");
    SiteConfig::set(db, &key, json!(value)).await.unwrap();
    for stale in ["last", "calls"] {
        SiteConfig::delete(db, &format!("plugin.{plugin}.{stale}"))
            .await
            .ok();
    }
    let db = db.clone();
    let plugin = plugin.to_string();
    let name = name.to_string();
    defer_cleanup(move || async move {
        for n in [name.as_str(), "last", "calls"] {
            SiteConfig::delete(&db, &format!("plugin.{plugin}.{n}"))
                .await
                .ok();
        }
    });
}

/// What the provider last recorded it was handed.
async fn last_seen(db: &sqlx::PgPool, plugin: &str) -> Option<Value> {
    let v = SiteConfig::get(db, &format!("plugin.{plugin}.last"))
        .await
        .unwrap()?;
    serde_json::from_str(v.as_str()?).ok()
}

async fn enable(db: &sqlx::PgPool, name: &str) {
    // What the row was before, so cleanup puts it back (or removes the row this
    // test created).
    let before: Option<i16> =
        sqlx::query_scalar("SELECT status FROM plugin_status WHERE name = $1")
            .bind(name)
            .fetch_optional(db)
            .await
            .unwrap();
    status::install_plugin(db, name, "0.107.0").await.unwrap();
    status::set_status(db, name, status::STATUS_ENABLED)
        .await
        .unwrap();
    let db = db.clone();
    let name = name.to_string();
    defer_cleanup(move || async move {
        match before {
            Some(prior) => {
                status::set_status(&db, &name, prior).await.ok();
            }
            None => {
                sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                    .bind(&name)
                    .execute(&db)
                    .await
                    .ok();
            }
        }
    });
}

fn policy(on_error: ScanOnError, oversize: ScanOversize, max_bytes: u64) -> FileScanConfig {
    FileScanConfig {
        on_error,
        oversize,
        max_bytes,
    }
}

/// The plugins these tests use.
const PLUGINS: [&str; 3] = [BYTES, HASH, "test_plugin_api"];

/// A plugins directory that holds only [`PLUGINS`], for the tests of the
/// slot's own rules. An app compiles every enabled plugin it finds, and the
/// tests build an app each, one after the other: with the whole `plugins/`
/// directory each new plugin of the kernel made every one of them slower.
fn plugins_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in PLUGINS {
        let built = common::project_root().join("plugins").join(name);
        assert!(
            built.join(format!("{name}.wasm")).exists(),
            "'{name}' is not built: ./scripts/ci-build-plugins.sh"
        );
        std::os::unix::fs::symlink(built, dir.path().join(name)).unwrap();
    }
    dir
}

/// A site whose `file.scan` slot is `setting`, with the scripted providers
/// enabled and no plugin but [`PLUGINS`].
async fn site(setting: &'static str, scan: FileScanConfig) -> TestApp {
    let plugins = plugins_dir();
    let path = plugins.path().to_path_buf();
    let app = site_in(path, setting, scan).await;
    defer_cleanup(move || async move { drop(plugins) });
    app
}

/// [`site`] with every enabled plugin of `plugins/`, as a real site runs them:
/// for the tests that upload through the routes, where other plugins act too.
async fn full_site(setting: &'static str, scan: FileScanConfig) -> TestApp {
    site_in(common::project_root().join("plugins"), setting, scan).await
}

async fn site_in(
    plugins: std::path::PathBuf,
    setting: &'static str,
    scan: FileScanConfig,
) -> TestApp {
    let shared = shared_app().await;
    for name in PLUGINS {
        enable(&shared.db, name).await;
    }
    let app = TestApp::with_config(move |c| {
        c.plugins_dirs = vec![plugins];
        c.slots =
            SlotChoices::from_settings(|k| (k == "SLOT_FILE_SCAN").then(|| setting.to_string()))
                .unwrap();
        c.file_scan = scan;
        c.database_max_connections = 4;
    })
    .await;
    // `AppState` keeps background tasks that hold the pool, so a dropped app's
    // connections stay open for the life of the process. Kept open, one app
    // per test here (13) plus the shared app's 25, in each of two copies of
    // this binary, is more than the server's 100 connections, and the next
    // test's seed pool timed out connecting. Close the pool when the test ends.
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        pool.close().await;
    });
    app
}

fn default_scan() -> FileScanConfig {
    FileScanConfig::default()
}

fn unique(stem: &str, ext: &str) -> String {
    format!("{stem}-{}.{ext}", Uuid::now_v7().simple())
}

async fn rows_named(app: &TestApp, name: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM file_managed WHERE filename = $1")
        .bind(name)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Objects in the file store whose name ends with `name`.
fn objects_named(app: &TestApp, name: &str) -> usize {
    fn walk(dir: &Path, name: &str, n: &mut usize) {
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, name, n);
            } else if path.to_string_lossy().ends_with(name) {
                *n += 1;
            }
        }
    }
    let mut n = 0;
    walk(app.state.files().local_dir().unwrap(), name, &mut n);
    n
}

/// Remove what a test stored under `name`: rows and objects.
fn forget(app: &TestApp, name: &str) {
    let db = app.db.clone();
    let state = app.state.clone();
    let name = name.to_string();
    defer_cleanup(move || async move {
        let uris: Vec<String> =
            sqlx::query_scalar("SELECT uri FROM file_managed WHERE filename = $1")
                .bind(&name)
                .fetch_all(&db)
                .await
                .unwrap_or_default();
        for uri in uris {
            let _ = state.files().storage().delete(&uri).await;
        }
        let _ = sqlx::query("DELETE FROM file_managed WHERE filename = $1")
            .bind(&name)
            .execute(&db)
            .await;
    });
}

async fn nothing_stored(app: &TestApp, name: &str) {
    assert_eq!(rows_named(app, name).await, 0, "no row for {name}");
    assert_eq!(objects_named(app, name), 0, "no object for {name}");
}

async fn refusals_audited(app: &TestApp, name: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT details FROM security_audit_log WHERE kind = 'file.upload_refused' \
         AND details->>'filename' = $1",
    )
    .bind(name)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

async fn csrf_token(app: &TestApp, cookies: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get("/user/login").body(Body::empty()).unwrap(),
            cookies,
        )
        .await;
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&bytes);
    for needle in ["name=\"csrf_token\"", "name=\"_token\"", "name=\"token\""] {
        if let Some(pos) = html.find(needle)
            && let Some(rel) = html[pos..].find("value=\"")
        {
            let start = pos + rel + 7;
            let end = start + html[start..].find('"').unwrap();
            if end > start {
                return html[start..end].to_string();
            }
        }
    }
    panic!("no CSRF token on the login page");
}

fn multipart(boundary: &str, filename: &str, content_type: &str, data: &[u8]) -> Vec<u8> {
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
         Content-Type: {content_type}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// A signed in administrator.
async fn admin(app: &TestApp, label: &str) -> (String, String) {
    let name = common::username(label);
    let cookies = app
        .create_and_login_admin(&name, "Scan-Slot-Pass-1", &format!("{name}@example.test"))
        .await;
    let token = csrf_token(app, &cookies).await;
    (cookies, token)
}

async fn post_upload(
    app: &TestApp,
    session: &(String, String),
    path: &str,
    filename: &str,
    content_type: &str,
    data: &[u8],
) -> (StatusCode, Value) {
    let boundary = "----b321aBoundary";
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header("X-CSRF-Token", &session.1)
                .body(Body::from(multipart(
                    boundary,
                    filename,
                    content_type,
                    data,
                )))
                .unwrap(),
            &session.0,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([x as u8, y as u8, 1]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn eicar_text() -> Vec<u8> {
    let mut v = b"a harmless header\n".to_vec();
    v.extend_from_slice(EICAR);
    v
}

fn assert_refusal(status: StatusCode, body: &Value, path: &str) {
    assert!(
        status.is_client_error(),
        "{path}: refused, got {status}: {body}"
    );
    let text = body.to_string();
    assert!(
        text.contains("Eicar-Test-Signature") && text.to_lowercase().contains("malware"),
        "{path}: the message says what was found: {body}"
    );
}

// ---------------------------------------------------------------------------
// A clean file, and the built in provider
// ---------------------------------------------------------------------------

#[test]
fn a_clean_file_is_stored_and_its_verdict_recorded() {
    run_test(async {
        take_turn().await;
        let app = full_site("plugin:test_file_scan", default_scan()).await;
        set_var(&app.db, BYTES, "verdict", "eicar").await;
        let name = unique("b321a-clean", "txt");
        forget(&app, &name);
        let session = admin(&app, "b321a_clean").await;
        let (status, body) = post_upload(
            &app,
            &session,
            "/file/upload",
            &name,
            "text/plain",
            b"hello",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let row: (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT scan_verdict, scan_provider FROM file_managed WHERE filename = $1",
        )
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(row.0.as_deref(), Some("clean"));
        assert_eq!(row.1.as_deref(), Some("plugin:test_file_scan"));
        let seen = last_seen(&app.db, BYTES)
            .await
            .expect("the provider was asked");
        assert_eq!(seen["had_bytes"], true);
        assert_eq!(seen["size"], 5);
    });
}

#[test]
fn with_the_builtin_provider_nothing_changes() {
    run_test(async {
        let app = shared_app().await;
        let name = unique("b321a-builtin", "txt");
        forget(app, &name);
        // The EICAR string goes in: the built in provider scans nothing.
        let stored = app
            .state
            .files()
            .upload(Uuid::nil(), &name, "text/plain", &eicar_text())
            .await
            .expect("the built in provider answers clean");
        assert_eq!(stored.filename, name);
        let row: (Option<String>, Option<String>) =
            sqlx::query_as("SELECT scan_verdict, scan_provider FROM file_managed WHERE id = $1")
                .bind(stored.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(row.0.as_deref(), Some("clean"));
        assert_eq!(row.1.as_deref(), Some("builtin"));
        assert!(refusals_audited(app, &name).await.is_empty());
    });
}

// ---------------------------------------------------------------------------
// Every upload path
// ---------------------------------------------------------------------------

#[test]
fn an_infected_file_is_refused_on_the_upload_route() {
    run_test(async {
        take_turn().await;
        let app = full_site("plugin:test_file_scan", default_scan()).await;
        set_var(&app.db, BYTES, "verdict", "eicar").await;
        let name = unique("b321a-upload", "txt");
        forget(&app, &name);
        let session = admin(&app, "b321a_up").await;
        let (status, body) = post_upload(
            &app,
            &session,
            "/file/upload",
            &name,
            "text/plain",
            &eicar_text(),
        )
        .await;
        assert_refusal(status, &body, "/file/upload");
        nothing_stored(&app, &name).await;
        let events = refusals_audited(&app, &name).await;
        assert_eq!(events.len(), 1, "one audit event: {events:?}");
        assert_eq!(events[0]["provider"], "plugin:test_file_scan");
        assert_eq!(events[0]["signature"], "Eicar-Test-Signature");
        assert!(events[0]["sha256"].as_str().is_some_and(|h| h.len() == 64));
        assert!(
            !events[0].to_string().contains("EICAR-STANDARD"),
            "never the bytes: {events:?}"
        );
    });
}

#[test]
fn an_infected_file_is_refused_by_the_block_editor_upload() {
    run_test(async {
        take_turn().await;
        let app = full_site("plugin:test_file_scan", default_scan()).await;
        app.ensure_plugin_enabled("trovato_block_editor").await;
        // An image cannot carry the string through the metadata stripper, so
        // the scripted provider calls this one infected whatever it holds.
        set_var(&app.db, BYTES, "verdict", "infected").await;
        let name = unique("b321a-editor", "png");
        forget(&app, &name);
        let session = admin(&app, "b321a_ed").await;
        let (status, body) = post_upload(
            &app,
            &session,
            "/api/v1/block-editor/upload",
            &name,
            "image/png",
            &png(),
        )
        .await;
        assert!(status.is_client_error(), "{status}: {body}");
        assert_eq!(body["success"], 0, "{body}");
        assert!(body.to_string().contains("Test.Scripted"), "{body}");
        nothing_stored(&app, &name).await;
        assert_eq!(refusals_audited(&app, &name).await.len(), 1);
        // And the same route stores a clean image.
        set_var(&app.db, BYTES, "verdict", "clean").await;
        let session = (session.0.clone(), csrf_token(&app, &session.0).await);
        let (status, body) = post_upload(
            &app,
            &session,
            "/api/v1/block-editor/upload",
            &name,
            "image/png",
            &png(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(rows_named(&app, &name).await, 1);
    });
}

#[test]
fn an_infected_file_is_refused_by_a_plugin_multipart_route() {
    run_test(async {
        take_turn().await;
        let app = full_site("plugin:test_file_scan", default_scan()).await;
        app.ensure_plugin_enabled("test_plugin_api").await;
        set_var(&app.db, BYTES, "verdict", "eicar").await;
        let name = unique("b321a-plugin", "txt");
        forget(&app, &name);
        let session = admin(&app, "b321a_pl").await;
        let (status, body) = post_upload(
            &app,
            &session,
            "/tpa/upload/echo",
            &name,
            "text/plain",
            &eicar_text(),
        )
        .await;
        assert_refusal(status, &body, "/tpa/upload/echo");
        nothing_stored(&app, &name).await;
        assert_eq!(refusals_audited(&app, &name).await.len(), 1);
    });
}

#[test]
fn an_infected_file_is_refused_by_config_import() {
    run_test(async {
        take_turn().await;
        let app = site("plugin:test_file_scan", default_scan()).await;
        set_var(&app.db, BYTES, "verdict", "eicar").await;
        let name = unique("b321a-config", "txt");
        forget(&app, &name);
        let dir = std::env::temp_dir().join(format!("b321a_set_{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(dir.join("files")).unwrap();
        let dir_cleanup = dir.clone();
        defer_cleanup(move || async move {
            let _ = std::fs::remove_dir_all(&dir_cleanup);
        });
        let id = Uuid::now_v7();
        std::fs::write(
            dir.join(format!("file.{id}.yml")),
            format!("id: {id}\nfilename: {name}\nfilemime: text/plain\npath: files/{name}\n"),
        )
        .unwrap();
        std::fs::write(dir.join("files").join(&name), eicar_text()).unwrap();
        let err = import_config(app.config_storage().as_ref(), &app.db, &dir, false)
            .await
            .expect_err("the set is refused");
        let text = format!("{err:#}");
        assert!(text.contains("Eicar-Test-Signature"), "{text}");
        nothing_stored(&app, &name).await;
        let row: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM file_managed WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(row, 0);
        assert_eq!(refusals_audited(&app, &name).await.len(), 1);
    });
}

#[test]
fn trovato_import_refuses_an_infected_record_and_carries_on() {
    run_test(async {
        take_turn().await;
        let app = site("plugin:test_file_scan", default_scan()).await;
        set_var(&app.db, BYTES, "verdict", "eicar").await;
        let owner = Uuid::nil();
        let dir = format!("b321a_import_{}", Uuid::now_v7().simple());
        let (bad, good) = (unique("bad", "txt"), unique("good", "txt"));
        let root = app.state.files().local_dir().unwrap().join(&dir);
        std::fs::create_dir_all(&root).unwrap();
        let root_cleanup = root.clone();
        defer_cleanup(move || async move {
            let _ = std::fs::remove_dir_all(&root_cleanup);
        });
        std::fs::write(root.join(&bad), eicar_text()).unwrap();
        std::fs::write(root.join(&good), b"fine").unwrap();
        forget(&app, &bad);
        forget(&app, &good);
        let line = |name: &str| {
            format!(
                "{}\n",
                json!({
                    "type": "file", "id": Uuid::now_v7(), "owner_id": owner,
                    "path": format!("{dir}/{name}"), "filename": name,
                    "mime_type": "text/plain", "created": 1_388_534_400,
                })
            )
        };
        let lines = format!("{}{}", line(&bad), line(&good));
        let report = import_with(
            &app.state,
            lines.as_bytes(),
            false,
            ImportOptions::default(),
        )
        .await
        .expect("a refused record does not fail the import");
        assert_eq!(report.refused.len(), 1, "{report:?}");
        assert!(
            report.refused[0].message.contains("Eicar-Test-Signature"),
            "{report:?}"
        );
        assert_eq!(rows_named(&app, &bad).await, 0, "the infected record");
        assert_eq!(rows_named(&app, &good).await, 1, "the rest continues");
        assert_eq!(refusals_audited(&app, &bad).await.len(), 1);
    });
}

// ---------------------------------------------------------------------------
// The fold, the error policy, the byte limit
// ---------------------------------------------------------------------------

/// Upload `data` straight to the file service, returning the refusal text.
async fn upload(app: &TestApp, name: &str, data: &[u8]) -> Result<(), String> {
    forget(app, name);
    app.state
        .files()
        .upload(Uuid::nil(), name, "text/plain", data)
        .await
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
}

#[test]
fn one_infected_answer_refuses_whatever_the_other_provider_says() {
    run_test(async {
        take_turn().await;
        let app = site(
            "plugin:test_file_scan,plugin:test_file_scan_hash",
            default_scan(),
        )
        .await;
        for (bytes, hash, accepted) in [
            ("clean", "clean", true),
            ("infected", "clean", false),
            ("clean", "infected", false),
            ("infected", "infected", false),
        ] {
            set_var(&app.db, BYTES, "verdict", bytes).await;
            set_var(&app.db, HASH, "verdict", hash).await;
            let name = unique("b321a-fold", "txt");
            let result = upload(&app, &name, b"some text").await;
            assert_eq!(result.is_ok(), accepted, "{bytes}/{hash}: {result:?}");
            if !accepted {
                nothing_stored(&app, &name).await;
            }
        }
    });
}

#[test]
fn a_hash_provider_never_receives_bytes() {
    run_test(async {
        take_turn().await;
        let app = site(
            "plugin:test_file_scan,plugin:test_file_scan_hash",
            default_scan(),
        )
        .await;
        set_var(&app.db, BYTES, "verdict", "clean").await;
        set_var(&app.db, HASH, "verdict", "clean").await;
        upload(&app, &unique("b321a-hash", "txt"), b"twelve bytes")
            .await
            .unwrap();
        let with = last_seen(&app.db, BYTES).await.unwrap();
        let without = last_seen(&app.db, HASH).await.unwrap();
        assert_eq!(with["had_bytes"], true);
        assert_eq!(without["had_bytes"], false);
        assert_eq!(without["size"], 12);
        assert_eq!(with["sha256"], without["sha256"]);
        assert_eq!(without["sha256"].as_str().unwrap().len(), 64);
    });
}

#[test]
fn a_provider_error_follows_the_error_policy() {
    run_test(async {
        take_turn().await;
        let strict = site("plugin:test_file_scan", default_scan()).await;
        for verdict in ["error", "trap", "junk"] {
            set_var(&strict.db, BYTES, "verdict", verdict).await;
            let name = unique("b321a-error", "txt");
            let err = upload(&strict, &name, b"text")
                .await
                .expect_err("strict by default: an error refuses");
            assert!(err.contains("could not be scanned"), "{verdict}: {err}");
            nothing_stored(&strict, &name).await;
        }
    });
}

#[test]
fn a_provider_error_is_accepted_when_the_operator_says_so() {
    run_test(async {
        take_turn().await;
        let app = site(
            "plugin:test_file_scan",
            policy(ScanOnError::Accept, ScanOversize::Refuse, 5 * 1024 * 1024),
        )
        .await;
        set_var(&app.db, BYTES, "verdict", "error").await;
        let name = unique("b321a-accept", "txt");
        upload(&app, &name, b"text").await.expect("accepted");
        let verdict: Option<String> =
            sqlx::query_scalar("SELECT scan_verdict FROM file_managed WHERE filename = $1")
                .bind(&name)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            verdict.as_deref(),
            Some("error"),
            "the record says it was not scanned"
        );
        // An infected answer is never an error to accept.
        set_var(&app.db, BYTES, "verdict", "infected").await;
        let bad = unique("b321a-accept-bad", "txt");
        assert!(upload(&app, &bad, b"text").await.is_err());
        nothing_stored(&app, &bad).await;
    });
}

#[test]
fn an_oversize_file_follows_the_oversize_policy() {
    run_test(async {
        take_turn().await;
        let big = vec![b'a'; 2000];
        // Refuse (the default): the provider is never asked.
        let app = site(
            "plugin:test_file_scan",
            policy(ScanOnError::Refuse, ScanOversize::Refuse, 1000),
        )
        .await;
        set_var(&app.db, BYTES, "verdict", "clean").await;
        let name = unique("b321a-big", "txt");
        let err = upload(&app, &name, &big).await.expect_err("refused");
        assert!(err.contains("FILE_SCAN_MAX_BYTES"), "{err}");
        nothing_stored(&app, &name).await;
        assert!(last_seen(&app.db, BYTES).await.is_none(), "never asked");
        upload(&app, &unique("b321a-small", "txt"), &big[..1000])
            .await
            .expect("at the limit is scanned");
        drop(app);

        // hash_only with only a bytes provider: nobody can scan it, so refused.
        let app = site(
            "plugin:test_file_scan",
            policy(ScanOnError::Refuse, ScanOversize::HashOnly, 1000),
        )
        .await;
        set_var(&app.db, BYTES, "verdict", "clean").await;
        let name = unique("b321a-big2", "txt");
        upload(&app, &name, &big)
            .await
            .expect_err("no hash provider");
        nothing_stored(&app, &name).await;
        drop(app);

        // hash_only with a hash provider: only it is asked, with no bytes.
        let app = site(
            "plugin:test_file_scan,plugin:test_file_scan_hash",
            policy(ScanOnError::Refuse, ScanOversize::HashOnly, 1000),
        )
        .await;
        set_var(&app.db, BYTES, "verdict", "infected").await;
        set_var(&app.db, HASH, "verdict", "clean").await;
        let name = unique("b321a-big3", "txt");
        upload(&app, &name, &big)
            .await
            .expect("the hash provider is the only one asked");
        let recorded: Option<String> =
            sqlx::query_scalar("SELECT scan_provider FROM file_managed WHERE filename = $1")
                .bind(&name)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            recorded.as_deref(),
            Some("plugin:test_file_scan_hash"),
            "the bytes provider never saw the file, so it is not credited"
        );
        assert!(last_seen(&app.db, BYTES).await.is_none());
        assert_eq!(last_seen(&app.db, HASH).await.unwrap()["had_bytes"], false);
        set_var(&app.db, HASH, "verdict", "infected").await;
        let name = unique("b321a-big4", "txt");
        upload(&app, &name, &big)
            .await
            .expect_err("infected by hash");
        nothing_stored(&app, &name).await;
    });
}

// ---------------------------------------------------------------------------
// Settings and manifests
// ---------------------------------------------------------------------------

fn settings(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |k| {
        pairs
            .iter()
            .find(|(name, _)| *name == k)
            .map(|(_, v)| (*v).to_string())
    }
}

#[test]
fn the_settings_default_to_strict_and_refuse_a_limit_the_plugins_cannot_carry() {
    let none = FileScanConfig::from_settings(settings(&[])).unwrap();
    assert_eq!(none.on_error, ScanOnError::Refuse);
    assert_eq!(none.oversize, ScanOversize::Refuse);
    assert!(none.max_bytes <= FileScanConfig::max_possible_bytes());
    let set = FileScanConfig::from_settings(settings(&[
        ("FILE_SCAN_ON_ERROR", "accept"),
        ("FILE_SCAN_OVERSIZE", "hash_only"),
        ("FILE_SCAN_MAX_BYTES", "1MiB"),
    ]))
    .unwrap();
    assert_eq!(set.on_error, ScanOnError::Accept);
    assert_eq!(set.oversize, ScanOversize::HashOnly);
    assert_eq!(set.max_bytes, 1024 * 1024);
    for bad in [
        ("FILE_SCAN_ON_ERROR", "shrug"),
        ("FILE_SCAN_OVERSIZE", "skip"),
        ("FILE_SCAN_MAX_BYTES", "lots"),
    ] {
        let pairs: &'static [(&str, &str)] = Box::leak(Box::new([bad]));
        let e = FileScanConfig::from_settings(settings(pairs)).unwrap_err();
        assert!(e.to_string().contains(bad.0), "{e}");
    }
    let e = FileScanConfig::from_settings(settings(&[("FILE_SCAN_MAX_BYTES", "64MiB")]))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("FILE_SCAN_MAX_BYTES")
            && e.contains(&FileScanConfig::max_possible_bytes().to_string()),
        "the computed maximum is named: {e}"
    );
}

fn manifest(interfaces: &str) -> String {
    format!(
        "name = \"scanner\"\ndescription = \"d\"\nversion = \"0.1.0\"\napi_version = \"0.107\"\n\
         [taps]\nimplements = [\"tap_slot_file_scan\"]\n\
         [slots]\nprovides = [\"file.scan\"]\n[slots.input]\n\"file.scan\" = \"bytes\"\n\
         [capabilities]\nhost_interfaces = [{interfaces}]\n"
    )
}

#[test]
fn a_provider_declaring_db_or_mail_is_refused_at_load() {
    let path = Path::new("scanner.info.toml");
    PluginInfo::parse_str(&manifest("\"logging\""), path).expect("a clean provider loads");
    for forbidden in ["db", "mail"] {
        let e = PluginInfo::parse_str(&manifest(&format!("\"logging\", \"{forbidden}\"")), path)
            .expect_err(forbidden);
        assert!(e.to_string().contains(forbidden), "{e}");
    }
    let bad_input = manifest("\"logging\"").replace("\"bytes\"", "\"everything\"");
    assert!(PluginInfo::parse_str(&bad_input, path).is_err());
}

// ---------------------------------------------------------------------------
// What the scanner sees is what is stored
// ---------------------------------------------------------------------------

/// The CRC 32 of a PNG chunk.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A PNG carrying a `tEXt` chunk, which metadata stripping removes.
fn png_with_text() -> Vec<u8> {
    let plain = png();
    let mut body = b"Comment\0written by a camera".to_vec();
    let mut checked = b"tEXt".to_vec();
    checked.append(&mut body);
    let mut chunk = ((checked.len() - 4) as u32).to_be_bytes().to_vec();
    chunk.extend(&checked);
    chunk.extend(crc32(&checked).to_be_bytes());
    // After the signature (8) and the IHDR chunk (4 + 4 + 13 + 4).
    let at = 8 + 25;
    let mut out = plain[..at].to_vec();
    out.extend(chunk);
    out.extend(&plain[at..]);
    out
}

#[test]
fn the_scanner_is_handed_the_bytes_that_are_stored_not_the_original() {
    use sha2::{Digest, Sha256};
    run_test(async {
        take_turn().await;
        let app = site("plugin:test_file_scan", default_scan()).await;
        set_var(&app.db, BYTES, "verdict", "clean").await;
        let original = png_with_text();
        let name = unique("b321a-stripped", "png");
        forget(&app, &name);
        app.state
            .files()
            .upload(Uuid::nil(), &name, "image/png", &original)
            .await
            .expect("stored");
        let uri: String = sqlx::query_scalar("SELECT uri FROM file_managed WHERE filename = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let stored = app.state.files().storage().read(&uri).await.unwrap();
        assert_ne!(stored, original, "the text chunk was stripped");
        let seen = last_seen(&app.db, BYTES).await.expect("asked");
        assert_eq!(seen["sha256"], hex::encode(Sha256::digest(&stored)));
        assert_ne!(seen["sha256"], hex::encode(Sha256::digest(&original)));
    });
}
