#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B381a: the upload size limits.
//!
//! The rule under test: the limit that applies to an upload is the largest
//! limit among the uploader's roles (or the site wide limit when no role of
//! theirs has one), capped by the limit of the file's type group, capped by
//! the process ceiling (`UPLOAD_MAX_FILE_SIZE`, 10 MiB unless set). A file at
//! the limit is stored; one byte over is a 413 naming the limit.
//!
//! Every upload path is covered: `/file/upload`, the block editor's upload,
//! the plugin API's multipart route (`plugin_api_test.rs`), config import and
//! `trovato import`.
//!
//! The limits are one site wide setting, so the tests here take turns with it
//! (`LIMITS`).
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app, track_test_role};
use serde_json::json;
use trovato_kernel::file::{FileService, UploadRejected};
use trovato_kernel::import::{ImportOptions, import_with};
use trovato_kernel::models::{Role, SiteConfig, User};
use uuid::Uuid;

const KEY: &str = "upload_limits";
const MIB: u64 = 1024 * 1024;

/// Tests take turns with the one site wide setting, in every process on the
/// database.
static LIMITS: common::SiteLock = common::SiteLock::new("upload_limits");

/// Take the turn, and put the setting back as it was when the test ends.
async fn own_the_limits(app: &TestApp) {
    LIMITS.hold().await;
    let previous = SiteConfig::get(&app.db, KEY).await.unwrap();
    let db = app.db.clone();
    defer_cleanup(move || async move {
        match previous {
            Some(v) => SiteConfig::set(&db, KEY, v).await.unwrap(),
            None => {
                SiteConfig::delete(&db, KEY).await.unwrap();
            }
        }
    });
    SiteConfig::delete(&app.db, KEY).await.unwrap();
}

async fn set_limits(app: &TestApp, value: serde_json::Value) {
    SiteConfig::set(&app.db, KEY, value).await.unwrap();
}

/// A user with `roles`, signed in. Returns the id, the cookies and a CSRF token.
async fn user_with_roles(app: &TestApp, roles: &[Uuid]) -> (Uuid, String, String) {
    let name = common::username("b381a");
    app.create_test_user(
        &name,
        "Upload-Limit-Pass-1",
        &format!("{name}@example.test"),
    )
    .await;
    let user = User::find_by_name(&app.db, &name).await.unwrap().unwrap();
    for role in roles {
        Role::assign_to_user(&app.db, user.id, *role).await.unwrap();
    }
    let db = app.db.clone();
    let state = app.state.clone();
    let id = user.id;
    defer_cleanup(move || async move {
        // The bytes of what this user uploaded go with its rows.
        let uris: Vec<String> =
            sqlx::query_scalar("SELECT uri FROM file_managed WHERE owner_id = $1")
                .bind(id)
                .fetch_all(&db)
                .await
                .unwrap_or_default();
        for uri in uris {
            let _ = state.files().storage().delete(&uri).await;
        }
        let _ = sqlx::query("DELETE FROM file_managed WHERE owner_id = $1")
            .bind(id)
            .execute(&db)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    let cookies = app.login(&name, "Upload-Limit-Pass-1").await;
    let token = csrf_token(app, &cookies).await;
    (user.id, cookies, token)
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

async fn role(app: &TestApp, label: &str) -> Role {
    let role = Role::create(&app.db, &common::username(label))
        .await
        .unwrap();
    track_test_role(&app.db, role.id);
    role
}

/// `n` bytes of plain text.
fn text(n: u64) -> Vec<u8> {
    vec![b'a'; n as usize]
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

/// POST a text file to `path`, returning the status and the JSON body.
async fn post_upload(
    app: &TestApp,
    session: &(String, String),
    path: &str,
    filename: &str,
    content_type: &str,
    data: &[u8],
) -> (StatusCode, serde_json::Value) {
    let session = &(session.0.clone(), csrf_token(app, &session.0).await);
    let boundary = "----b381aBoundary";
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
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

fn message(json: &serde_json::Value) -> String {
    json["message"].as_str().unwrap_or_default().to_string()
}

/// At the limit is stored; one byte over is a 413 whose message names `named`.
async fn assert_edge(
    app: &TestApp,
    session: &(String, String),
    path: &str,
    limit: u64,
    named: &str,
) {
    let (status, json) = post_upload(
        app,
        session,
        path,
        "b381a.txt",
        "text/plain",
        &text(limit + 1),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{path}: {json}");
    assert!(
        message(&json).contains(named),
        "{path}: the message names the limit ({named}): {json}"
    );
    let (status, json) =
        post_upload(app, session, path, "b381a.txt", "text/plain", &text(limit)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{path}: a file at the limit: {json}"
    );
}

// ---------------------------------------------------------------------------
// /file/upload
// ---------------------------------------------------------------------------

/// A site that sets nothing: 10 MiB, exactly as before.
#[test]
fn nothing_set_means_ten_mebibytes() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        let (_, cookies, token) = user_with_roles(app, &[]).await;
        let session = (cookies, token);
        assert_edge(app, &session, "/file/upload", 10 * MIB, "max 10 MiB").await;
    });
}

/// The site wide limit applies to a user whose roles set none.
#[test]
fn the_site_wide_limit_applies_on_the_upload_route() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        set_limits(app, json!({ "default": 3000 })).await;
        let (_, cookies, token) = user_with_roles(app, &[]).await;
        assert_edge(
            app,
            &(cookies, token),
            "/file/upload",
            3000,
            "max 3000 bytes",
        )
        .await;
    });
}

