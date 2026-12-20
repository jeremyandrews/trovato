#![allow(clippy::unwrap_used, clippy::expect_used)]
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
        std::thread::spawn(move || handle.block_on(build_app()))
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
    let app = app();
    common::ensure_plugin_tables(app, IMAGE_STYLES);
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

async fn body(resp: axum::response::Response) -> Vec<u8> {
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
            let bytes = body(resp).await;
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
        let made = image::load_from_memory(&body(resp).await).unwrap();
        assert_eq!(made.width(), 4);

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
        let made = image::load_from_memory(&body(resp).await).unwrap();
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
        let made = image::load_from_memory(&body(resp).await).unwrap();
        assert_eq!(made.width(), 6);

        // The sweep removes the first version's directory and keeps the
        // current one.
        let storage = app.state.files().storage();
        let old_dir = first.split('/').nth(3).unwrap().to_string();
        let new_dir = second.split('/').nth(3).unwrap().to_string();
        assert!(storage.stored_styles().await.unwrap().contains(&old_dir));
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
                let bytes = body(resp).await;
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
