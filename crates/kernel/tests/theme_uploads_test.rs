#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Themes part (j): a site's logo, dark mode logo, header image and favicon
//! (`docs/design/themes.md`, "Uploaded images (part (j))"), each a media item
//! of that site named by its theme settings.
//!
//! What is checked: which media items a settings write takes and refuses, on
//! every write path; what the themes on `main` print for them; who is served
//! their files; what a stored id that stopped validating reads as; and the
//! upload form on `/admin/appearance`.
//!
//! Renders with the themes in `themes/`: stock, and Bolina, which offers the
//! `photo` header style a header image needs.
//!
//! Requires Postgres + Redis and the built plugins (`trovato_media`). Builds
//! its own app in `host` resolution mode.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::{Value, json};
use trovato_kernel::config_storage::ConfigEntity;
use trovato_kernel::content::FileAccess;
use trovato_kernel::file::{ByteRange, FileStorage, FileStream};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::models::{CreateItem, SiteConfig, UpdateItem};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{Scope, scope};
use trovato_kernel::theme::choice::{self, WriteError, Writer};
use trovato_kernel::theme::registry;
use trovato_kernel::theme::uploads::{self, Change, Saving, Slot};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.theme-uploads-test.invalid";
const BASE_DOMAIN: &str = "theme-uploads-test.invalid";
const DOMAIN_CHECK_SECRET: &str = "theme-uploads-test-domain-check-secret-0123456789";
const PASSWORD: &str = "test-password-123";
const GALLERY: &str = "/admin/appearance";
const IMAGES: &str = "/admin/appearance/images";
const IMAGES_FORM: &str = "theme_images_form";
const KB: usize = 1024;
/// Another host the file store says its files are at, as an S3 bucket behind
/// a CDN is: no theme image is linked there.
const STORE_URL: &str = "https://store.theme-uploads-test.invalid/files";

/// How many tests run at once, as many as CI has threads: each takes several of
/// the app's few database connections.
static SEATS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let root = common::project_root();
                common::plugin_turns::in_plugin_status_turns(
                    &["trovato_image_styles"],
                    common::boot_with_plugins_enabled(&["trovato_image_styles"], |config| {
                        config.files_url = STORE_URL.to_string();
                        config.templates_dirs = vec![root.join("templates")];
                        config.themes_dirs = vec![root.join("themes")];
                        config.runtime.tenant_resolution = TenantResolution::Host;
                        config.runtime.network_host = Some(NETWORK_HOST.to_string());
                        config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                        config.runtime.domain_check_secret = Some(DOMAIN_CHECK_SECRET.to_string());
                    }),
                )
                .await
            })
        })
        .join()
        .expect("theme uploads test app init thread panicked")
    })
}

/// Keep the network's theme keys as they are until the test ends, then turn the
/// Media plugin on and read the types and the theme map again: another process
/// may have changed either.
///
/// Every test here writes only its own site's keys, so they share the lock the
/// tests that write the network's take whole, and run beside each other.
async fn take_turn(app: &'static TestApp) {
    common::hold_until_cleanup(SEATS.acquire().await.expect("a seat"));
    let mut conn = app.db.acquire().await.expect("a connection").detach();
    sqlx::query("SELECT pg_advisory_lock_shared(hashtextextended($1, 0))")
        .bind("theme_test:site_config_theme_keys")
        .execute(&mut conn)
        .await
        .expect("share the theme keys' lock");
    // Closing the session releases it.
    defer_cleanup(move || async move {
        let _ = sqlx::Connection::close(conn).await;
    });
    common::ensure_plugin_tables(app, "trovato_media");
    app.ensure_plugin_enabled("trovato_media").await;
    app.state
        .content_types()
        .reload_from_db()
        .await
        .expect("reload the types");
    registry::load_active(&app.db, app.state.theme()).await;
}

/// A site, its host, and its owner signed in there.
struct Site {
    host: String,
    tenant: Uuid,
    owner: Uuid,
    cookies: String,
}

fn at(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: false,
    }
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

/// Remove what `tenant` holds, files with their stored bytes included.
async fn remove_site(app: &'static TestApp, tenant: Uuid) {
    let db = &app.db;
    let files: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM file_managed WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_all(db)
        .await
        .unwrap_or_default();
    for sql in [
        "UPDATE item SET current_revision_id = NULL WHERE tenant_id = $1",
        "DELETE FROM item_revision WHERE tenant_id = $1",
        "DELETE FROM item WHERE tenant_id = $1",
    ] {
        let _ = sqlx::query(sql).bind(tenant).execute(db).await;
    }
    for id in files {
        let _ = scope(at(tenant), app.state.files().delete(id)).await;
    }
    for sql in [
        "DELETE FROM file_managed WHERE tenant_id = $1",
        "DELETE FROM site_config WHERE tenant_id = $1",
        // A theme such as Manuale gives the site tiles of its own.
        common::tiles::REMOVE_OF_SITE,
        "DELETE FROM tenant WHERE id = $1",
        "DELETE FROM users WHERE tenant_id = $1",
    ] {
        let _ = sqlx::query(sql).bind(tenant).execute(db).await;
    }
    trovato_kernel::cache::generation::bump(
        trovato_kernel::cache::generation::CacheKind::TenantDomains,
    );
}

/// A site through the production service with its owner signed in; both, and
/// everything made on the site, go when the test ends.
async fn site(app: &'static TestApp, label: &str) -> Site {
    let suffix = &Uuid::now_v7().simple().to_string()[16..];
    let machine = format!("{label}-{suffix}");
    let owner = format!("bg27j-{label}-{suffix}");
    app.create_test_user(&owner, PASSWORD, &format!("{owner}@example.com"))
        .await;
    let owner_id = common::user_id_of(app, &owner).await;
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
        remove_site(app, tenant).await;
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&name)
            .execute(&db)
            .await;
    });
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(tenant) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let cookies = sign_in(app, &host, &owner).await;
    Site {
        host,
        tenant,
        owner: owner_id,
        cookies,
    }
}

// =============================================================================
// Files and media items
// =============================================================================

fn encode(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
    let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(width, height));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn png(width: u32, height: u32) -> Vec<u8> {
    encode(width, height, image::ImageFormat::Png)
}

/// The checksum of a PNG chunk's kind and body.
fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |c, _| {
            if c & 1 == 1 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            }
        })
    })
}

/// A PNG that is `bytes` long: a private chunk of zeros, which every reader
/// skips, stands before its last one.
fn padded_png(width: u32, height: u32, bytes: usize) -> Vec<u8> {
    let mut data = png(width, height);
    // A chunk is its length, kind, body and checksum; IEND is the last 12 bytes.
    let body = bytes
        .checked_sub(data.len() + 12)
        .expect("the PNG is larger than asked for");
    let mut chunk = b"zzZz".to_vec();
    chunk.resize(4 + body, 0);
    let crc = crc32(&chunk);
    let tail = data.split_off(data.len() - 12);
    data.extend(u32::try_from(body).unwrap().to_be_bytes());
    data.extend(chunk);
    data.extend(crc.to_be_bytes());
    data.extend(tail);
    assert_eq!(data.len(), bytes);
    data
}

async fn upload(app: &TestApp, s: &Site, owner: Uuid, name: &str, data: &[u8]) -> (Uuid, String) {
    let mime = if name.ends_with(".jpg") {
        "image/jpeg"
    } else {
        "image/png"
    };
    let up = scope(
        at(s.tenant),
        app.state.files().upload(owner, name, mime, data),
    )
    .await
    .expect("upload the file");
    (
        up.id,
        format!("/files/{}", up.uri.trim_start_matches("local://")),
    )
}

/// A media item and the address of its file.
struct Media {
    id: Uuid,
    file: Uuid,
    url: String,
}

/// An unpublished `image` media item of `s`, authored by `author`, on a file
/// `author` uploaded, through `ItemService` as an administrator saves one.
async fn media_by(
    app: &TestApp,
    s: &Site,
    author: Uuid,
    name: &str,
    data: &[u8],
    alt: Option<&str>,
) -> Media {
    let (file, url) = upload(app, s, author, name, data).await;
    let mut fields = json!({ "file": file.to_string() });
    if let Some(alt) = alt {
        fields["alt"] = json!(alt);
    }
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    let item = scope(
        at(s.tenant),
        app.state.items().create(
            CreateItem {
                item_type: "image".to_string(),
                title: name.to_string(),
                author_id: author,
                status: Some(0),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: None,
                language: None,
                log: None,
            },
            &admin,
        ),
    )
    .await
    .expect("create the media item");
    Media {
        id: item.id,
        file,
        url,
    }
}

async fn media(app: &TestApp, s: &Site, name: &str, data: &[u8], alt: Option<&str>) -> Media {
    media_by(app, s, s.owner, name, data, alt).await
}

/// One settings write by the site's owner, naming who writes.
async fn save(app: &TestApp, s: &Site, theme: &str, values: Value) -> Result<Value, WriteError> {
    choice::write_by(
        &app.db,
        app.state.theme(),
        s.tenant,
        Writer::SiteRole,
        Some(s.owner),
        &format!("theme_settings.{theme}"),
        values,
    )
    .await
}