/// A role limit raises the limit for a user with that role, and not for
/// anyone else; the largest across a user's roles wins.
#[test]
fn a_role_limit_raises_the_limit_for_its_holders() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        let editor = role(app, "b381a_editor").await;
        let small = role(app, "b381a_small").await;
        set_limits(
            app,
            json!({ "default": 3000, "roles": { editor.machine_name.clone(): 6000, small.machine_name.clone(): 1000 } }),
        )
        .await;

        let (_, cookies, token) = user_with_roles(app, &[editor.id, small.id]).await;
        assert_edge(
            app,
            &(cookies, token),
            "/file/upload",
            6000,
            "max 6000 bytes",
        )
        .await;

        let (_, cookies, token) = user_with_roles(app, &[]).await;
        let session = (cookies, token);
        let (status, json) = post_upload(
            app,
            &session,
            "/file/upload",
            "b381a.txt",
            "text/plain",
            &text(3001),
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{json}");
        assert!(message(&json).contains("max 3000 bytes"), "{json}");
    });
}

/// The type limit caps a role limit.
#[test]
fn the_type_limit_caps_a_role_limit() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        let editor = role(app, "b381a_editor").await;
        set_limits(
            app,
            json!({ "default": 3000, "types": { "text": 4000 }, "roles": { editor.machine_name.clone(): 6000 } }),
        )
        .await;
        let (id, cookies, token) = user_with_roles(app, &[editor.id]).await;
        assert_edge(
            app,
            &(cookies, token),
            "/file/upload",
            4000,
            "max 4000 bytes",
        )
        .await;
        assert_eq!(app.state.files().upload_limit(id, "text/plain").await, 4000);
        assert_eq!(
            app.state.files().upload_limit(id, "application/pdf").await,
            6000,
            "a type with no limit of its own keeps the role's"
        );
    });
}

/// The ceiling caps everything: a role limit and a type limit above it, and
/// the service's own check, however the limits are set.
#[test]
fn the_ceiling_caps_everything() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        let editor = role(app, "b381a_editor").await;
        set_limits(
            app,
            json!({ "default": 9000, "types": { "text": 8000 }, "roles": { editor.machine_name.clone(): 7000 } }),
        )
        .await;
        let (id, _, _) = user_with_roles(app, &[editor.id]).await;
        let files = FileService::new(app.db.clone(), app.state.files().storage().clone())
            .with_upload_ceiling(5000);
        assert_eq!(files.upload_limit(id, "text/plain").await, 5000);
        assert_eq!(files.upload_limit(id, "application/zip").await, 5000);

        let name = format!("b381a-{}.txt", Uuid::now_v7().simple());
        let err = files
            .upload(id, &name, "text/plain", &text(5001))
            .await
            .expect_err("over the ceiling");
        let rejected = err.downcast_ref::<UploadRejected>().expect("a refusal");
        assert!(matches!(rejected, UploadRejected::TooLarge(m) if m.contains("max 5000 bytes")));
        let stored = files
            .upload(id, &name, "text/plain", &text(5000))
            .await
            .expect("at the ceiling");
        let files_for_cleanup = app.state.files().clone();
        defer_cleanup(move || async move {
            let _ = files_for_cleanup.delete(stored.id).await;
        });
    });
}

