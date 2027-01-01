#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]
//! B478h: image sets and the four image style defects, at the route.
//!
//! - Defect 1: every address the `responsive_image` filter emits, in every
//!   format, is a derivative the route makes (200, the right content type),
//!   never the original's path with `.avif` or `.webp` appended.
//! - Defect 2: a derivative's `Content-Type` is the format it is written in,
//!   and a style that names no format keeps the original's (a PNG's
//!   derivative is a PNG, not JPEG bytes served as `image/png`).
//! - Defect 3: an edited style serves its new derivative at a new address;
//!   the old address redirects to it; the cron sweep removes the old files;
//!   an unversioned address (the previous release's) still resolves.
//!
//! The originals are unmanaged files this test writes into the store and
//! removes, with every derivative directory it makes, so it owns everything
//! it creates. Requires Postgres and Redis; runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test};
use trovato_kernel::file::FileStorage;
use trovato_kernel::services::image_set;
use trovato_kernel::services::image_style;
use uuid::Uuid;

const IMAGE_STYLES: &str = "trovato_image_styles";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// A dedicated app with `trovato_image_styles` enabled at construction (the
/// shared app cannot promise it), with the plugin's tables migrated. The
/// plugin's stored status is put back as it was found.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &[IMAGE_STYLES],
                build_app(),
            ))
        })
        .join()
        .expect("image sets fixture app init thread panicked")
    })
}

async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("failed to connect for fixture setup");
    let before: Option<i16> =
        sqlx::query_scalar("SELECT status FROM plugin_status WHERE name = $1")
            .bind(IMAGE_STYLES)
            .fetch_optional(&pool)
            .await
            .expect("read plugin status");
    trovato_kernel::plugin::status::install_plugin(&pool, IMAGE_STYLES, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{IMAGE_STYLES}': {e:#}"));
    let app = TestApp::with_config(|_| {}).await;
    assert!(app.state.image_styles().is_some());
    match before {
        Some(status) => {
            sqlx::query("UPDATE plugin_status SET status = $2 WHERE name = $1")
                .bind(IMAGE_STYLES)
                .bind(status)
                .execute(&pool)
                .await
                .expect("restore plugin status");
        }
        None => {
            sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                .bind(IMAGE_STYLES)
                .execute(&pool)
                .await
                .expect("remove fixture plugin status");
        }
    }
    pool.close().await;
    app
}

/// The app, with the plugin's tables made and the registry loaded.
fn ready() -> &'static TestApp {
    static TABLES: std::sync::Once = std::sync::Once::new();
    let app = app();
    // Once per process: each run takes two connections of the app's small
    // pool, which tests running at once would exhaust.
    TABLES.call_once(|| common::ensure_plugin_tables(app, IMAGE_STYLES));
    app
}

async fn reload(app: &TestApp) {
    image_style::reload(&app.db).await.expect("reload styles");
}

/// An `width` x `height` picture in `format`.
fn picture_bytes(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
    let img = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([(x * 7) as u8, (y * 5) as u8, 90])
    });
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, format)
        .expect("encode");
    buf.into_inner()
}

/// Write an unmanaged original at a fresh path ending `name`, removed with
/// every derivative of it when the test ends. Returns its path.
async fn original(app: &'static TestApp, name: &str, bytes: &[u8]) -> String {
    let path = format!("b478h/{}/{name}", Uuid::now_v7().simple());
    let storage = app.state.files().storage();
    storage
        .write(&format!("local://{path}"), bytes)
        .await
        .expect("write original");
    let cleanup_path = path.clone();
    common::defer_cleanup(move || async move {
        let storage = app.state.files().storage();
        let _ = storage.delete(&format!("local://{cleanup_path}")).await;
        for dir in storage.stored_styles().await.unwrap_or_default() {
            let _ = storage
                .delete(&image_style::derivative_uri(&dir, &cleanup_path))
                .await;
        }
    });
    path
}

/// Store a style `name` with `effects`, removed (with its derivative
/// directories) when the test ends.
async fn store_style(app: &'static TestApp, name: &str, effects: serde_json::Value) {
    sqlx::query(
        "INSERT INTO image_style (id, name, label, effects) VALUES ($1, $2, $2, $3) \
         ON CONFLICT (name) DO UPDATE SET effects = EXCLUDED.effects",
    )
    .bind(Uuid::now_v7())
    .bind(name)
    .bind(effects)
    .execute(&app.db)
    .await
    .expect("store style");
    reload(app).await;
    let name = name.to_string();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM image_style WHERE name = $1")
            .bind(&name)
            .execute(&app.db)
            .await;
        let storage = app.state.files().storage();
        for dir in storage.stored_styles().await.unwrap_or_default() {
            if image_style::split_segment(&dir).is_some_and(|(style, _)| style == name) {
                let _ = storage.delete_style(&dir).await;
            }
        }
        let _ = image_style::reload(&app.db).await;
    });
}

/// Store an image set, removed (with its derivative directories) when the
/// test ends.
async fn store_set(app: &'static TestApp, name: &str, widths: &[u32], formats: &[&str]) {
    sqlx::query(
        "INSERT INTO image_set (id, name, label, widths, formats, fallback_width, ratio, fit) \
         VALUES ($1, $2, $2, $3, $4, $5, 'original', 'scale')",
    )
    .bind(Uuid::now_v7())
    .bind(name)
    .bind(serde_json::json!(widths))
    .bind(serde_json::json!(formats))
    .bind(widths[0] as i32)
    .execute(&app.db)
    .await
    .expect("store set");
    reload(app).await;
    let name = name.to_string();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM image_set WHERE name = $1")
            .bind(&name)
            .execute(&app.db)
            .await;
        let storage = app.state.files().storage();
        for dir in storage.stored_styles().await.unwrap_or_default() {
            if image_style::split_segment(&dir)
                .and_then(|(style, _)| image_set::split_style_name(style))
                .is_some_and(|(set, _, _)| set == name)
            {
                let _ = storage.delete_style(&dir).await;
            }
        }
        let _ = image_style::reload(&app.db).await;
    });
}

async fn get(app: &TestApp, path: &str) -> axum::response::Response {
    app.request(Request::get(path).body(Body::empty()).unwrap())
        .await
}