async fn wear(app: &TestApp, s: &Site, theme: &str) {
    choice::write(
        &app.db,
        app.state.theme(),
        s.tenant,
        Writer::SiteRole,
        "theme_default",
        json!(theme),
    )
    .await
    .expect("choose the theme");
}

/// Assert `result` is a refusal of the value whose words include `words`.
fn refused(result: Result<Value, WriteError>, words: &str) {
    match result {
        Err(WriteError::Refused(message)) => assert!(
            message.to_lowercase().contains(words),
            "the refusal should say {words:?}: {message}"
        ),
        other => panic!("expected a refusal saying {words:?}, got {other:?}"),
    }
}

async fn stored(app: &TestApp, s: &Site, theme: &str) -> Value {
    SiteConfig::get_own_for_tenant(&app.db, &format!("theme_settings.{theme}"), s.tenant)
        .await
        .unwrap()
        .map_or(Value::Null, |v| v["values"].clone())
}

/// Every slot, and a PNG inside its caps.
fn slots() -> [(&'static str, Vec<u8>); 4] {
    [
        ("logo", padded_png(2000, 1000, 512 * KB)),
        ("logo_dark", padded_png(2000, 1000, 512 * KB)),
        ("header_image", padded_png(4000, 2000, 4 * KB * KB)),
        ("favicon", padded_png(512, 512, 256 * KB)),
    ]
}

// =============================================================================
// Requests
// =============================================================================

async fn fetch(
    app: &TestApp,
    host: &str,
    cookies: &str,
    path: &str,
) -> (StatusCode, HeaderMap, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header(header::HOST, host)
                .header("accept", "text/html")
                .header("x-forwarded-for", common::test_ip_for(host))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), 16 * KB * KB)
        .await
        .unwrap();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
    )
}

/// The front page of `s` as an anonymous visitor sees it.
async fn front(app: &TestApp, s: &Site) -> String {
    let (status, _, html) = fetch(app, &s.host, "", "/").await;
    assert_eq!(status, StatusCode::OK, "{html}");
    html
}

async fn status_of(app: &TestApp, host: &str, path: &str) -> StatusCode {
    fetch(app, host, "", path).await.0
}

fn cache_control(headers: &HeaderMap) -> &str {
    headers
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

/// The `<img>` tags on `html` whose `src` is `src`.
fn images<'a>(html: &'a str, src: &str) -> Vec<&'a str> {
    html.split("<img")
        .skip(1)
        .map(|rest| &rest[..rest.find('>').unwrap()])
        .filter(|tag| tag.contains(&format!("src=\"{src}\"")))
        .collect()
}

/// Read the front page until `done` holds of it: a change to a media item
/// reaches the theme map through its cache generation, not in the write.
async fn front_until(app: &TestApp, s: &Site, what: &str, done: impl Fn(&str) -> bool) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let html = front(app, s).await;
        if done(&html) {
            return html;
        }
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// One part of a multipart form: its name, a file name for a file, its bytes.
type Part<'a> = (&'a str, Option<&'a str>, Vec<u8>);

fn text<'a>(name: &'a str, value: &str) -> Part<'a> {
    (name, None, value.as_bytes().to_vec())
}

fn file<'a>(name: &'a str, filename: &'a str, data: Vec<u8>) -> Part<'a> {
    (name, Some(filename), data)
}

/// Open the gallery as the owner and post the images form with `parts`.
async fn post_images(
    app: &TestApp,
    s: &Site,
    parts: Vec<Part<'_>>,
) -> (StatusCode, Option<String>, String) {
    post_images_from(app, s, GALLERY, parts).await
}

/// Open `page` as the owner and post its images form with `parts`.
async fn post_images_from(
    app: &TestApp,
    s: &Site,
    page: &str,
    parts: Vec<Part<'_>>,
) -> (StatusCode, Option<String>, String) {
    let (status, _, page) = fetch(app, &s.host, &s.cookies, page).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let form = common::form_in(&page, IMAGES_FORM).expect("the images form is on the page");
    let mut all = Vec::new();
    for name in ["_token", "_form_build_id", "theme"] {
        let value = common::input_value_in(form, name).unwrap_or_else(|| panic!("no {name}"));
        all.push((name, None, value.into_bytes()));
    }
    if let Some(screen) = common::input_value_in(form, "screen") {
        all.push(("screen", None, screen.into_bytes()));
    }
    all.extend(parts);
    let boundary = "bg27jboundary7MA4YWxkTrZu0gW";
    let mut body: Vec<u8> = Vec::new();
    for (name, filename, data) in all {
        let named = filename.map_or(String::new(), |f| format!("; filename=\"{f}\""));
        let mime = match filename {
            Some(f) if f.ends_with(".svg") => "Content-Type: image/svg+xml\r\n",
            Some(f) if f.ends_with(".jpg") => "Content-Type: image/jpeg\r\n",
            Some(_) => "Content-Type: image/png\r\n",
            None => "",
        };
        body.extend(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"{named}\r\n{mime}\r\n"
            )
            .into_bytes(),
        );
        body.extend(data);
        body.extend(b"\r\n");
    }
    body.extend(format!("--{boundary}--\r\n").into_bytes());
    let response = app
        .request_with_cookies(
            Request::post(IMAGES)
                .header(header::HOST, &s.host)
                .header("accept", "text/html")
                .header("x-forwarded-for", common::test_ip_for(&s.host))
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
            &s.cookies,
        )
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(response.into_body(), 16 * KB * KB)
        .await
        .unwrap();
    (
        status,
        location,
        String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
    )
}

/// The media item `slot` names in the stored settings of `theme`.
async fn slot_id(app: &TestApp, s: &Site, theme: &str, slot: &str) -> Option<Uuid> {
    stored(app, s, theme).await[slot]
        .as_str()
        .and_then(|v| v.parse().ok())
}

async fn count(app: &TestApp, sql: &'static str, tenant: Uuid) -> i64 {
    sqlx::query_scalar(sql)
        .bind(tenant)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

const FILES_OF: &str = "SELECT count(*) FROM file_managed WHERE tenant_id = $1";
const MEDIA_OF: &str = "SELECT count(*) FROM item WHERE tenant_id = $1 AND kind = 5";

// =============================================================================
// Write
// =============================================================================

#[test]
fn each_slot_takes_an_image_of_the_site_at_the_edge_of_its_caps() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "caps").await;
        let mut values = json!({});
        for (slot, data) in slots() {
            let m = media(app, &s, &format!("{slot}.png"), &data, Some("Our mark")).await;
            values[slot] = json!(m.id);
            save(app, &s, "bolina", values.clone())
                .await
                .unwrap_or_else(|e| panic!("{slot} inside its caps: {e}"));
        }
        let kept = stored(app, &s, "bolina").await;
        for (slot, _) in slots() {
            assert_eq!(kept[slot], values[slot], "{slot} is stored");
        }
        // The smallest favicon.
        let m = media(app, &s, "tiny.png", &png(32, 32), None).await;
        save(app, &s, "bolina", json!({ "favicon": m.id }))
            .await
            .expect("a favicon needs no alt text and may be 32 pixels");
        // A photograph, for the slots that are not PNG only.
        let photo = encode(300, 100, image::ImageFormat::Jpeg);
        let m = media(app, &s, "photo.jpg", &photo, Some("The bay")).await;
        save(
            app,
            &s,
            "bolina",
            json!({ "logo": m.id, "header_image": m.id }),
        )
        .await
        .expect("a JPEG logo and header image");
    });
}

#[test]
fn an_oversized_over_pixel_or_wrong_kind_of_image_is_refused() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "over").await;
        let jpeg = encode(64, 64, image::ImageFormat::Jpeg);
        for (slot, name, data, words) in [
            ("logo", "l.png", padded_png(20, 10, 512 * KB + 1), "512 kb"),
            ("logo", "l.png", png(2001, 10), "2000"),
            ("logo", "l.png", png(10, 1001), "1000"),
            (
                "logo_dark",
                "d.png",
                padded_png(20, 10, 512 * KB + 1),
                "512 kb",
            ),
            ("logo_dark", "d.png", png(2001, 10), "2000"),
            (
                "header_image",
                "h.png",
                padded_png(20, 10, 4 * KB * KB + 1),
                "4 mb",
            ),
            ("header_image", "h.png", png(4001, 10), "4000"),
            ("header_image", "h.png", png(10, 2001), "2000"),
            (
                "favicon",
                "f.png",
                padded_png(64, 64, 256 * KB + 1),
                "256 kb",
            ),
            ("favicon", "f.png", png(64, 48), "square"),
            ("favicon", "f.png", png(31, 31), "32"),
            ("favicon", "f.png", png(513, 513), "512"),
            ("favicon", "f.jpg", jpeg, "png"),
        ] {
            let m = media(app, &s, name, &data, Some("Our mark")).await;
            refused(save(app, &s, "bolina", json!({ slot: m.id })).await, words);
        }
        // An SVG cannot be uploaded at all; one a row says it is anyway is
        // refused here too.
        let m = media(app, &s, "vector.png", &png(20, 10), Some("Our mark")).await;
        sqlx::query("UPDATE file_managed SET filemime = 'image/svg+xml' WHERE id = $1")
            .bind(m.file)
            .execute(&app.db)
            .await
            .unwrap();
        for slot in ["logo", "logo_dark", "header_image", "favicon"] {
            refused(save(app, &s, "bolina", json!({ slot: m.id })).await, "png");
        }
        assert_eq!(stored(app, &s, "bolina").await, Value::Null);
    });
}