/// A body past the ceiling plus the multipart overhead is refused without
/// being read in full.
#[test]
fn a_body_over_the_ceiling_is_refused_before_it_is_read() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        let (_, cookies, token) = user_with_roles(app, &[]).await;
        let boundary = "----b381aStream";
        let chunk = 64 * 1024;
        let chunks = 12 * 16; // 12 MiB of file
        let pulled = Arc::new(AtomicUsize::new(0));
        let counter = pulled.clone();
        let head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"b.txt\"\r\n\
             Content-Type: text/plain\r\n\r\n"
        )
        .into_bytes();
        let stream = tokio_stream::iter((0..chunks + 2).map(move |i| {
            counter.fetch_add(1, Ordering::SeqCst);
            let piece = if i == 0 {
                head.clone()
            } else if i == chunks + 1 {
                format!("\r\n--{boundary}--\r\n").into_bytes()
            } else {
                vec![b'a'; chunk]
            };
            Ok::<_, std::io::Error>(axum::body::Bytes::from(piece))
        }));
        let response = app
            .request_with_cookies(
                Request::post("/file/upload")
                    .header(
                        header::CONTENT_TYPE,
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .header("X-CSRF-Token", &token)
                    .body(Body::from_stream(stream))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(
            pulled.load(Ordering::SeqCst) < chunks + 2,
            "the body was not read to its end ({} of {} pieces)",
            pulled.load(Ordering::SeqCst),
            chunks + 2
        );
    });
}

/// The anonymous user's roles apply to anonymous uploads.
#[test]
fn the_anonymous_role_applies_to_the_anonymous_user() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        set_limits(
            app,
            json!({ "default": 3000, "roles": { "anonymous": 1500 } }),
        )
        .await;
        let files = app.state.files();
        // What an anonymous upload records as its owner: the anonymous
        // context's own id (the marker row), and an id naming no account.
        for owner in [
            trovato_kernel::tap::UserContext::anonymous().id,
            uuid::Uuid::now_v7(),
        ] {
            assert_eq!(files.upload_limit(owner, "text/plain").await, 1500);
        }
        let (id, _, _) = user_with_roles(app, &[]).await;
        assert_eq!(files.upload_limit(id, "text/plain").await, 3000);
    });
}

// ---------------------------------------------------------------------------
// The block editor's upload
// ---------------------------------------------------------------------------

#[test]
fn the_block_editor_upload_enforces_the_limit() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        app.ensure_plugin_enabled("trovato_block_editor").await;
        let editor = role(app, "b381a_editor").await;
        set_limits(
            app,
            json!({ "default": 3000, "roles": { editor.machine_name.clone(): 5000 } }),
        )
        .await;
        let (id, cookies, token) = user_with_roles(app, &[editor.id]).await;
        // An image is the only thing this route takes: a real PNG, padded to
        // the exact size with a text chunk (a valid, ignorable chunk, so the
        // file stays well formed at any size).
        let png = |n: usize| {
            fn crc32(bytes: &[u8]) -> u32 {
                let mut crc = !0u32;
                for byte in bytes {
                    crc ^= u32::from(*byte);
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
            let img = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([x as u8, y as u8, 1]));
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            let mut bytes = out.into_inner();
            let iend = bytes.split_off(bytes.len() - 12);
            let data_len = n - bytes.len() - iend.len() - 12;
            let mut chunk = b"tEXt".to_vec();
            chunk.extend_from_slice(b"k\0");
            chunk.resize(4 + data_len, b'a');
            bytes.extend_from_slice(&(data_len as u32).to_be_bytes());
            bytes.extend_from_slice(&chunk);
            bytes.extend_from_slice(&crc32(&chunk).to_be_bytes());
            bytes.extend_from_slice(&iend);
            assert_eq!(bytes.len(), n);
            bytes
        };
        let session = (cookies, token);
        let (status, json) = post_upload(
            app,
            &session,
            "/api/v1/block-editor/upload",
            "b.png",
            "image/png",
            &png(5001),
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{json}");
        assert!(message(&json).contains("max 5000 bytes"), "{json}");
        let (status, json) = post_upload(
            app,
            &session,
            "/api/v1/block-editor/upload",
            "b.png",
            "image/png",
            &png(5000),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "a file at the limit is stored: {json}"
        );
        assert_eq!(json["success"], 1, "{json}");
        assert_eq!(app.state.files().upload_limit(id, "image/png").await, 5000);
    });
}

// ---------------------------------------------------------------------------
// trovato import
// ---------------------------------------------------------------------------