fn header_of(resp: &axum::response::Response, name: header::HeaderName) -> String {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

async fn bytes(resp: axum::response::Response) -> Vec<u8> {
    to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec()
}

/// A unique style or set name.
fn unique(prefix: &str) -> String {
    format!("{prefix}_{}", &Uuid::now_v7().simple().to_string()[20..])
}

/// **Defect 2.** The content type is the format the derivative is written
/// in: the style's named format, else the original's own.
#[test]
fn a_derivative_is_served_as_the_format_it_is_written_in() {
    run_test(async {
        let app = ready();
        reload(app).await;
        let png = original(
            app,
            "logo.png",
            &picture_bytes(8, 8, image::ImageFormat::Png),
        )
        .await;
        let jpg = original(
            app,
            "photo.jpg",
            &picture_bytes(8, 8, image::ImageFormat::Jpeg),
        )
        .await;
        let avif_style = unique("b478h_avif");
        store_style(
            app,
            &avif_style,
            serde_json::json!([{"type": "scale", "width": 4, "output_format": "avif"}]),
        )
        .await;

        let cases = [
            // The previous release's address: a PNG's derivative was JPEG
            // bytes served as `image/png`; it is a PNG now.
            (format!("/files/styles/w4/{png}"), "image/png"),
            (
                image_style::derivative_url("w4", &png).unwrap(),
                "image/png",
            ),
            (
                image_style::derivative_url("w4", &jpg).unwrap(),
                "image/jpeg",
            ),
            // A JPEG made into WebP was served as `image/jpeg`.
            (
                image_style::derivative_url("w4_webp", &jpg).unwrap(),
                "image/webp",
            ),
            (
                image_style::derivative_url(&avif_style, &png).unwrap(),
                "image/avif",
            ),
        ];
        for (url, mime) in cases {
            let resp = get(app, &url).await;
            assert_eq!(resp.status(), StatusCode::OK, "{url}");
            assert_eq!(header_of(&resp, header::CONTENT_TYPE), mime, "{url}");
            let bytes = bytes(resp).await;
            let sniffed = image::guess_format(&bytes).expect("an image");
            assert_eq!(sniffed.to_mime_type(), mime, "the bytes are {mime}: {url}");
            // Served from the store the second time, with the same type.
            let again = get(app, &url).await;
            assert_eq!(header_of(&again, header::CONTENT_TYPE), mime, "{url}");
        }
    });
}

/// **Defect 3.** Edit a style: the next request serves the new derivative,
/// at a new address; the old address redirects to it; the unversioned
/// address follows the edit; the sweep removes the old files.
#[test]
fn an_edited_style_serves_its_new_derivative() {
    run_test(async {
        let app = ready();
        let jpg = original(
            app,
            "edit.jpg",
            &picture_bytes(16, 8, image::ImageFormat::Jpeg),
        )
        .await;
        let style = unique("b478h_edit");
        store_style(
            app,
            &style,
            serde_json::json!([{"type": "scale", "width": 4}]),
        )
        .await;

        let first = image_style::derivative_url(&style, &jpg).unwrap();
        let resp = get(app, &first).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let cache = header_of(&resp, header::CACHE_CONTROL);
        assert!(
            cache.contains("max-age=31536000") && cache.contains("immutable"),
            "{cache}"
        );
        let made = image::load_from_memory(&bytes(resp).await).unwrap();
        assert_eq!(made.width(), 4);
        // Stored under its version. Checked now, while that version is current:
        // once it is not, any process's sweep may remove it.
        let storage = app.state.files().storage();
        let old_dir = first.split('/').nth(3).unwrap().to_string();
        assert!(
            storage
                .exists(&image_style::derivative_uri(&old_dir, &jpg))
                .await
                .unwrap()
        );

        // The edit, as the admin saves it: the table, then every server's
        // registry.
        store_style(
            app,
            &style,
            serde_json::json!([{"type": "scale", "width": 6}]),
        )
        .await;
        let second = image_style::derivative_url(&style, &jpg).unwrap();
        assert_ne!(first, second, "an edited style has a new address");

        let resp = get(app, &second).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let made = image::load_from_memory(&bytes(resp).await).unwrap();
        assert_eq!(made.width(), 6, "the new address serves the new derivative");

        // The old address, which a cached page holds, never serves the old
        // bytes again: it redirects to the current one.
        let resp = get(app, &first).await;
        assert_eq!(resp.status(), StatusCode::FOUND);
        assert_eq!(header_of(&resp, header::LOCATION), second);

        // The unversioned address follows the current version, cached for a
        // day, not a year.
        let resp = get(app, &format!("/files/styles/{style}/{jpg}")).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(header_of(&resp, header::CACHE_CONTROL).contains("max-age=86400"));
        let made = image::load_from_memory(&bytes(resp).await).unwrap();
        assert_eq!(made.width(), 6);

        // The sweep removes the first version's directory and keeps the
        // current one.
        let new_dir = second.split('/').nth(3).unwrap().to_string();
        app.state.files().sweep_stale_derivatives().await.unwrap();
        let dirs = storage.stored_styles().await.unwrap();
        assert!(
            !dirs.contains(&old_dir),
            "the old version is swept: {dirs:?}"
        );
        assert!(dirs.contains(&new_dir), "the current version is kept");
        assert!(
            !storage
                .exists(&image_style::derivative_uri(&old_dir, &jpg))
                .await
                .unwrap()
        );
    });
}

/// Every href in `html`'s `src` and `srcset` attributes, with the type of
/// the `<source>` it came from (`None` for the `<img>`).
fn addresses(html: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for tag in html
        .split('<')
        .filter(|t| t.starts_with("source") || t.starts_with("img"))
    {
        let attr = |name: &str| {
            tag.split(&format!(" {name}=\""))
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .map(|v| v.replace("&#x2F;", "/").replace("&amp;", "&"))
        };
        let kind = attr("type");
        if let Some(src) = attr("src") {
            out.push((src, kind.clone()));
        }
        for candidate in attr("srcset").unwrap_or_default().split(", ") {
            if let Some(url) = candidate.split(' ').next().filter(|u| !u.is_empty()) {
                out.push((url.to_string(), kind.clone()));
            }
        }
    }
    out
}

/// **Defect 1.** Every address the `responsive_image` filter emits, in each
/// form (a set, the older `widths`), returns 200 with the type its
/// `<source>` declares; the `<img>`'s are the original's format.
#[test]
fn every_address_the_filter_emits_is_served() {
    run_test(async {
        let app = ready();
        let jpg = original(
            app,
            "set.jpg",
            &picture_bytes(12, 9, image::ImageFormat::Jpeg),
        )
        .await;
        let set = unique("b478h_set");
        store_set(app, &set, &[4, 6], &["avif", "webp", "original"]).await;

        // The filter's body, as `{{ file | responsive_image(alt="A", set=set,
        // sizes="50vw") }}` and `{{ url | responsive_image(alt="A",
        // widths="4,6") }}` call it.
        let file = serde_json::json!({
            "url": format!("/files/{jpg}"),
            "path": jpg,
            "mime": "image/jpeg",
            "width": 12,
            "height": 9,
        });
        let args =
            |pairs: &[(&str, &str)]| -> std::collections::HashMap<String, serde_json::Value> {
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
                    .collect()
            };
        let url = serde_json::json!(format!("/files/{jpg}"));

        for template in ["set", "widths"] {
            let html = if template == "set" {
                image_set::responsive_image(
                    &file,
                    &args(&[("alt", "A"), ("set", &set), ("sizes", "50vw")]),
                )
            } else {
                image_set::responsive_image(&url, &args(&[("alt", "A"), ("widths", "4,6")]))
            };
            assert!(
                !html.contains(".jpg.avif") && !html.contains(".jpg.webp"),
                "{html}"
            );
            let found = addresses(&html);
            assert!(found.len() >= 4, "{template}: {html}");
            if template == "set" {
                assert!(html.contains("type=\"image/webp\""), "{html}");
                assert!(html.contains("sizes=\"50vw\""), "{html}");
                assert!(html.contains("width=\"4\" height=\"3\""), "{html}");
            }
            for (url, kind) in found {
                let resp = get(app, &url).await;
                assert_eq!(resp.status(), StatusCode::OK, "{template}: {url}");
                let want = kind.unwrap_or_else(|| "image/jpeg".to_string());
                assert_eq!(header_of(&resp, header::CONTENT_TYPE), want, "{url}");
                let bytes = bytes(resp).await;
                assert_eq!(
                    image::guess_format(&bytes).unwrap().to_mime_type(),
                    want,
                    "{url}"
                );
            }
        }
    });
}

/// A set's derivative is made only at the widths the set lists; an old
/// address at a width the set no longer lists redirects to the nearest one.
#[test]
fn a_set_makes_only_its_own_widths() {
    run_test(async {
        let app = ready();
        let jpg = original(
            app,
            "w.jpg",
            &picture_bytes(12, 9, image::ImageFormat::Jpeg),
        )
        .await;
        let set = unique("b478h_widths");
        store_set(app, &set, &[4, 8], &["original"]).await;

        let resp = get(app, &format!("/files/styles/{set}_5_jpeg/{jpg}")).await;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "a width it does not list"
        );

        let old = image_style::version(&[image_style::ImageEffect {
            effect_type: "scale".to_string(),
            width: Some(5),
            height: None,
            output_format: Some("jpeg".to_string()),
        }]);
        let resp = get(app, &format!("/files/styles/{set}_5_jpeg.{old}/{jpg}")).await;
        assert_eq!(resp.status(), StatusCode::FOUND);
        let to = header_of(&resp, header::LOCATION);
        assert!(
            to.starts_with(&format!("/files/styles/{set}_8_jpeg.")),
            "{to}"
        );
        assert_eq!(get(app, &to).await.status(), StatusCode::OK);
    });
}