#[test]
fn a_deleted_foreign_or_unknown_media_item_is_refused() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (a, b) = (site(app, "own").await, site(app, "other").await);
        let theirs = media(app, &b, "b.png", &png(64, 64), Some("Site B")).await;
        save(app, &b, "bolina", json!({ "logo": theirs.id }))
            .await
            .expect("site B's own media item");

        // Site B's id on site A: guessed, and replayed from B's own settings.
        for slot in ["logo", "logo_dark", "header_image", "favicon"] {
            refused(
                save(app, &a, "bolina", json!({ slot: theirs.id })).await,
                "media",
            );
        }
        let replay = stored(app, &b, "bolina").await;
        refused(save(app, &a, "bolina", replay).await, "media");
        // A network administrator writing for site A is refused the same.
        refused(
            choice::write_by(
                &app.db,
                app.state.theme(),
                a.tenant,
                Writer::NetworkAdmin,
                None,
                "theme_settings.bolina",
                json!({ "logo": theirs.id }),
            )
            .await,
            "media",
        );
        // Its file's id is not a media item's.
        refused(
            save(app, &b, "bolina", json!({ "logo": theirs.file })).await,
            "media",
        );
        refused(
            save(app, &a, "bolina", json!({ "logo": Uuid::now_v7() })).await,
            "media",
        );
        refused(
            save(app, &a, "bolina", json!({ "logo": "../etc/passwd" })).await,
            "media",
        );

        let gone = media(app, &a, "a.png", &png(64, 64), Some("Site A")).await;
        let admin = UserContext::administrator(Uuid::nil(), vec![]);
        assert!(
            scope(at(a.tenant), app.state.items().delete(gone.id, &admin))
                .await
                .unwrap()
        );
        refused(
            save(app, &a, "bolina", json!({ "logo": gone.id })).await,
            "media",
        );
        assert_eq!(stored(app, &a, "bolina").await, Value::Null);
    });
}

#[test]
fn another_users_media_item_is_refused_to_all_but_an_administrator() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "author").await;
        let name = common::username("bg27j_author");
        app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
            .await;
        app.put_account_on_host(&name, &s.host).await;
        let author = common::user_id_of(app, &name).await;
        let theirs = media_by(app, &s, author, "t.png", &png(64, 64), Some("Draft")).await;
        refused(
            save(app, &s, "bolina", json!({ "logo": theirs.id })).await,
            "someone else",
        );
        // A write that does not say who makes it is not trusted either.
        refused(
            choice::write(
                &app.db,
                app.state.theme(),
                s.tenant,
                Writer::SiteRole,
                "theme_settings.bolina",
                json!({ "logo": theirs.id }),
            )
            .await,
            "someone else",
        );
        choice::write_by(
            &app.db,
            app.state.theme(),
            s.tenant,
            Writer::NetworkAdmin,
            None,
            "theme_settings.bolina",
            json!({ "logo": theirs.id }),
        )
        .await
        .expect("a network administrator may name any media item of the site");
        // Once it is the site's logo, the owner's next save keeps it.
        save(
            app,
            &s,
            "bolina",
            json!({ "logo": theirs.id, "density": "airy" }),
        )
        .await
        .expect("a save that leaves the logo as it was");
    });
}

#[test]
fn a_logo_needs_alt_text_and_a_header_image_alt_text_or_the_decorative_box() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "alt").await;
        for blank in [None, Some("   ")] {
            let m = media(app, &s, "n.png", &png(600, 200), blank).await;
            for slot in ["logo", "logo_dark", "header_image"] {
                refused(
                    save(app, &s, "bolina", json!({ slot: m.id })).await,
                    "alternative text",
                );
            }
            // Decorative is the header image's alone.
            refused(
                save(
                    app,
                    &s,
                    "bolina",
                    json!({ "logo": m.id, "header_image_decorative": true }),
                )
                .await,
                "alternative text",
            );
        }
        let m = media(app, &s, "h.png", &png(600, 200), None).await;
        wear(app, &s, "bolina").await;
        save(
            app,
            &s,
            "bolina",
            json!({ "header_style": "photo", "header_image": m.id, "header_image_decorative": true }),
        )
        .await
        .expect("a decorative header image needs no alt text");
        let html = front(app, &s).await;
        let tags = images(&html, &m.url);
        assert_eq!(tags.len(), 1, "{html}");
        assert!(tags[0].contains("alt=\"\""), "{}", tags[0]);

        // Decorative wins over an alt text the media item does have.
        let m = media(app, &s, "h2.png", &png(600, 200), Some("A bay at dusk")).await;
        save(
            app,
            &s,
            "bolina",
            json!({ "header_style": "photo", "header_image": m.id, "header_image_decorative": true }),
        )
        .await
        .unwrap();
        let html = front(app, &s).await;
        assert!(images(&html, &m.url)[0].contains("alt=\"\""), "{html}");
        assert!(!html.contains("A bay at dusk"));
    });
}

#[test]
fn a_header_image_is_taken_only_by_a_theme_with_a_photo_header() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "slot").await;
        let m = media(app, &s, "h.png", &png(600, 200), Some("The bay")).await;
        for theme in ["stock", "cronaca", "foglio", "rivista", "manuale"] {
            refused(
                save(app, &s, theme, json!({ "header_image": m.id })).await,
                "header image",
            );
            save(app, &s, theme, json!({ "logo": m.id }))
                .await
                .unwrap_or_else(|e| panic!("{theme} takes a logo: {e}"));
        }
        for theme in ["bolina", "pietra", "locanda"] {
            save(app, &s, theme, json!({ "header_image": m.id }))
                .await
                .unwrap_or_else(|e| panic!("{theme} takes a header image: {e}"));
        }
        // No other unknown key slipped in with the five.
        refused(
            save(app, &s, "stock", json!({ "logo_alt": "x" })).await,
            "logo_alt",
        );
    });
}

#[test]
fn a_configuration_import_is_checked_like_any_other_write() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (a, b) = (site(app, "imp-a").await, site(app, "imp-b").await);
        let ours = media(app, &a, "a.png", &png(64, 64), Some("Site A")).await;
        let theirs = media(app, &b, "b.png", &png(64, 64), Some("Site B")).await;
        let variable = |values: Value| ConfigEntity::Variable {
            key: "theme_settings.stock".to_string(),
            value: json!({ "v": 1, "values": values }),
        };
        let refusal = scope(
            at(a.tenant),
            app.config_storage()
                .save(&variable(json!({ "logo": theirs.id }))),
        )
        .await
        .expect_err("another site's media item");
        assert!(format!("{refusal:#}").contains("media"), "{refusal:#}");
        assert_eq!(stored(app, &a, "stock").await, Value::Null);
        scope(
            at(a.tenant),
            app.config_storage()
                .save(&variable(json!({ "logo": ours.id }))),
        )
        .await
        .expect("the site's own media item");
        assert_eq!(
            slot_id(app, &a, "stock", "logo").await,
            Some(ours.id),
            "the import is stored"
        );
        // What a save refuses of these settings, an import refuses.
        let import = |theme: &str, values: Value| {
            let entity = ConfigEntity::Variable {
                key: format!("theme_settings.{theme}"),
                value: json!({ "v": 1, "values": values }),
            };
            scope(at(a.tenant), async move {
                app.config_storage().save(&entity).await
            })
        };
        for (theme, values) in [
            ("stock", json!({ "header_image": ours.id })),
            ("stock", json!({ "header_image_decorative": true })),
            ("cronaca", json!({ "header_image": ours.id })),
            ("bolina", json!({ "header_image_decorative": "yes" })),
            ("bolina", json!({ "logo": 7 })),
        ] {
            assert!(
                import(theme, values.clone()).await.is_err(),
                "{theme}: {values}"
            );
            assert!(
                save(app, &a, theme, values.clone()).await.is_err(),
                "{values}"
            );
        }
        assert_eq!(stored(app, &a, "bolina").await, Value::Null);
        import(
            "bolina",
            json!({ "header_image": ours.id, "header_image_decorative": true }),
        )
        .await
        .expect("a header image in a theme with a photo header");
        // A theme not installed here yet is not known to lack the slot.
        import("not_here_yet", json!({ "header_image": ours.id }))
            .await
            .expect("settings kept for a theme to come");
    });
}

/// A File value may be stored as a list, which every other reader takes.
#[test]
fn a_media_item_whose_file_is_stored_as_a_list_is_usable() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "list").await;
        let m = media(app, &s, "l.png", &png(400, 160), Some("Ours")).await;
        sqlx::query(
            "UPDATE item SET fields = jsonb_set(fields, '{file}', jsonb_build_array(fields->'file')) \
             WHERE id = $1",
        )
        .bind(m.id)
        .execute(&app.db)
        .await
        .unwrap();
        save(app, &s, "stock", json!({ "logo": m.id }))
            .await
            .expect("the same media item");
        assert_eq!(images(&front(app, &s).await, &m.url).len(), 1);
        assert_eq!(status_of(app, &s.host, &m.url).await, StatusCode::OK);
    });
}