async fn place_file(app: &TestApp, rel: &str, data: &[u8]) {
    let root = app
        .state
        .files()
        .local_dir()
        .expect("a local files directory");
    let full = root.join(rel);
    let dir = full.parent().unwrap().to_path_buf();
    tokio::fs::create_dir_all(&dir).await.unwrap();
    tokio::fs::write(&full, data).await.unwrap();
    defer_cleanup(move || async move {
        let _ = tokio::fs::remove_dir_all(&dir).await;
    });
}

fn file_line(id: Uuid, owner: Uuid, path: &str, name: &str) -> String {
    format!(
        "{}\n",
        json!({
            "type": "file", "id": id, "owner_id": owner, "path": path,
            "filename": name, "mime_type": "text/plain", "created": 1_388_534_400,
        })
    )
}

/// An over limit file record is refused with its own message and the rest of
/// the file is imported; `skip_upload_limits` lets it through with a warning.
#[test]
fn import_refuses_an_over_limit_file_per_record_and_continues() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        set_limits(app, json!({ "default": 100 })).await;
        let (owner, _, _) = user_with_roles(app, &[]).await;

        let dir = format!("b381a_import_{}", Uuid::now_v7().simple());
        let (big_id, small_id) = (Uuid::now_v7(), Uuid::now_v7());
        place_file(app, &format!("{dir}/big.txt"), &text(101)).await;
        place_file(app, &format!("{dir}/small.txt"), &text(100)).await;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM file_managed WHERE id = ANY($1)")
                .bind(vec![big_id, small_id])
                .execute(&db)
                .await;
        });
        let lines = format!(
            "{}{}",
            file_line(big_id, owner, &format!("{dir}/big.txt"), "big.txt"),
            file_line(small_id, owner, &format!("{dir}/small.txt"), "small.txt")
        );

        let report = import_with(
            &app.state,
            lines.as_bytes(),
            false,
            ImportOptions::default(),
        )
        .await
        .expect("a refused record does not fail the import");
        assert_eq!(report.refused.len(), 1, "{report:?}");
        assert_eq!(report.refused[0].line, 1);
        assert!(
            report.refused[0].message.contains("max 100 bytes"),
            "{report:?}"
        );
        assert_eq!(
            report.of("file").created,
            1,
            "the rest continues: {report:?}"
        );
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM file_managed WHERE id = ANY($1)")
            .bind(vec![big_id, small_id])
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(rows, 1);

        let report = import_with(
            &app.state,
            lines.as_bytes(),
            false,
            ImportOptions {
                skip_upload_limits: true,
            },
        )
        .await
        .unwrap();
        assert!(report.refused.is_empty(), "{report:?}");
        assert_eq!(report.warnings.len(), 1, "{report:?}");
        assert!(report.warnings[0].contains("big.txt"), "{report:?}");
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM file_managed WHERE id = ANY($1)")
            .bind(vec![big_id, small_id])
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(rows, 2);
    });
}

/// A refused file record wrote nothing, so a later delete of the same file in
/// the same import still goes through.
#[test]
fn a_refused_file_record_does_not_block_its_later_deletion() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        set_limits(app, json!({ "default": 100 })).await;
        let (owner, _, _) = user_with_roles(app, &[]).await;
        let dir = format!("b381a_import_{}", Uuid::now_v7().simple());
        let id = Uuid::now_v7();
        place_file(app, &format!("{dir}/big.txt"), &text(101)).await;
        let lines = format!(
            "{}{}\n",
            file_line(id, owner, &format!("{dir}/big.txt"), "big.txt"),
            json!({ "type": "delete", "kind": "file", "id": id })
        );
        let report = import_with(
            &app.state,
            lines.as_bytes(),
            false,
            ImportOptions::default(),
        )
        .await
        .expect("the delete is not refused for the earlier refusal");
        assert_eq!(report.refused.len(), 1, "{report:?}");
    });
}

/// The size a form shows is one a file can reach: with every type group capped
/// below a role's limit, it is the largest of those caps.
#[test]
fn the_shown_limit_is_reachable_by_some_allowed_type() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        let editor = role(app, "b381a_editor").await;
        set_limits(
            app,
            json!({
                "roles": { editor.machine_name.clone(): 9000 },
                "types": { "image": 1000, "document": 2000, "archive": 1000, "text": 1500 },
            }),
        )
        .await;
        let (id, _, _) = user_with_roles(app, &[editor.id]).await;
        let summary = app.state.files().upload_limit_summary(id).await.unwrap();
        assert_eq!(summary.max, 2000);
        assert_eq!(summary.by_mime.get("image/png"), Some(&1000));
        assert!(!summary.by_mime.contains_key("application/pdf"));
    });
}