// ---------------------------------------------------------------------------
// The admin (defect 4)
// ---------------------------------------------------------------------------

/// A signed in account holding `permissions`, removed (with every file it
/// uploaded) when the test ends. Returns its id and cookies.
async fn account(app: &'static TestApp, permissions: &[&str]) -> (Uuid, String) {
    let (id, cookies) = common::user_holding(app, "b478h", permissions).await;
    common::defer_cleanup(move || async move {
        let files: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM file_managed WHERE owner_id = $1")
                .bind(id)
                .fetch_all(&app.db)
                .await
                .unwrap_or_default();
        for file in files {
            let _ = app.state.files().delete(file).await;
        }
        // The admin's saves are tools: their audit rows go with the account.
        let _ = sqlx::query("DELETE FROM tool_invocation WHERE user_id = $1")
            .bind(id)
            .execute(&app.db)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await;
    });
    (id, cookies)
}

async fn get_as(app: &TestApp, path: &str, cookies: &str) -> axum::response::Response {
    app.request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await
}

async fn post_as(
    app: &TestApp,
    path: &str,
    body: String,
    cookies: &str,
) -> axum::response::Response {
    app.request_with_cookies(
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

async fn text(resp: axum::response::Response) -> String {
    String::from_utf8(bytes(resp).await).unwrap()
}

/// `fields` urlencoded after the form's own token and build id from `page`.
fn submission(page: &str, form_id: &str, fields: &[(&str, &str)]) -> String {
    let mut out = common::form_fields(page, form_id);
    for (k, v) in fields {
        out.push_str(&format!("&{k}={}", urlencoding::encode(v)));
    }
    out
}

const ADMIN: &[&str] = &["access administration pages", "administer image styles"];

/// Every screen takes `administer image styles`: an account without it is
/// refused, and so is an anonymous visitor, before anything is read.
#[test]
fn the_admin_takes_its_permission() {
    run_test(async {
        let app = ready();
        let (_, without) = account(app, &["access administration pages"]).await;
        let (_, with) = account(app, ADMIN).await;
        for path in [
            "/admin/config/image-styles",
            "/admin/config/image-styles/add",
            "/admin/config/image-styles/sets/add",
            "/admin/config/image-styles/sets/card/edit",
            "/admin/config/image-styles/preview?effects=[]",
        ] {
            let resp = get_as(app, path, &without).await;
            assert!(
                matches!(resp.status(), StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
                "{path} without the permission: {}",
                resp.status()
            );
            let resp = get(app, path).await;
            assert_ne!(resp.status(), StatusCode::OK, "{path} anonymously");
        }
        let resp = get_as(app, "/admin/config/image-styles", &with).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let html = text(resp).await;
        // The seeded sets and styles are listed.
        for seeded in ["card", "hero", "thumbnail", "content", "medium"] {
            assert!(
                html.contains(&format!("<code>{seeded}</code>")),
                "{seeded}: {html}"
            );
        }
    });
}

/// A write without the form's CSRF token is refused and writes nothing; a
/// write without the permission is refused too.
#[test]
fn an_admin_write_needs_its_token_and_its_permission() {
    run_test(async {
        let app = ready();
        let (_, with) = account(app, ADMIN).await;
        let name = unique("b478h_nocsrf");
        let body =
            format!("name={name}&label=X&effect_1_type=scale&effect_1_width=40&op=Create+style");
        let resp = post_as(app, "/admin/config/image-styles/add", body.clone(), &with).await;
        assert_ne!(resp.status(), StatusCode::SEE_OTHER);
        let (_, without) = account(app, &["access administration pages"]).await;
        let resp = post_as(app, "/admin/config/image-styles/add", body, &without).await;
        assert_ne!(resp.status(), StatusCode::SEE_OTHER);
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM image_style WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, 0, "nothing was written");
    });
}

/// A style made and edited in the admin: each save gives its derivative a
/// new address, at once, which serves the new effects; then it is deleted.
#[test]
fn a_style_edited_in_the_admin_serves_its_new_version() {
    run_test(async {
        let app = ready();
        let (owner, cookies) = account(app, ADMIN).await;
        // The image the live preview draws: one this account uploaded, removed
        // with the account.
        app.state
            .files()
            .upload(
                owner,
                "b478h-style-sample.png",
                "image/png",
                &picture_bytes(40, 20, image::ImageFormat::Png),
            )
            .await
            .expect("upload the sample");
        let jpg = original(
            app,
            "admin.jpg",
            &picture_bytes(20, 10, image::ImageFormat::Jpeg),
        )
        .await;
        let name = unique("b478h_admin");
        {
            let name = name.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM image_style WHERE name = $1")
                    .bind(&name)
                    .execute(&app.db)
                    .await;
                let _ = image_style::reload(&app.db).await;
            });
        }

        let page = text(get_as(app, "/admin/config/image-styles/add", &cookies).await).await;
        let body = submission(
            &page,
            "image_style_form",
            &[
                ("name", &name),
                ("label", "Admin probe"),
                ("effect_1_type", "scale"),
                ("effect_1_width", "8"),
                ("output_format", "png"),
                ("op", "Create style"),
            ],
        );
        let resp = post_as(app, "/admin/config/image-styles/add", body, &cookies).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let first = image_style::derivative_url(&name, &jpg).unwrap();
        assert!(first.contains(&format!("/{name}.")), "versioned: {first}");
        let resp = get(app, &first).await;
        assert_eq!(header_of(&resp, header::CONTENT_TYPE), "image/png");
        assert_eq!(
            image::load_from_memory(&bytes(resp).await).unwrap().width(),
            8
        );

        let edit = format!("/admin/config/image-styles/{name}/edit");
        let page = text(get_as(app, &edit, &cookies).await).await;
        assert!(
            page.contains("image-style-live"),
            "the live preview is on the page"
        );
        let body = submission(
            &page,
            "image_style_form",
            &[
                ("label", "Admin probe"),
                ("effect_1_type", "scale"),
                ("effect_1_width", "12"),
                ("output_format", "webp"),
                ("op", "Save style"),
            ],
        );
        let resp = post_as(app, &edit, body, &cookies).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let second = image_style::derivative_url(&name, &jpg).unwrap();
        assert_ne!(first, second, "the save gave the style a new version");
        let resp = get(app, &second).await;
        assert_eq!(header_of(&resp, header::CONTENT_TYPE), "image/webp");
        assert_eq!(
            image::load_from_memory(&bytes(resp).await).unwrap().width(),
            12
        );
        assert_eq!(get(app, &first).await.status(), StatusCode::FOUND);

        let delete = format!("/admin/config/image-styles/{name}/delete");
        let page = text(get_as(app, &delete, &cookies).await).await;
        let body = submission(&page, "image_style_delete_form", &[("op", "Delete")]);
        assert_eq!(
            post_as(app, &delete, body, &cookies).await.status(),
            StatusCode::SEE_OTHER
        );
        assert!(image_style::stored_style(&name).is_none());
        assert_eq!(get(app, &second).await.status(), StatusCode::NOT_FOUND);
    });
}