#[test]
fn a_customise_save_keeps_the_images() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "keep").await;
        let m = media(app, &s, "l.png", &png(200, 80), Some("Our mark")).await;
        wear(app, &s, "bolina").await;
        save(app, &s, "bolina", json!({ "logo": m.id }))
            .await
            .unwrap();
        for op in ["save", "reset"] {
            let url = "/admin/appearance/customise?theme=bolina&confirm=1";
            let (status, _, page) = fetch(app, &s.host, &s.cookies, url).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            let form = if op == "reset" {
                "customise_reset_form"
            } else {
                "customise_form"
            };
            let body = format!(
                "{}&theme=bolina&scheme=dark&op={op}",
                common::form_fields(&page, form)
            );
            let response = app
                .request_with_cookies(
                    Request::post("/admin/appearance/customise")
                        .header(header::HOST, &s.host)
                        .header("content-type", "application/x-www-form-urlencoded")
                        .body(Body::from(body))
                        .unwrap(),
                    &s.cookies,
                )
                .await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER, "{op}");
            assert_eq!(
                slot_id(app, &s, "bolina", "logo").await,
                Some(m.id),
                "{op} keeps the logo"
            );
        }
    });
}

// =============================================================================
// Render
// =============================================================================

#[test]
fn the_stock_theme_prints_the_logo_the_dark_logo_and_the_favicon() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "stock").await;
        let before = front(app, &s).await;
        assert!(before.contains("/static/brand/favicon-32.png"));

        let light = media(app, &s, "l.png", &png(400, 160), Some("Harbour Books")).await;
        let icon = media(app, &s, "f.png", &png(64, 64), None).await;
        save(
            app,
            &s,
            "stock",
            json!({ "logo": light.id, "favicon": icon.id }),
        )
        .await
        .unwrap();
        let html = front(app, &s).await;
        let tags = images(&html, &light.url);
        assert_eq!(tags.len(), 1, "one light logo: {html}");
        for part in ["width=\"400\"", "height=\"160\"", "alt=\"Harbour Books\""] {
            assert!(tags[0].contains(part), "{part}: {}", tags[0]);
        }
        // With no dark logo, dark mode shows the site's name as text.
        assert!(html.contains("site-logo__text"), "{html}");
        // The favicon replaces the kernel's, in the head.
        let head = &html[..html.find("</head>").unwrap()];
        assert!(
            head.contains(&format!(
                "rel=\"icon\" type=\"image/png\" sizes=\"64x64\" href=\"{}\"",
                icon.url
            )),
            "{head}"
        );
        assert!(!head.contains("/static/brand/favicon"), "{head}");

        let dark = media(
            app,
            &s,
            "d.png",
            &png(400, 160),
            Some("Harbour Books, night"),
        )
        .await;
        save(
            app,
            &s,
            "stock",
            json!({ "logo": light.id, "logo_dark": dark.id }),
        )
        .await
        .unwrap();
        let html = front(app, &s).await;
        assert_eq!(images(&html, &light.url).len(), 1);
        assert_eq!(images(&html, &dark.url).len(), 1);
        assert!(!html.contains("site-logo__text"), "{html}");

        // The box: at most 3rem tall and 16rem wide, the image's own shape.
        let css =
            std::fs::read_to_string(common::project_root().join("static/css/base.css")).unwrap();
        let rule = css
            .split(".site-logo {")
            .nth(1)
            .and_then(|r| r.split('}').next())
            .expect("a .site-logo rule");
        for part in [
            "max-height: 3rem",
            "max-width: 16rem",
            "width: auto",
            "height: auto",
        ] {
            assert!(rule.contains(part), "{part}: {rule}");
        }
    });
}

#[test]
fn every_theme_prints_the_logo_and_the_favicon() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "every").await;
        let logo = media(app, &s, "l.png", &png(400, 160), Some("Harbour Books")).await;
        let icon = media(app, &s, "f.png", &png(64, 64), None).await;
        let themes: Vec<String> = app
            .state
            .theme()
            .themes()
            .into_iter()
            .filter(|t| !t.extra_only)
            .map(|t| t.machine_name)
            .collect();
        assert!(themes.len() >= 8, "{themes:?}");
        for theme in themes {
            wear(app, &s, &theme).await;
            save(
                app,
                &s,
                &theme,
                json!({ "logo": logo.id, "favicon": icon.id }),
            )
            .await
            .unwrap();
            let html = front(app, &s).await;
            assert_eq!(images(&html, &logo.url).len(), 1, "{theme}: {html}");
            assert!(html.contains(&format!("href=\"{}\"", icon.url)), "{theme}");
        }
    });
}

#[test]
fn alt_text_is_escaped_and_is_nowhere_but_in_alt() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "esc").await;
        let hostile = "zq7\"><script>alert(1)</script> & 'mark'";
        let m = media(app, &s, "l.png", &png(400, 160), Some(hostile)).await;
        save(app, &s, "stock", json!({ "logo": m.id }))
            .await
            .unwrap();
        let html = front(app, &s).await;
        assert!(!html.contains("<script>alert(1)"), "{html}");
        assert_eq!(html.matches("zq7").count(), 1, "only once on the page");
        assert!(
            html.contains(
                "alt=\"zq7&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt; &amp; &#x27;mark&#x27;\""
            ),
            "{html}"
        );
    });
}

#[test]
fn the_header_image_prints_beside_the_header_and_hero_tiles_in_the_photo_style() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "head").await;
        let mut markers = Vec::new();
        for region in ["header", "hero"] {
            let marker = format!("{region}tile{}", Uuid::now_v7().simple());
            let tile = scope(
                at(s.tenant),
                Tile::create(
                    &app.db,
                    CreateTile {
                        machine_name: marker.clone(),
                        label: format!("Label {marker}"),
                        region: Some(region.to_string()),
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
            markers.push(marker);
        }
        wear(app, &s, "bolina").await;
        let logo = media(app, &s, "l.png", &png(400, 160), Some("Harbour Books")).await;
        let photo = media(app, &s, "h.png", &png(1200, 400), Some("The bay")).await;
        save(
            app,
            &s,
            "bolina",
            json!({ "header_style": "photo", "logo": logo.id, "header_image": photo.id }),
        )
        .await
        .unwrap();
        let html = front(app, &s).await;
        let header = &html[html.find("<header").unwrap()..html.find("</header>").unwrap()];
        let tags = images(header, &photo.url);
        assert_eq!(tags.len(), 1, "in the page's header: {header}");
        for part in ["width=\"1200\"", "height=\"400\"", "alt=\"The bay\""] {
            assert!(tags[0].contains(part), "{part}: {}", tags[0]);
        }
        assert_eq!(images(header, &logo.url).len(), 1);
        for marker in &markers {
            assert!(
                html.contains(marker.as_str()),
                "the tile {marker} is still there"
            );
        }

        // Another header style: the image is kept, and not printed.
        save(
            app,
            &s,
            "bolina",
            json!({ "header_style": "plain", "header_image": photo.id }),
        )
        .await
        .unwrap();
        let html = front(app, &s).await;
        assert!(images(&html, &photo.url).is_empty());
        assert_eq!(
            slot_id(app, &s, "bolina", "header_image").await,
            Some(photo.id)
        );
    });
}

// =============================================================================
// Serving
// =============================================================================

#[test]
fn a_theme_image_is_served_to_anyone_on_its_own_site_and_to_no_one_elsewhere() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (a, b) = (site(app, "srv-a").await, site(app, "srv-b").await);
        let logo = media(app, &a, "l.png", &png(400, 160), Some("Site A")).await;
        let spare = media(app, &a, "s.png", &png(400, 160), Some("A spare")).await;
        assert_eq!(
            status_of(app, &a.host, &logo.url).await,
            StatusCode::NOT_FOUND
        );

        save(app, &a, "stock", json!({ "logo": logo.id }))
            .await
            .unwrap();
        let (status, headers, _) = fetch(app, &a.host, "", &logo.url).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cache_control(&headers), "private, max-age=300");
        assert_eq!(headers[header::CONTENT_TYPE], "image/png");
        // The same to its signed in owner.
        let (status, headers, _) = fetch(app, &a.host, &a.cookies, &logo.url).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cache_control(&headers), "private, max-age=300");

        for host in [b.host.as_str(), NETWORK_HOST] {
            assert_eq!(
                status_of(app, host, &logo.url).await,
                StatusCode::NOT_FOUND,
                "{host}"
            );
        }
        // Not even site B's owner, signed in there.
        let (status, _, _) = fetch(app, &b.host, &b.cookies, &logo.url).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // A media file no setting names stays private.
        assert_eq!(
            status_of(app, &a.host, &spare.url).await,
            StatusCode::NOT_FOUND
        );

        // A smaller copy goes by the same rule.
        let small = |url: &str| url.replace("/files/", "/files/styles/w400/");
        let (status, headers, _) = fetch(app, &a.host, "", &small(&logo.url)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cache_control(&headers), "private, max-age=300");
        for host in [b.host.as_str(), NETWORK_HOST] {
            let status = status_of(app, host, &small(&logo.url)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{host}");
        }

        // Replaced: the old one stops at once, the new one starts.
        save(app, &a, "stock", json!({ "logo": spare.id }))
            .await
            .unwrap();
        assert_eq!(
            status_of(app, &a.host, &logo.url).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status_of(app, &a.host, &small(&logo.url)).await,
            StatusCode::NOT_FOUND,
            "nor its smaller copy, already made"
        );
        assert_eq!(status_of(app, &a.host, &spare.url).await, StatusCode::OK);
        // Taken off: nothing is served.
        save(app, &a, "stock", json!({})).await.unwrap();
        assert_eq!(
            status_of(app, &a.host, &spare.url).await,
            StatusCode::NOT_FOUND
        );
    });
}