// ---------------------------------------------------------------------------
// The admin page
// ---------------------------------------------------------------------------

async fn get_page(app: &TestApp, cookies: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get("/admin/config/media")
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn post_page(app: &TestApp, cookies: &str, html: &str, extra: &str) -> StatusCode {
    let fields = common::form_fields(html, "media_settings_form");
    app.request_with_cookies(
        Request::post("/admin/config/media")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!(
                "{fields}&file_metadata_policy=strip{extra}"
            )))
            .unwrap(),
        cookies,
    )
    .await
    .status()
}

/// The page shows the ceiling and its variable, saves human sizes, shows them
/// again, and refuses a value above the ceiling or one that is not a size.
#[test]
fn the_admin_page_saves_and_validates_the_limits() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        let editor = role(app, "b381a_editor").await;
        let name = common::username("b381a_admin");
        let cookies = app
            .create_and_login_admin(&name, "Media-Page-Pass-1", &format!("{name}@example.test"))
            .await;

        let html = get_page(app, &cookies).await;
        assert!(html.contains("Upload size limits"), "the section");
        assert!(html.contains("UPLOAD_MAX_FILE_SIZE"), "names the variable");
        assert!(html.contains("10 MiB"), "shows the ceiling");
        assert!(
            html.contains(&format!("upload_limit_role_{}", editor.id)),
            "a field per role"
        );

        let extra = format!(
            "&upload_limit_default=8+MiB&upload_limit_type_image=5+MiB&upload_limit_role_{}=9+MiB",
            editor.id
        );
        assert!(
            post_page(app, &cookies, &html, &extra)
                .await
                .is_redirection()
        );
        let saved = SiteConfig::get(&app.db, KEY).await.unwrap().unwrap();
        assert_eq!(saved["default"], json!(8 * MIB));
        assert_eq!(saved["types"]["image"], json!(5 * MIB));
        assert_eq!(saved["roles"][&editor.machine_name], json!(9 * MIB));
        let html = get_page(app, &cookies).await;
        assert!(html.contains("8 MiB") && html.contains("5 MiB") && html.contains("9 MiB"));

        // Above the ceiling, and not a size: refused, nothing saved.
        for bad in ["11+MiB", "lots", "-1"] {
            let html = get_page(app, &cookies).await;
            let status = post_page(
                app,
                &cookies,
                &html,
                &format!("&upload_limit_default={bad}"),
            )
            .await;
            assert!(
                !status.is_redirection(),
                "{bad} shows the form again: {status}"
            );
            let kept = SiteConfig::get(&app.db, KEY).await.unwrap().unwrap();
            assert_eq!(kept["default"], json!(8 * MIB), "{bad} saved nothing");
        }

        // Empty means no lower limit.
        let html = get_page(app, &cookies).await;
        assert!(
            post_page(app, &cookies, &html, "&upload_limit_default=")
                .await
                .is_redirection()
        );
        let saved = SiteConfig::get(&app.db, KEY).await.unwrap().unwrap();
        assert!(saved["default"].is_null());
    });
}

// ---------------------------------------------------------------------------
// The forms show the limit that is enforced
// ---------------------------------------------------------------------------

/// What the server tells a form (`/file/upload-limit`) is the boundary the
/// upload route enforces: one byte over is refused, the number itself stored.
#[test]
fn the_limit_the_server_reports_to_a_form_is_the_one_enforced() {
    run_test(async {
        let app = shared_app().await;
        own_the_limits(app).await;
        let editor = role(app, "b381a_editor").await;
        set_limits(
            app,
            json!({ "default": 3 * MIB, "roles": { editor.machine_name.clone(): 25 * MIB } }),
        )
        .await;
        for (roles, expect) in [(vec![editor.id], "25 MiB"), (vec![], "3 MiB")] {
            let (_, cookies, token) = user_with_roles(app, &roles).await;
            let response = app
                .request_with_cookies(
                    Request::get("/file/upload-limit")
                        .body(Body::empty())
                        .unwrap(),
                    &cookies,
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            // The ceiling here is the default 10 MiB, so 25 MiB is capped.
            let shown = json["max_size"].as_u64().unwrap();
            assert_eq!(
                shown,
                if expect == "25 MiB" {
                    10 * MIB
                } else {
                    3 * MIB
                },
                "{json}"
            );
            let text = json["max_size_text"].as_str().unwrap().to_string();
            assert!(text.contains("MiB"));
            let session = (cookies, token);
            assert_edge(app, &session, "/file/upload", shown, &format!("max {text}")).await;
        }
    });
}