/// A set made, previewed, edited and deleted in the admin. Its edit page
/// shows the `<picture>` it emits for the newest image the account may see;
/// the live style preview draws that image through unsaved effects.
#[test]
fn a_set_is_managed_and_previewed_in_the_admin() {
    run_test(async {
        let app = ready();
        let (owner, cookies) = account(app, ADMIN).await;
        // The sample: an image this account uploaded.
        app.state
            .files()
            .upload(
                owner,
                "b478h-sample.png",
                "image/png",
                &picture_bytes(40, 20, image::ImageFormat::Png),
            )
            .await
            .expect("upload the sample");
        let name = unique("b478h_aset");
        {
            let name = name.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM image_set WHERE name = $1")
                    .bind(&name)
                    .execute(&app.db)
                    .await;
                let _ = image_style::reload(&app.db).await;
            });
        }
        let page = text(get_as(app, "/admin/config/image-styles/sets/add", &cookies).await).await;
        let body = submission(
            &page,
            "image_set_form",
            &[
                ("name", &name),
                ("label", "Admin set"),
                ("widths", "10, 20"),
                ("formats", "avif, original"),
                ("fallback_width", "20"),
                ("ratio", "1:1"),
                ("fit", "crop"),
                ("op", "Create set"),
            ],
        );
        let resp = post_as(app, "/admin/config/image-styles/sets/add", body, &cookies).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let stored = image_style::image_set(&name).expect("in the registry at once");
        assert_eq!(stored.widths, vec![10, 20]);

        let edit = format!("/admin/config/image-styles/sets/{name}/edit");
        let page = text(get_as(app, &edit, &cookies).await).await;
        assert!(
            page.contains("<picture><source type=\"image/avif\""),
            "{page}"
        );
        // The account's own upload is the sample, whatever others uploaded
        // since: a 1:1 crop of it, 20 wide.
        assert!(
            page.contains("width=\"20\" height=\"20\""),
            "a 1:1 crop: {page}"
        );
        assert!(
            page.contains("&lt;picture&gt;"),
            "the markup is shown as text"
        );

        let body = submission(
            &page,
            "image_set_form",
            &[
                ("label", "Admin set"),
                ("widths", "10"),
                ("formats", "original"),
                ("fallback_width", "10"),
                ("ratio", "original"),
                ("fit", "scale"),
                ("op", "Save set"),
            ],
        );
        assert_eq!(
            post_as(app, &edit, body, &cookies).await.status(),
            StatusCode::SEE_OTHER
        );
        assert_eq!(image_style::image_set(&name).unwrap().widths, vec![10]);

        // The live preview of unsaved effects, in the format they name.
        let effects = urlencoding::encode(
            r#"[{"type":"scale","width":10,"height":null,"output_format":"webp"}]"#,
        );
        let resp = get_as(
            app,
            &format!("/admin/config/image-styles/preview?effects={effects}"),
            &cookies,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(header_of(&resp, header::CONTENT_TYPE), "image/webp");
        assert_eq!(header_of(&resp, header::CACHE_CONTROL), "private, no-store");

        let delete = format!("/admin/config/image-styles/sets/{name}/delete");
        let page = text(get_as(app, &delete, &cookies).await).await;
        let body = submission(&page, "image_style_delete_form", &[("op", "Delete")]);
        assert_eq!(
            post_as(app, &delete, body, &cookies).await.status(),
            StatusCode::SEE_OTHER
        );
        assert!(image_style::image_set(&name).is_none());
    });
}