#[test]
fn a_theme_saved_for_later_grants_nothing() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "later").await;
        let now = media(app, &s, "n.png", &png(400, 160), Some("Now")).await;
        let later = media(app, &s, "p.png", &png(400, 160), Some("Later")).await;
        save(app, &s, "stock", json!({ "logo": now.id }))
            .await
            .unwrap();
        save(app, &s, "bolina", json!({ "logo": later.id }))
            .await
            .unwrap();
        assert_eq!(status_of(app, &s.host, &now.url).await, StatusCode::OK);
        assert_eq!(
            status_of(app, &s.host, &later.url).await,
            StatusCode::NOT_FOUND
        );
        wear(app, &s, "bolina").await;
        assert_eq!(
            status_of(app, &s.host, &now.url).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(status_of(app, &s.host, &later.url).await, StatusCode::OK);
    });
}

/// A server whose map is from before the site changed its theme: the rows are
/// written as another server writes them, and this one is not told.
#[test]
fn an_image_of_a_theme_no_longer_worn_stops_before_the_map_is_rebuilt() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "stale").await;
        let logo = media(app, &s, "l.png", &png(400, 160), Some("Ours")).await;
        save(app, &s, "stock", json!({ "logo": logo.id }))
            .await
            .unwrap();
        assert_eq!(status_of(app, &s.host, &logo.url).await, StatusCode::OK);
        sqlx::query(
            "INSERT INTO site_config (tenant_id, key, value) VALUES ($1, 'theme_default', '\"bolina\"') \
             ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(s.tenant)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(
            status_of(app, &s.host, &logo.url).await,
            StatusCode::NOT_FOUND
        );
        // Bolina's settings name it too: it is an image of the theme worn.
        sqlx::query(
            "INSERT INTO site_config (tenant_id, key, value) \
             SELECT tenant_id, 'theme_settings.bolina', value FROM site_config \
             WHERE tenant_id = $1 AND key = 'theme_settings.stock'",
        )
        .bind(s.tenant)
        .execute(&app.db)
        .await
        .unwrap();
        // Another test's save may have rebuilt the map in between.
        registry::load_active(&app.db, app.state.theme()).await;
        assert_eq!(status_of(app, &s.host, &logo.url).await, StatusCode::OK);
    });
}

/// The answer that lets a download start also says how it may be cached, so a
/// logo replaced while it is being sent is not then sent as a public file.
#[test]
fn the_access_decision_says_a_file_is_a_theme_image() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "decide").await;
        let logo = media(app, &s, "l.png", &png(400, 160), Some("Ours")).await;
        let uri = logo.url.replace("/files/", "local://");
        let ask = |viewer: UserContext| {
            let uri = uri.clone();
            scope(at(s.tenant), async move {
                app.state.items().file_access(&uri, &viewer).await.unwrap()
            })
        };
        let admin = || UserContext::administrator(Uuid::nil(), vec![]);
        assert_eq!(ask(UserContext::anonymous()).await, FileAccess::Denied);
        assert!(matches!(
            ask(admin()).await,
            FileAccess::Allowed {
                theme_image: false,
                ..
            }
        ));
        save(app, &s, "stock", json!({ "logo": logo.id }))
            .await
            .unwrap();
        for viewer in [UserContext::anonymous(), admin()] {
            assert!(matches!(
                ask(viewer).await,
                FileAccess::Allowed {
                    theme_image: true,
                    ..
                }
            ));
        }
    });
}

/// A logo's file that waits on a stage is that stage's readers', not everyone's.
#[test]
fn a_theme_image_waiting_on_a_stage_is_not_served_to_everyone() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "staged").await;
        let logo = media(app, &s, "l.png", &png(400, 160), Some("Ours")).await;
        save(app, &s, "stock", json!({ "logo": logo.id }))
            .await
            .unwrap();
        assert_eq!(status_of(app, &s.host, &logo.url).await, StatusCode::OK);
        sqlx::query("UPDATE file_managed SET media_stage_id = $2 WHERE id = $1")
            .bind(logo.file)
            .bind(Uuid::now_v7())
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(
            status_of(app, &s.host, &logo.url).await,
            StatusCode::NOT_FOUND
        );
    });
}

/// Being the site's logo lets anyone fetch the file, and nothing more: it is
/// not a file others may attach to an item, or see in one.
#[test]
fn a_theme_image_is_no_more_attachable_or_visible_in_an_item_than_before() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "attach").await;
        let logo = media(app, &s, "l.png", &png(400, 160), Some("Ours")).await;
        save(app, &s, "stock", json!({ "logo": logo.id }))
            .await
            .unwrap();
        assert_eq!(status_of(app, &s.host, &logo.url).await, StatusCode::OK);
        let shown = scope(
            at(s.tenant),
            app.state.items().servable_files_by_id(
                &[logo.file],
                str::to_string,
                &UserContext::anonymous(),
                None,
            ),
        )
        .await
        .unwrap();
        assert!(shown.is_empty(), "{shown:?}");

        let name = common::username("bg27j_writer");
        app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
            .await;
        app.put_account_on_host(&name, &s.host).await;
        let writer = common::user_id_of(app, &name).await;
        let user = UserContext::authenticated(
            writer,
            vec!["access content".to_string(), "create content".to_string()],
        );
        let refusal = scope(
            at(s.tenant),
            app.state.items().create(
                CreateItem {
                    item_type: "image".to_string(),
                    title: "A copy".to_string(),
                    author_id: writer,
                    status: Some(0),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({ "file": logo.file.to_string(), "alt": "x" })),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &user,
            ),
        )
        .await
        .expect_err("the owner's file");
        assert!(
            refusal
                .downcast_ref::<trovato_kernel::content::WriteDenied>()
                .is_some(),
            "{refusal:#}"
        );
    });
}

#[test]
fn a_shared_theme_image_is_linked_through_the_sites_own_address() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "orig").await;
        let logo = media(app, &s, "l.png", &png(400, 160), Some("Ours")).await;
        save(app, &s, "stock", json!({ "logo": logo.id }))
            .await
            .unwrap();
        let (status, headers, html) = fetch(app, &s.host, "", "/").await;
        assert_eq!(status, StatusCode::OK);
        let uri = logo.url.replace("/files/", "local://");
        assert!(
            app.state
                .files()
                .storage()
                .public_url(&uri)
                .starts_with(STORE_URL),
            "the store has an address of its own"
        );
        assert!(!html.contains(STORE_URL), "{html}");
        assert!(logo.url.starts_with("/files/"), "{}", logo.url);
        assert_eq!(images(&html, &logo.url).len(), 1);
        // The page's policy names no image host for it.
        let policy = headers
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let before = fetch(app, NETWORK_HOST, "", "/").await.1;
        let other = before
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let img = |p: &str| {
            p.split(';')
                .find(|d| d.trim().starts_with("img-src"))
                .map(str::to_string)
        };
        assert_eq!(img(policy), img(other));
    });
}

// =============================================================================
// Read
// =============================================================================

#[test]
fn a_stored_image_that_stops_validating_reads_as_none() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (s, other) = (site(app, "read").await, site(app, "read-b").await);
        let admin = UserContext::administrator(Uuid::nil(), vec![]);
        for case in ["deleted", "moved", "caps", "alt", "malformed"] {
            let m = media(app, &s, "l.png", &png(400, 160), Some("Ours")).await;
            save(app, &s, "stock", json!({ "logo": m.id, "density": "airy" }))
                .await
                .unwrap();
            assert_eq!(images(&front(app, &s).await, &m.url).len(), 1, "{case}");
            match case {
                "deleted" => {
                    assert!(
                        scope(at(s.tenant), app.state.items().delete(m.id, &admin))
                            .await
                            .unwrap()
                    );
                }
                "moved" => {
                    for sql in [
                        "UPDATE file_managed SET tenant_id = $2, owner_id = $3 WHERE media_id = $1",
                        "UPDATE item SET tenant_id = $2, author_id = $3 WHERE id = $1",
                    ] {
                        sqlx::query(sql)
                            .bind(m.id)
                            .bind(other.tenant)
                            .bind(other.owner)
                            .execute(&app.db)
                            .await
                            .unwrap();
                    }
                }
                "caps" => {
                    sqlx::query("UPDATE file_managed SET width = 2001 WHERE media_id = $1")
                        .bind(m.id)
                        .execute(&app.db)
                        .await
                        .unwrap();
                }
                "alt" => {
                    sqlx::query("UPDATE item SET fields = fields - 'alt' WHERE id = $1")
                        .bind(m.id)
                        .execute(&app.db)
                        .await
                        .unwrap();
                }
                _ => {
                    sqlx::query(
                        "UPDATE site_config SET value = jsonb_set(value, '{values,logo}', '\"nope\"') \
                         WHERE tenant_id = $1 AND key = 'theme_settings.stock'",
                    )
                    .bind(s.tenant)
                    .execute(&app.db)
                    .await
                    .unwrap();
                }
            }
            // Its file stops being served before any map is built again.
            if case != "malformed" {
                assert_eq!(
                    status_of(app, &s.host, &m.url).await,
                    StatusCode::NOT_FOUND,
                    "{case}"
                );
            }
            registry::load_active(&app.db, app.state.theme()).await;
            let html = front(app, &s).await;
            assert!(images(&html, &m.url).is_empty(), "{case}: {html}");
            assert!(
                html.contains("site-branding__name"),
                "{case}: the name again"
            );
            let theme = app.state.theme().site_theme(s.tenant);
            assert_eq!(
                theme.settings.values()["density"],
                json!("airy"),
                "{case}: the other settings hold"
            );
            assert_eq!(status_of(app, &s.host, &m.url).await, StatusCode::NOT_FOUND);
        }
    });
}