/// An address handed to the filter as text is read as the file store path
/// it names: an escaped one (`My%20Photo.jpg`) is decoded once, so every
/// derivative it emits reaches the original; an address outside the file
/// store is drawn as it is, never rewritten under `/files/styles/`.
#[test]
fn the_filter_reads_a_file_address_as_its_path() {
    run_test(async {
        let app = ready();
        let jpg = original(
            app,
            "My Photo.jpg",
            &picture_bytes(12, 9, image::ImageFormat::Jpeg),
        )
        .await;
        let set = unique("b478h_fset");
        store_set(app, &set, &[4, 6], &["webp", "original"]).await;
        let args =
            |pairs: &[(&str, &str)]| -> std::collections::HashMap<String, serde_json::Value> {
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
                    .collect()
            };
        let url = format!("/files/{}", image_style::encode_path(&jpg));
        assert!(url.contains("My%20Photo.jpg"), "{url}");
        let html = image_set::responsive_image(
            &serde_json::json!(url),
            &args(&[("alt", "A"), ("set", &set)]),
        );
        assert!(!html.contains("%2520"), "escaped once: {html}");
        let found = addresses(&html);
        assert!(found.len() >= 4, "{html}");
        for (address, kind) in found {
            let resp = get(app, &address).await;
            assert_eq!(resp.status(), StatusCode::OK, "{address}");
            let want = kind.unwrap_or_else(|| "image/jpeg".to_string());
            assert_eq!(header_of(&resp, header::CONTENT_TYPE), want, "{address}");
        }

        let elsewhere = image_set::responsive_image(
            &serde_json::json!("/static/b478h-photo.jpg"),
            &args(&[("alt", "A"), ("set", &set)]),
        );
        assert!(
            elsewhere.starts_with("<img src=\"/static/b478h-photo.jpg\""),
            "{elsewhere}"
        );
        assert!(!elsewhere.contains("styles"), "{elsewhere}");
    });
}

/// A tall original: each `w` descriptor the picture gives is the width of
/// the derivative its address serves, though the height limit (4096) keeps
/// the derivative narrower than the set's width.
#[test]
fn every_width_descriptor_is_the_width_served() {
    run_test(async {
        let app = ready();
        let png = original(
            app,
            "tall.png",
            &picture_bytes(200, 2000, image::ImageFormat::Png),
        )
        .await;
        let name = unique("b478h_tall");
        store_set(app, &name, &[1000], &["png"]).await;
        let set = image_set::resolve(Some(&name));
        assert_eq!(set.name, name);
        let file = image_set::PictureFile {
            path: &png,
            mime: "image/png",
            width: Some(200),
            height: Some(2000),
        };
        let picture = image_set::picture(&set, &file, "100vw");
        for candidate in picture.srcset.split(", ") {
            let (address, descriptor) = candidate.rsplit_once(' ').unwrap();
            let described: u32 = descriptor.trim_end_matches('w').parse().unwrap();
            let resp = get(app, address).await;
            assert_eq!(resp.status(), StatusCode::OK, "{address}");
            let made = image::load_from_memory(&bytes(resp).await).unwrap();
            assert_eq!(made.width(), described, "{candidate}");
            assert!(made.height() <= 4096);
            // The `<img>`'s size has the shape of what is served.
            let (w, h) = (picture.width.unwrap(), picture.height.unwrap());
            let skew = (f64::from(h) / f64::from(w))
                / (f64::from(made.height()) / f64::from(made.width()));
            assert!((0.98..1.02).contains(&skew), "{w}x{h} against {made:?}");
        }
    });
}

/// New bytes stored under a managed file's id (a config import replacing
/// an image) are what its derivative shows next, at the same address.
#[test]
fn a_replaced_original_serves_its_new_derivative() {
    use trovato_kernel::file::{FileStatus, MetadataChoice, StoreFile};
    run_test(async {
        let app = ready();
        let (owner, cookies) = account(app, ADMIN).await;
        let up = app
            .state
            .files()
            .upload(
                owner,
                "b478h-replaced.png",
                "image/png",
                &picture_bytes(40, 40, image::ImageFormat::Png),
            )
            .await
            .expect("upload");
        let path = up.uri.strip_prefix("local://").unwrap().to_string();
        {
            let path = path.clone();
            common::defer_cleanup(move || async move {
                let storage = app.state.files().storage();
                for dir in storage.stored_styles().await.unwrap_or_default() {
                    let _ = storage
                        .delete(&image_style::derivative_uri(&dir, &path))
                        .await;
                }
            });
        }
        let url = image_style::derivative_url("w8", &path).unwrap();
        let resp = get_as(app, &url, &cookies).await;
        assert_eq!(resp.status(), StatusCode::OK, "{url}");
        let made = image::load_from_memory(&bytes(resp).await).unwrap();
        assert_eq!((made.width(), made.height()), (8, 8));

        let stored = app
            .state
            .files()
            .store(StoreFile {
                id: up.id,
                owner_id: owner,
                filename: "b478h-replaced.png",
                mime_type: "image/png",
                data: &picture_bytes(40, 20, image::ImageFormat::Png),
                status: FileStatus::Temporary,
                tenant_id: None,
                metadata: MetadataChoice::SiteDefault,
            })
            .await
            .expect("replace the bytes");
        assert_eq!(stored.uri, up.uri, "the same file, at the same place");

        let resp = get_as(app, &url, &cookies).await;
        assert_eq!(resp.status(), StatusCode::OK, "{url}");
        let made = image::load_from_memory(&bytes(resp).await).unwrap();
        assert_eq!(
            (made.width(), made.height()),
            (8, 4),
            "made again from the new bytes"
        );
    });
}

/// A style with more effects than the form's first four slots (an imported
/// one) is edited with every effect it has: a label change keeps the chain.
#[test]
fn an_admin_edit_keeps_a_long_effect_chain() {
    run_test(async {
        let app = ready();
        let (_, cookies) = account(app, ADMIN).await;
        let name = unique("b478h_long");
        store_style(
            app,
            &name,
            serde_json::json!([
                { "type": "scale", "width": 30 },
                { "type": "crop", "width": 20, "height": 20 },
                { "type": "desaturate" },
                { "type": "scale", "width": 10 },
                { "type": "resize", "width": 8, "height": 6, "output_format": "png" },
            ]),
        )
        .await;
        let before = image_style::stored_style(&name)
            .unwrap()
            .parsed_effects()
            .unwrap();
        assert_eq!(before.len(), 5);

        let edit = format!("/admin/config/image-styles/{name}/edit");
        let page = text(get_as(app, &edit, &cookies).await).await;
        assert!(
            page.contains("name=\"effect_5_type\""),
            "the fifth effect has its slot"
        );
        let mut fields: Vec<(String, String)> = vec![
            ("label".into(), "Relabelled".into()),
            ("output_format".into(), "png".into()),
            ("op".into(), "Save style".into()),
        ];
        for (n, effect) in before.iter().enumerate() {
            let n = n + 1;
            let size = |v: Option<u32>| v.map(|v| v.to_string()).unwrap_or_default();
            fields.push((format!("effect_{n}_type"), effect.effect_type.clone()));
            fields.push((format!("effect_{n}_width"), size(effect.width)));
            fields.push((format!("effect_{n}_height"), size(effect.height)));
        }
        let pairs: Vec<(&str, &str)> = fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let body = submission(&page, "image_style_form", &pairs);
        let resp = post_as(app, &edit, body, &cookies).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let after = image_style::stored_style(&name).unwrap();
        assert_eq!(after.label, "Relabelled");
        assert_eq!(after.parsed_effects().unwrap(), before, "every effect kept");
    });
}

/// The page's first image is the first one a row shows: a first row with no
/// image passes it to the next. In a grid the second card's image is eager
/// and fetched first; in a gallery the second row's thumbnail is, drawn
/// through the `thumbnail` set with the cell's `sizes`. Every other image is
/// lazy.
#[test]
fn the_first_image_shown_is_eager_past_a_row_without_one() {
    run_test(async {
        let app = ready();
        let admin = trovato_kernel::tap::UserContext::administrator(
            Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let item_type = unique("b478h_photo");
        app.cleanup_content_type_on_exit(&item_type);
        let fields = vec![trovato_sdk::types::FieldDefinition::new(
            "field_image",
            trovato_sdk::types::FieldType::File,
        )];
        app.state
            .content_types()
            .replace(
                &item_type,
                "Priority probe",
                None,
                serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() }),
            )
            .await
            .unwrap();
        for n in 1..=3 {
            let image = if n == 1 {
                None
            } else {
                let up = app
                    .state
                    .files()
                    .upload(
                        Uuid::nil(),
                        &format!("b478h-priority-{n}.png"),
                        "image/png",
                        &picture_bytes(64, 48, image::ImageFormat::Png),
                    )
                    .await
                    .unwrap();
                let (store, id) = (app.state.files().clone(), up.id);
                common::defer_cleanup(move || async move {
                    let _ = store.delete(id).await;
                });
                Some(up.id.to_string())
            };
            let id = app
                .state
                .items()
                .create(
                    trovato_kernel::models::CreateItem {
                        item_type: item_type.clone(),
                        title: format!("Probe {n}"),
                        author_id: Uuid::nil(),
                        status: Some(1),
                        promote: Some(0),
                        sticky: Some(0),
                        fields: Some(match image {
                            Some(file) => serde_json::json!({ "field_image": file }),
                            None => serde_json::json!({}),
                        }),
                        stage_id: Some(trovato_kernel::models::stage::LIVE_STAGE_ID),
                        language: Some("en".to_string()),
                        log: None,
                    },
                    &admin,
                )
                .await
                .unwrap()
                .id;
            let items = std::sync::Arc::clone(app.state.items());
            let admin = admin.clone();
            common::defer_cleanup(move || async move {
                let _ = items.delete(id, &admin).await;
            });
        }

        for (spread, cell) in [
            (
                serde_json::json!({
                    "spread": { "name": "grid", "settings": { "columns": { "base": 1, "md": 3 } } },
                    "row": { "lens": "card" },
                }),
                "class=\"spread-grid__cell\"",
            ),
            (
                serde_json::json!({
                    "spread": { "name": "gallery", "settings": { "image_field": "field_image" } },
                    "row": { "lens": "card" },
                }),
                "class=\"spread-gallery__cell",
            ),
        ] {
            let query_id = unique("b478h_priority");
            let query = trovato_kernel::gather::GatherQuery {
                query_id: query_id.clone(),
                label: "Priority probe".to_string(),
                description: None,
                definition: trovato_kernel::gather::QueryDefinition {
                    base_table: "item".to_string(),
                    item_type: Some(item_type.clone()),
                    sorts: vec![trovato_kernel::gather::QuerySort {
                        as_listed: false,
                        table_alias: None,
                        field: "title".to_string(),
                        direction: trovato_kernel::gather::SortDirection::Asc,
                        nulls: None,
                    }],
                    ..Default::default()
                },
                display: trovato_kernel::gather::QueryDisplay {
                    format: trovato_kernel::gather::DisplayFormat::List,
                    items_per_page: Some(10),
                    layout: serde_json::from_value(spread).unwrap(),
                    ..Default::default()
                },
                plugin: "core".to_string(),
                created: 0,
                changed: 0,
            };
            {
                let gather = std::sync::Arc::clone(app.state.gather());
                let id = query_id.clone();
                common::defer_cleanup(move || async move {
                    let _ = gather.delete_query(&id).await;
                });
            }
            app.state.gather().register_query(query).await.unwrap();
            let resp = get(app, &format!("/gather/{query_id}")).await;
            assert_eq!(resp.status(), StatusCode::OK);
            let html = text(resp).await.replace("&#x2F;", "/");
            let cells: Vec<&str> = html.split(cell).skip(1).collect();
            assert_eq!(cells.len(), 3, "{html}");
            assert_eq!(
                html.matches("loading=\"eager\" fetchpriority=\"high\"")
                    .count(),
                1,
                "one image fetched first: {html}"
            );
            assert!(!cells[0].contains("<img"), "{}", cells[0]);
            assert!(
                cells[1].contains("loading=\"eager\" fetchpriority=\"high\""),
                "{}",
                cells[1]
            );
            assert!(
                cells[2].contains("loading=\"lazy\" decoding=\"async\""),
                "{}",
                cells[2]
            );
            for image in &cells[1..] {
                assert!(image.contains("<picture>"), "{image}");
                assert!(image.contains(" sizes=\""), "{image}");
            }
            if cell.contains("gallery") {
                assert!(
                    cells[1].contains("/files/styles/thumbnail_160_"),
                    "the thumbnail set: {}",
                    cells[1]
                );
            }
        }
    });
}