#[test]
fn a_changed_alt_text_and_a_deleted_media_item_reach_the_page() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "edit").await;
        let m = media(app, &s, "l.png", &png(400, 160), Some("Old words")).await;
        save(app, &s, "stock", json!({ "logo": m.id }))
            .await
            .unwrap();
        assert!(front(app, &s).await.contains("alt=\"Old words\""));
        let admin = UserContext::administrator(Uuid::nil(), vec![]);
        let fields = json!({ "file": m.file.to_string(), "alt": "New words" });
        scope(
            at(s.tenant),
            app.state.items().update(
                m.id,
                UpdateItem {
                    title: None,
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: Some(fields),
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &admin,
            ),
        )
        .await
        .unwrap();
        front_until(app, &s, "the new alt text", |html| {
            html.contains("alt=\"New words\"")
        })
        .await;
        scope(at(s.tenant), app.state.items().delete(m.id, &admin))
            .await
            .unwrap();
        front_until(app, &s, "the page without the logo", |html| {
            images(html, &m.url).is_empty()
        })
        .await;
    });
}

// =============================================================================
// The upload form
// =============================================================================

/// Bolina's own header style is `plain`, which prints no header image, and no
/// screen offers the style: the upload has to choose the one that shows it.
#[test]
fn an_uploaded_header_image_shows_with_no_other_setting_and_survives_a_reset() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "photo").await;
        wear(app, &s, "bolina").await;
        let (status, _, body) = post_images(
            app,
            &s,
            vec![
                file("header_image", "bay.png", png(1200, 400)),
                text("header_image_decorative", "1"),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let shown = |html: &str| {
            let tags: Vec<&str> = html
                .split("<img")
                .filter(|t| t.contains("site-header-image__photo"))
                .collect();
            assert!(tags.len() < 2, "{html}");
            tags.first().map(|t| t.contains("alt=\"\""))
        };
        assert_eq!(
            shown(&front(app, &s).await),
            Some(true),
            "and is decorative"
        );

        let url = "/admin/appearance/customise?theme=bolina&confirm=1";
        let (_, _, page) = fetch(app, &s.host, &s.cookies, url).await;
        let body = format!(
            "{}&theme=bolina&op=reset",
            common::form_fields(&page, "customise_reset_form")
        );
        let response = app
            .request_with_cookies(
                Request::post("/admin/appearance/customise")
                    .header(header::HOST, &s.host)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &s.cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(shown(&front(app, &s).await), Some(true), "after a reset");

        let (status, _, body) = post_images(app, &s, vec![text("header_image_remove", "1")]).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(shown(&front(app, &s).await), None, "taken out");
        assert_eq!(slot_id(app, &s, "bolina", "header_image").await, None);
    });
}

#[test]
fn an_owner_uploads_all_four_images_from_the_appearance_page() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "form").await;
        // The stock theme has no photo header, so no header image control.
        let (_, _, page) = fetch(app, &s.host, &s.cookies, GALLERY).await;
        let form = common::form_in(&page, IMAGES_FORM).expect("the images form");
        for name in ["logo", "logo_dark", "favicon"] {
            assert!(form.contains(&format!("name=\"{name}\"")), "{name}: {form}");
        }
        assert!(!form.contains("name=\"header_image\""), "{form}");

        wear(app, &s, "bolina").await;
        save(
            app,
            &s,
            "bolina",
            json!({ "header_style": "photo", "density": "airy" }),
        )
        .await
        .unwrap();
        let (status, location, body) = post_images(
            app,
            &s,
            vec![
                file("logo", "my logo.png", png(400, 160)),
                text("logo_alt", "Harbour Books"),
                file("logo_dark", "dark.png", png(400, 160)),
                text("logo_dark_alt", "Harbour Books"),
                file(
                    "header_image",
                    "bay.jpg",
                    encode(1200, 400, image::ImageFormat::Jpeg),
                ),
                text("header_image_alt", "The bay at dusk"),
                file("favicon", "icon.png", png(64, 64)),
                text("favicon_alt", ""),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert!(location.unwrap().starts_with(GALLERY));

        let kept = stored(app, &s, "bolina").await;
        assert_eq!(kept["density"], json!("airy"), "the other settings hold");
        let html = front(app, &s).await;
        for (slot, title, alt) in [
            ("logo", "my logo.png", Some("Harbour Books")),
            ("logo_dark", "dark.png", Some("Harbour Books")),
            ("header_image", "bay.jpg", Some("The bay at dusk")),
            ("favicon", "icon.png", None),
        ] {
            let id = slot_id(app, &s, "bolina", slot).await.expect(slot);
            // An unpublished media item of the image type, the owner's and
            // the site's, holding its alt text and owning its permanent file.
            let (kind, item_type, live, author, tenant, stored_title, stored_alt): (
                i16,
                String,
                i16,
                Uuid,
                Uuid,
                String,
                Option<String>,
            ) = sqlx::query_as(
                "SELECT kind, type, status, author_id, tenant_id, title, fields->>'alt' \
                 FROM item WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert_eq!((kind, item_type.as_str(), live), (5, "image", 0), "{slot}");
            assert_eq!((author, tenant), (s.owner, s.tenant), "{slot}");
            assert_eq!(stored_title, title, "{slot}");
            assert_eq!(
                stored_alt.as_deref().filter(|a| !a.is_empty()),
                alt,
                "{slot}"
            );
            let (uri, status): (String, i16) =
                sqlx::query_as("SELECT uri, status FROM file_managed WHERE media_id = $1")
                    .bind(id)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_eq!(status, 1, "{slot}: the file is permanent");
            let url = uri.replace("local://", "/files/");
            assert!(html.contains(&url), "{slot} is on the page");
            assert_eq!(
                status_of(app, &s.host, &url).await,
                StatusCode::OK,
                "{slot}"
            );
        }
        assert_eq!(count(app, FILES_OF, s.tenant).await, 4);

        // The page shows what is saved, with its alt text.
        let (_, _, page) = fetch(app, &s.host, &s.cookies, GALLERY).await;
        let form = common::form_in(&page, IMAGES_FORM).unwrap();
        assert_eq!(
            common::input_value_in(form, "logo_alt").as_deref(),
            Some("Harbour Books")
        );
    });
}

#[test]
fn an_owner_uploads_from_the_customise_screen_and_returns_to_it() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "screen").await;
        wear(app, &s, "cronaca").await;
        let screen = |theme: &str| format!("/admin/appearance/customise?theme={theme}");
        let images_of = |page: &str| common::form_in(page, IMAGES_FORM).map(str::to_string);

        // Cronaca has no photo header; Bolina does, but is not worn yet.
        let (_, _, page) = fetch(app, &s.host, &s.cookies, &screen("cronaca")).await;
        let form = images_of(&page).expect("the images form");
        assert!(form.contains("name=\"logo\""), "{form}");
        assert!(!form.contains("name=\"header_image\""), "{form}");
        let (_, _, page) = fetch(app, &s.host, &s.cookies, &screen("bolina")).await;
        assert_eq!(images_of(&page), None, "only the worn theme takes images");

        wear(app, &s, "bolina").await;
        let page = screen("bolina");
        let (status, _, body) = post_images_from(
            app,
            &s,
            &page,
            vec![
                file("logo", "logo.png", png(400, 160)),
                text("logo_alt", ""),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body.contains("The logo needs alternative text."), "{body}");
        assert!(body.contains("id=\"customise_form\""), "the same screen");

        let (status, location, body) = post_images_from(
            app,
            &s,
            &page,
            vec![
                file("logo", "logo.png", png(400, 160)),
                text("logo_alt", "Harbour Books"),
                file("header_image", "bay.png", png(1200, 400)),
                text("header_image_alt", "The bay at dusk"),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            location.as_deref(),
            Some("/admin/appearance/customise?theme=bolina&said=images")
        );
        let (_, _, page) = fetch(app, &s.host, &s.cookies, &location.unwrap()).await;
        let form = images_of(&page).unwrap();
        assert_eq!(
            common::input_value_in(&form, "header_image_alt").as_deref(),
            Some("The bay at dusk")
        );
    });
}