/// The style add screen and the `image_style_create` tool, given the same
/// style, store the same row; the tool refuses what the screen refuses.
#[test]
fn the_tool_and_the_screen_store_the_same_style() {
    run_test(async {
        let app = ready();
        let (admin, cookies) = account(app, ADMIN).await;
        let by_screen = unique("b478h_pscreen");
        let by_tool = unique("b478h_ptool");
        for name in [by_screen.clone(), by_tool.clone()] {
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM image_style WHERE name = $1")
                    .bind(&name)
                    .execute(&app.db)
                    .await;
                let _ = image_style::reload(&app.db).await;
            });
        }

        let page = text(get_as(app, "/admin/config/image-styles/add", &cookies).await).await;
        let body = submission(
            &page,
            "image_style_form",
            &[
                ("name", &by_screen),
                ("label", "Parity"),
                ("effect_1_type", "scale"),
                ("effect_1_width", "120"),
                ("effect_2_type", "desaturate"),
                ("output_format", "webp"),
                ("op", "Create style"),
            ],
        );
        let resp = post_as(app, "/admin/config/image-styles/add", body, &cookies).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);

        let token = common::tool_token(app, admin).await;
        let (status, out) = common::call_tool(
            app,
            &token,
            "image_style_create",
            serde_json::json!({
                "name": by_tool,
                "label": "Parity",
                "effects": [
                    { "type": "scale", "width": 120 },
                    { "type": "desaturate", "output_format": "webp" },
                ],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{out}");

        let screen = image_style::stored_style(&by_screen).expect("the screen's style");
        let tool = image_style::stored_style(&by_tool).expect("the tool's style");
        assert_eq!(screen.label, tool.label);
        assert_eq!(
            screen.parsed_effects().unwrap(),
            tool.parsed_effects().unwrap()
        );

        // A crop without its height is refused by both.
        let (status, out) = common::call_tool(
            app,
            &token,
            "image_style_update",
            serde_json::json!({
                "name": by_tool,
                "label": "Parity",
                "effects": [{ "type": "crop", "width": 10 }],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
        assert_eq!(
            image_style::stored_style(&by_tool)
                .unwrap()
                .parsed_effects()
                .unwrap(),
            screen.parsed_effects().unwrap(),
            "a refused update changes nothing"
        );
    });
}

/// The `background_turn` row the hosted sweep takes turns with is one for the
/// database, so the tests that move it take turns too.
static SWEEP_TURN: common::SiteLock = common::SiteLock::new("derivative_sweep_turn");

/// A directory store that remembers each style tree it was asked to list (`""`
/// for the network's), and refuses to list `broken`'s.
struct Listings {
    inner: trovato_kernel::file::LocalFileStorage,
    listed: std::sync::Mutex<Vec<String>>,
    broken: String,
}

impl Listings {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.listed.lock().unwrap())
    }
}

#[async_trait::async_trait]
impl FileStorage for Listings {
    async fn write(&self, uri: &str, data: &[u8]) -> anyhow::Result<()> {
        self.inner.write(uri, data).await
    }
    async fn read(&self, uri: &str) -> anyhow::Result<Vec<u8>> {
        self.inner.read(uri).await
    }
    async fn delete(&self, uri: &str) -> anyhow::Result<()> {
        self.inner.delete(uri).await
    }
    async fn exists(&self, uri: &str) -> anyhow::Result<bool> {
        self.inner.exists(uri).await
    }
    async fn stored_styles(&self) -> anyhow::Result<Vec<String>> {
        self.listed.lock().unwrap().push(String::new());
        self.inner.stored_styles().await
    }
    async fn stored_site_styles(&self, site: &str) -> anyhow::Result<Vec<String>> {
        self.listed.lock().unwrap().push(site.to_string());
        anyhow::ensure!(site != self.broken, "the bucket did not answer");
        self.inner.stored_site_styles(site).await
    }
    async fn delete_site_style(&self, site: &str, style: &str) -> anyhow::Result<()> {
        self.inner.delete_site_style(site, style).await
    }
    fn public_url(&self, uri: &str) -> String {
        self.inner.public_url(uri)
    }
    fn scheme(&self) -> &'static str {
        "local"
    }
    async fn check_usable(&self) -> anyhow::Result<()> {
        Ok(())
    }
    fn describe(&self) -> String {
        "listings".into()
    }
}

/// Give the sweep's turn back as it was found when the test ends.
async fn restore_sweep_turn(db: &sqlx::PgPool) {
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT cursor FROM background_turn WHERE resource = 'derivative_sweep'",
    )
    .fetch_optional(db)
    .await
    .unwrap();
    common::defer_cleanup(move || async move {
        let db = &ready().db;
        match found {
            Some(turn) => set_sweep_turn(db, turn).await,
            None => {
                sqlx::query("DELETE FROM background_turn WHERE resource = 'derivative_sweep'")
                    .execute(db)
                    .await
                    .unwrap();
            }
        }
    });
}

/// Put the sweep's turn at `after`: the next tree is the first one past it.
async fn set_sweep_turn(db: &sqlx::PgPool, after: Uuid) {
    sqlx::query(
        "INSERT INTO background_turn (resource, cursor) VALUES ('derivative_sweep', $1) \
         ON CONFLICT (resource) DO UPDATE SET cursor = EXCLUDED.cursor",
    )
    .bind(after)
    .execute(db)
    .await
    .unwrap();
}