#[test]
fn a_replaced_image_goes_unless_something_else_uses_it() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "repl").await;
        let post = |alt: &'static str| {
            post_images(
                app,
                &s,
                vec![
                    file("logo", "logo.png", png(400, 160)),
                    text("logo_alt", alt),
                ],
            )
        };
        assert_eq!(post("First").await.0, StatusCode::SEE_OTHER);
        let first = slot_id(app, &s, "stock", "logo").await.unwrap();
        assert_eq!(post("Second").await.0, StatusCode::SEE_OTHER);
        let second = slot_id(app, &s, "stock", "logo").await.unwrap();
        assert_ne!(first, second);
        assert_eq!(count(app, MEDIA_OF, s.tenant).await, 1, "the first is gone");
        assert_eq!(count(app, FILES_OF, s.tenant).await, 1, "with its file");

        // Another theme's saved settings name the second: it stays.
        save(app, &s, "bolina", json!({ "logo": second }))
            .await
            .unwrap();
        assert_eq!(post("Third").await.0, StatusCode::SEE_OTHER);
        assert_eq!(count(app, MEDIA_OF, s.tenant).await, 2);

        // An item uses the third: it stays too.
        let third = slot_id(app, &s, "stock", "logo").await.unwrap();
        let source = media(app, &s, "x.png", &png(10, 10), Some("x")).await;
        sqlx::query(
            "INSERT INTO item_reference \
             (source_id, target_id, field, tenant_id, stage_id, source_live_published) \
             VALUES ($1, $2, 'field_image', $3, $4, false)",
        )
        .bind(source.id)
        .bind(third)
        .bind(s.tenant)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(post("Fourth").await.0, StatusCode::SEE_OTHER);
        let left: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM item WHERE tenant_id = $1 AND kind = 5 AND id = ANY($2)",
        )
        .bind(s.tenant)
        .bind(vec![second, third])
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(left.len(), 2, "both used media items are kept");

        // Removed: the setting is empty and the unused media item gone.
        let fourth = slot_id(app, &s, "stock", "logo").await.unwrap();
        let (status, _, body) = post_images(app, &s, vec![text("logo_remove", "1")]).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(slot_id(app, &s, "stock", "logo").await, None);
        let gone: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE id = $1")
            .bind(fourth)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(gone, 0);
    });
}

/// The media item another person added, made the site's logo by an
/// administrator, is described only by who may edit it: not by someone who
/// lists what an owner does but for that, and is no administrator.
#[test]
fn an_owner_who_may_not_edit_anothers_image_cannot_describe_it() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "words").await;
        // A new site's owner may edit all of its media (BG15f), as its
        // administrator. This one is neither: both the setting and the grants
        // are gone, and the right to edit their own stays.
        sqlx::query(
            "UPDATE roles SET is_admin = FALSE WHERE tenant_id = $1 AND machine_name = 'owner'",
        )
        .bind(s.tenant)
        .execute(&app.db)
        .await
        .unwrap();
        let taken = sqlx::query(
            "DELETE FROM role_permissions p USING roles r \
             WHERE r.id = p.role_id AND r.tenant_id = $1 AND r.machine_name = 'owner' \
               AND p.permission IN ('edit any media', 'administer media')",
        )
        .bind(s.tenant)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(taken.rows_affected(), 2, "the owner had both");
        app.state.permissions().invalidate_user(s.owner);
        let name = common::username("bg27j_words");
        app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
            .await;
        app.put_account_on_host(&name, &s.host).await;
        let author = common::user_id_of(app, &name).await;
        let theirs = media_by(app, &s, author, "t.png", &png(64, 64), Some("Theirs")).await;
        choice::write(
            &app.db,
            app.state.theme(),
            s.tenant,
            Writer::NetworkAdmin,
            "theme_settings.stock",
            json!({ "logo": theirs.id }),
        )
        .await
        .unwrap();
        let alt = async || -> String {
            sqlx::query_scalar("SELECT fields->>'alt' FROM item WHERE id = $1")
                .bind(theirs.id)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let describe = |words: &'static str| post_images(app, &s, vec![text("logo_alt", words)]);

        // Keeping the image as it is, beside another change, needs no such right.
        let parts = vec![
            text("logo_alt", "Theirs"),
            file("favicon", "f.png", png(64, 64)),
        ];
        assert_eq!(post_images(app, &s, parts).await.0, StatusCode::SEE_OTHER);
        let (status, _, body) = describe("Changed").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body.contains("you may not edit"), "{body}");
        assert_eq!(alt().await, "Theirs");

        // Their own upload is theirs to describe.
        let parts = vec![file("logo", "l.png", png(64, 64)), text("logo_alt", "Mine")];
        assert_eq!(post_images(app, &s, parts).await.0, StatusCode::SEE_OTHER);
        let (status, _, body) = describe("Mine, again").await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    });
}

/// The text of a moderated image is described by its workflow's rules, as on
/// every other write: never past a transition the person lacks, never over a
/// draft that waits, and the state is recorded.
#[test]
fn a_moderated_image_is_described_only_by_a_permitted_transition() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "moderated").await;
        let kind = format!("zz_b403_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let (db, name) = (app.db.clone(), kind.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE type = $1")
                .bind(&name)
                .execute(&db)
                .await;
            for sql in [
                "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE type = $1)",
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                let _ = sqlx::query(sql).bind(&name).execute(&db).await;
            }
            let _ = app.state.content_types().reload_from_db().await;
        });
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, kind, settings) \
             SELECT $1, 'Moderated image', 'core', kind, settings || '{\"moderation\": true}' \
             FROM item_type WHERE type = 'image'",
        )
        .bind(&kind)
        .execute(&app.db)
        .await
        .unwrap();
        app.state.content_types().reload_from_db().await.unwrap();

        let (file, _) = upload(app, &s, s.owner, "m.png", &png(64, 64)).await;
        let admin = UserContext::administrator(s.owner, vec!["administer site".to_string()]);
        let image = scope(
            at(s.tenant),
            app.state.items().create(
                CreateItem {
                    item_type: kind.clone(),
                    title: "m.png".to_string(),
                    author_id: s.owner,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({ "file": file.to_string(), "alt": "Reviewed" })),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &admin,
            ),
        )
        .await
        .expect("create the published image");
        choice::write(
            &app.db,
            app.state.theme(),
            s.tenant,
            Writer::NetworkAdmin,
            "theme_settings.stock",
            json!({ "logo": image.id }),
        )
        .await
        .unwrap();

        let describe = async |alt: &str, transitions: &[&str]| {
            let held = transitions
                .iter()
                .map(|t| format!("use editorial transition {t}"))
                .collect();
            let user = UserContext::authenticated(s.owner, held);
            let theme = registry::ThemeInfo::stock();
            let saving = Saving {
                tenant: s.tenant,
                writer: Writer::SiteRole,
                user: s.owner,
                theme: &theme,
                may_edit: &[],
                person: Some(&user),
            };
            let change = Change::Describe {
                alt: alt.to_string(),
                decorative: false,
            };
            let storage = app.state.files().storage().clone();
            scope(
                at(s.tenant),
                uploads::save(
                    &app.db,
                    app.state.theme(),
                    storage.as_ref(),
                    saving,
                    &[(Slot::Logo, change)],
                ),
            )
            .await
        };
        // What the item row says, and its newest revision's state.
        let now = async || -> (String, i16, Option<String>) {
            sqlx::query_as(
                "SELECT i.fields->>'alt', i.status, (SELECT r.moderation_state \
                 FROM item_revision r WHERE r.item_id = i.id \
                 ORDER BY r.created DESC, r.id DESC LIMIT 1) FROM item i WHERE i.id = $1",
            )
            .bind(image.id)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };
        let live = |alt: &str| (alt.to_string(), 1, Some("published".to_string()));
        assert_eq!(now().await, live("Reviewed"));

        // No transition at all, then one that only starts a draft.
        for held in [&[][..], &["create_new_draft"][..]] {
            let refused = describe("Unreviewed", held).await.unwrap_err();
            assert!(refused.to_string().contains("moderated"), "{refused}");
            assert_eq!(now().await, live("Reviewed"), "with {held:?}");
        }
        describe("Published again", &["publish"]).await.unwrap();
        assert_eq!(now().await, live("Published again"));

        // A draft waits: writing the row would put it behind the new text.
        scope(
            at(s.tenant),
            app.state.items().update_moderated(
                image.id,
                UpdateItem {
                    title: Some("Draft".to_string()),
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                Some("draft"),
                &admin,
            ),
        )
        .await
        .expect("save a draft");
        let refused = describe("Over the draft", &["publish"]).await.unwrap_err();
        assert!(refused.to_string().contains("moderated"), "{refused}");
        let (alt, status, newest) = now().await;
        assert_eq!((alt.as_str(), status), ("Published again", 1));
        assert_eq!(newest.as_deref(), Some("draft"), "the draft still waits");
    });
}