/// On a hosted network a cron run lists one style tree, however many sites
/// there are, and the runs go round (BG178). Each listing is a request to the
/// bucket: one after another for every site, every minute, they were a third
/// of a second of each run with ten sites, and grew with every site.
///
/// The three sites here have neighbouring ids, so nothing another test makes
/// comes between them.
#[test]
fn a_hosted_sweep_lists_one_tree_a_run_and_goes_round() {
    run_test(async {
        SWEEP_TURN.hold().await;
        let app = ready();
        restore_sweep_turn(&app.db).await;
        let before_first = Uuid::from_u128(Uuid::now_v7().as_u128() & !0xff);
        let sites: Vec<Uuid> = (1..=3)
            .map(|n| Uuid::from_u128(before_first.as_u128() + n))
            .collect();
        let owner = Uuid::now_v7();
        let owned = sites.clone();
        common::defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM file_managed WHERE tenant_id = ANY($1)",
                "DELETE FROM tenant WHERE id = ANY($1)",
            ] {
                sqlx::query(sql)
                    .bind(&owned)
                    .execute(&app.db)
                    .await
                    .unwrap();
            }
            sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(owner)
                .execute(&app.db)
                .await
                .unwrap();
        });
        sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, 'x', $3)")
            .bind(owner)
            .bind(format!("sweep_{}", owner.simple()))
            .bind(format!("sweep_{}@example.test", owner.simple()))
            .execute(&app.db)
            .await
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(Listings {
            inner: trovato_kernel::file::LocalFileStorage::new(dir.path(), "/files"),
            listed: std::sync::Mutex::default(),
            broken: sites[1].simple().to_string(),
        });
        // A derivative of a style that no longer exists, in the last site's tree.
        let stale = format!(
            "local://{}/styles/bg178_gone.0123abcd/a.png",
            sites[2].simple()
        );
        for site in &sites {
            sqlx::query(
                "INSERT INTO tenant (id, name, machine_name, created) VALUES ($1, $2, $2, 0)",
            )
            .bind(site)
            .bind(format!("sweep-{}", site.simple()))
            .execute(&app.db)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO file_managed \
                     (id, owner_id, filename, uri, filemime, filesize, status, created, changed, tenant_id) \
                 VALUES ($1, $2, 'a.png', $3, 'image/png', 1, 1, 0, 0, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(owner)
            .bind(format!("local://{}/a.png", site.simple()))
            .bind(site)
            .execute(&app.db)
            .await
            .unwrap();
        }
        let files =
            trovato_kernel::file::FileService::new(app.db.clone(), store.clone()).with_hosted(true);
        store.inner.write(&stale, b"x").await.unwrap();

        set_sweep_turn(&app.db, before_first).await;
        let first = files.sweep_stale_derivatives().await;
        assert_eq!(
            store.take(),
            vec![sites[0].simple().to_string()],
            "one run lists one tree"
        );
        first.unwrap();

        // A tree that cannot be listed says so, and does not keep the turn.
        files.sweep_stale_derivatives().await.unwrap_err();
        assert_eq!(store.take(), vec![sites[1].simple().to_string()]);
        assert!(store.inner.exists(&stale).await.unwrap());
        assert_eq!(files.sweep_stale_derivatives().await.unwrap(), 1);
        assert_eq!(store.take(), vec![sites[2].simple().to_string()]);
        assert!(
            !store.inner.exists(&stale).await.unwrap(),
            "the old derivatives go on their site's turn"
        );

        // The network's own tree has its turn, in the main site's place.
        let main = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        set_sweep_turn(&app.db, Uuid::from_u128(main.as_u128() - 1)).await;
        files.sweep_stale_derivatives().await.unwrap();
        assert_eq!(store.take(), vec![String::new()]);

        // After the last tree comes the first.
        set_sweep_turn(&app.db, Uuid::max()).await;
        files.sweep_stale_derivatives().await.unwrap();
        assert_eq!(store.take().len(), 1, "the turn goes round");
    });
}

/// Taking the next turn reads a few rows, however many sites have no files and
/// however many files a site has (BG178): it runs in every cron run.
#[test]
fn the_next_sweep_turn_is_found_without_reading_every_site() {
    run_test(async {
        SWEEP_TURN.hold().await;
        let app = ready();
        // All of it in a transaction that is rolled back.
        let mut tx = app.db.begin().await.unwrap();
        let first = Uuid::from_u128(Uuid::now_v7().as_u128() & !0xffff_ffff);
        let id = |n: u128| Uuid::from_u128(first.as_u128() + n);
        let mut sites: Vec<Uuid> = (0..300).map(id).collect();
        let full = id(0x1000);
        sites.push(full);
        sqlx::query(
            "INSERT INTO tenant (id, name, machine_name, created) \
             SELECT id, 'sweep-' || id, 'sweep-' || id, 0 FROM unnest($1::uuid[]) id",
        )
        .bind(&sites)
        .execute(&mut *tx)
        .await
        .unwrap();
        let owner = Uuid::now_v7();
        sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, 'x', $2)")
            .bind(owner)
            .bind(format!("sweep_{}", owner.simple()))
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO file_managed \
                 (id, owner_id, filename, uri, filemime, filesize, status, created, changed, tenant_id) \
             SELECT gen_random_uuid(), $1, 'a.png', 'local://' || $2::uuid || '/' || n, \
                    'image/png', 1, 1, 0, 0, $2 FROM generate_series(1, 500) n",
        )
        .bind(owner)
        .bind(full)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO background_turn (resource, cursor) VALUES ('derivative_sweep', $1) \
             ON CONFLICT (resource) DO UPDATE SET cursor = EXCLUDED.cursor",
        )
        .bind(first)
        .execute(&mut *tx)
        .await
        .unwrap();
        // The tables are small here; a real install's are not.
        sqlx::query("SET LOCAL enable_seqscan = off")
            .execute(&mut *tx)
            .await
            .unwrap();
        let sql = trovato_kernel::file::service::NEXT_SWEEP_SQL;
        let plan: serde_json::Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN (ANALYZE, FORMAT JSON) {sql}"
        )))
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        // The turn it took: the one site with files, past 299 with none.
        let turn: Uuid = sqlx::query_scalar(
            "SELECT cursor FROM background_turn WHERE resource = 'derivative_sweep'",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(turn, full);

        let mut nodes = vec![plan[0]["Plan"].clone()];
        let mut read = 0.0;
        while let Some(node) = nodes.pop() {
            let of = |key: &str| node[key].as_f64().unwrap_or(0.0);
            if matches!(
                node["Relation Name"].as_str(),
                Some("tenant" | "file_managed")
            ) {
                read += (of("Actual Rows") + of("Rows Removed by Filter")) * of("Actual Loops");
            }
            nodes.extend(node["Plans"].as_array().cloned().unwrap_or_default());
        }
        assert!(read <= 4.0, "{read} rows read to find one site: {plan:#}");
    });
}