/// A logo that lost its words is out of the settings with the next save, and
/// still in the site's media: nobody asked for it to go.
#[test]
fn a_save_deletes_only_what_it_replaces() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "bystander").await;
        let logo = media(app, &s, "l.png", &png(400, 160), Some("Ours")).await;
        save(app, &s, "stock", json!({ "logo": logo.id }))
            .await
            .unwrap();
        sqlx::query("UPDATE item SET fields = fields - 'alt' WHERE id = $1")
            .bind(logo.id)
            .execute(&app.db)
            .await
            .unwrap();
        registry::load_active(&app.db, app.state.theme()).await;
        let parts = vec![file("favicon", "f.png", png(64, 64))];
        let (status, _, body) = post_images(app, &s, parts).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(slot_id(app, &s, "stock", "logo").await, None);
        assert!(slot_id(app, &s, "stock", "favicon").await.is_some());
        assert_eq!(count(app, MEDIA_OF, s.tenant).await, 2, "the logo is kept");
        assert_eq!(count(app, FILES_OF, s.tenant).await, 2, "with its file");
        assert_eq!(
            fetch(app, &s.host, &s.cookies, &logo.url).await.0,
            StatusCode::OK,
            "its owner still has it"
        );
    });
}

/// A replaced image is not deleted from under a save that names it and has
/// not committed yet.
#[test]
fn a_release_waits_for_a_save_that_names_the_image() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "race").await;
        let logo = media(app, &s, "l.png", &png(400, 160), Some("Ours")).await;
        // What a settings write does: the site's theme lock, then the row.
        let mut write = app.db.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('site_theme:' || $1::text, 0))")
            .bind(s.tenant)
            .execute(&mut *write)
            .await
            .unwrap();
        sqlx::query("INSERT INTO site_config (tenant_id, key, value) VALUES ($1, $2, $3)")
            .bind(s.tenant)
            .bind("theme_settings.bolina")
            .bind(json!({ "v": 1, "values": { "logo": logo.id } }))
            .execute(&mut *write)
            .await
            .unwrap();
        let (tenant, id) = (s.tenant, logo.id);
        let release = tokio::spawn(scope(at(tenant), async move {
            uploads::release(&app.db, app.state.files(), tenant, &[id]).await
        }));
        // Until it waits for the lock, or has gone ahead without it.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !release.is_finished() {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_locks l WHERE l.locktype = 'advisory' \
                 AND NOT l.granted AND pg_backend_pid() <> l.pid AND l.objsubid = 1 \
                 AND ((l.classid::bigint << 32) | l.objid::bigint) \
                     = hashtextextended('site_theme:' || $1::text, 0))",
            )
            .bind(s.tenant)
            .fetch_one(&app.db)
            .await
            .unwrap();
            if waiting {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "it never waited");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        write.commit().await.unwrap();
        let deleted = release.await.unwrap().unwrap();
        assert_eq!(deleted, Vec::<Uuid>::new());
        assert_eq!(count(app, MEDIA_OF, s.tenant).await, 1);
    });
}

/// A file store that answers a read only once told to.
struct SlowStore {
    inner: Arc<dyn FileStorage>,
    reading: tokio::sync::Notify,
    go: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl FileStorage for SlowStore {
    async fn write(&self, uri: &str, data: &[u8]) -> anyhow::Result<()> {
        self.inner.write(uri, data).await
    }
    async fn read(&self, uri: &str) -> anyhow::Result<Vec<u8>> {
        self.inner.read(uri).await
    }
    async fn read_stream(&self, uri: &str, range: Option<ByteRange>) -> anyhow::Result<FileStream> {
        self.reading.notify_one();
        self.go.notified().await;
        self.inner.read_stream(uri, range).await
    }
    async fn delete(&self, uri: &str) -> anyhow::Result<()> {
        self.inner.delete(uri).await
    }
    async fn exists(&self, uri: &str) -> anyhow::Result<bool> {
        self.inner.exists(uri).await
    }
    fn public_url(&self, uri: &str) -> String {
        self.inner.public_url(uri)
    }
    fn scheme(&self) -> &'static str {
        self.inner.scheme()
    }
    fn describe(&self) -> String {
        self.inner.describe()
    }
    async fn check_usable(&self) -> anyhow::Result<()> {
        self.inner.check_usable().await
    }
}

#[test]
fn a_slow_file_store_does_not_hold_up_another_sites_theme() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (a, b) = (site(app, "slow").await, site(app, "quick").await);
        let (upload, _) = upload(app, &a, a.owner, "l.png", &png(64, 64)).await;
        let store = Arc::new(SlowStore {
            inner: app.state.files().storage().clone(),
            reading: tokio::sync::Notify::new(),
            go: tokio::sync::Notify::new(),
        });
        let (tenant, user, slow) = (a.tenant, a.owner, store.clone());
        let saving = tokio::spawn(scope(at(tenant), async move {
            let theme = registry::ThemeInfo::stock();
            let saving = Saving {
                tenant,
                writer: Writer::SiteRole,
                user,
                theme: &theme,
                may_edit: &[],
                person: None,
            };
            let change = Change::Upload {
                file: upload,
                alt: "Ours".to_string(),
                decorative: false,
            };
            let changes = [(Slot::Logo, change)];
            uploads::save(&app.db, app.state.theme(), slow.as_ref(), saving, &changes).await
        }));
        store.reading.notified().await;
        let other = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            save(app, &b, "stock", json!({ "density": "airy" })),
        )
        .await;
        store.go.notify_one();
        saving.await.unwrap().expect("the slow save");
        other
            .expect("another site's save waited for the file store")
            .unwrap();
        assert!(slot_id(app, &a, "stock", "logo").await.is_some());
    });
}

#[test]
fn a_refused_upload_says_why_and_leaves_nothing_behind() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "bad").await;
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
        for (parts, words) in [
            (
                vec![file("logo", "l.png", png(400, 160)), text("logo_alt", " ")],
                "alternative text",
            ),
            (
                vec![file("logo", "l.svg", svg.to_vec()), text("logo_alt", "x")],
                "PNG",
            ),
            // An SVG that says it is a PNG.
            (
                vec![file("logo", "l.png", svg.to_vec()), text("logo_alt", "x")],
                "PNG",
            ),
            (
                vec![
                    file("logo", "l.png", padded_png(20, 10, 512 * KB + 1)),
                    text("logo_alt", "x"),
                ],
                "512 KB",
            ),
            (
                vec![file("logo", "l.png", png(2001, 10)), text("logo_alt", "x")],
                "2000",
            ),
            (vec![file("favicon", "f.png", png(64, 48))], "square"),
            // One good and one bad file: neither is kept.
            (
                vec![
                    file("logo", "l.png", png(400, 160)),
                    text("logo_alt", "x"),
                    file("favicon", "f.png", png(16, 16)),
                ],
                "32",
            ),
        ] {
            let (status, _, body) = post_images(app, &s, parts).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{words}: {body}");
            assert!(body.contains(words), "{words}: {body}");
            assert!(body.contains(IMAGES_FORM), "the page again: {body}");
        }
        assert_eq!(count(app, FILES_OF, s.tenant).await, 0);
        assert_eq!(count(app, MEDIA_OF, s.tenant).await, 0);
        assert_eq!(stored(app, &s, "stock").await, Value::Null);
    });
}

#[test]
fn the_upload_form_answers_only_a_sites_owner_with_a_token() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (a, b) = (site(app, "who-a").await, site(app, "who-b").await);
        // No session, and an owner of another site.
        for (host, cookies) in [(&a.host, String::new()), (&a.host, b.cookies.clone())] {
            let response = app
                .request_with_cookies(
                    Request::post(IMAGES)
                        .header(header::HOST, host)
                        .header("accept", "text/html")
                        .header("content-type", "multipart/form-data; boundary=x")
                        .body(Body::from("--x--\r\n"))
                        .unwrap(),
                    &cookies,
                )
                .await;
            assert!(
                matches!(
                    response.status(),
                    StatusCode::FORBIDDEN | StatusCode::SEE_OTHER
                ),
                "{}",
                response.status()
            );
        }
        // The owner without the form's token.
        let response = app
            .request_with_cookies(
                Request::post(IMAGES)
                    .header(header::HOST, &a.host)
                    .header("accept", "text/html")
                    .header("content-type", "multipart/form-data; boundary=x")
                    .body(Body::from(
                        "--x\r\nContent-Disposition: form-data; name=\"logo_remove\"\r\n\r\n1\r\n--x--\r\n",
                    ))
                    .unwrap(),
                &a.cookies,
            )
            .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert_ne!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(stored(app, &a, "stock").await, Value::Null);
    });
}

#[test]
fn a_media_item_of_the_default_site_is_refused_on_another_site() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let s = site(app, "def").await;
        let name = common::username("bg27j_home");
        app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
            .await;
        let home = Site {
            host: NETWORK_HOST.to_string(),
            tenant: DEFAULT_TENANT_ID,
            owner: common::user_id_of(app, &name).await,
            cookies: String::new(),
        };
        let m = media(app, &home, "home.png", &png(64, 64), Some("Home")).await;
        let (id, file) = (m.id, m.file);
        let owned = name.clone();
        defer_cleanup(move || async move {
            for sql in [
                "UPDATE item SET current_revision_id = NULL WHERE id = $1",
                "DELETE FROM item_revision WHERE item_id = $1",
                "DELETE FROM item WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(id).execute(&app.db).await;
            }
            let _ = app.state.files().delete(file).await;
            let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(&owned)
                .execute(&app.db)
                .await;
        });
        refused(
            save(app, &s, "stock", json!({ "logo": m.id })).await,
            "media",
        );
    });
}
