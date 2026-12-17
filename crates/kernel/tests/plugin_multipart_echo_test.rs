#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A multipart post to a plugin route hands the plugin every value of a
//! repeated non file field (B344).
//!
//! The fixture `test_multipart_echo` answers a POST with the fields and files
//! it received. The reader used to keep one value per name, so a form that
//! carried a multi value control beside a file lost all but the last value.
//!
//! Requires Postgres, Redis and the fixture's `.wasm` (built by CI before the
//! test job).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::TestApp;
use uuid::Uuid;

const PLUGIN: &str = "test_multipart_echo";

/// Held while the fixture plugin is enabled for an app to load it, so two
/// runs of this binary never disable it under each other.
const FIXTURE_LOCK: i64 = 0x_B344_0000_0001;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("multipart echo app init thread panicked")
    })
}

/// Enable the fixture, build an app that loads it, and disable it again so no
/// other app built later loads it.
async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::PgPool::connect(&database_url)
        .await
        .expect("connect for fixture setup");
    let mut lock = pool.begin().await.expect("begin fixture lock");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(FIXTURE_LOCK)
        .execute(&mut *lock)
        .await
        .expect("take the fixture lock");
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));

    let app = TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await;

    sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
        .bind(PLUGIN)
        .execute(&pool)
        .await
        .expect("disable the fixture plugin");
    lock.commit().await.expect("release the fixture lock");
    pool.close().await;
    app
}

fn small_png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([x as u8 * 30, y as u8 * 30, 90]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A multipart body: the text fields in order, then one file part.
fn multipart_body(boundary: &str, data: &[u8], text_fields: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in text_fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"logo.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// Read a fresh CSRF token for a logged-in session off the login page.
async fn csrf_token(app: &TestApp, cookies: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get("/user/login").body(Body::empty()).unwrap(),
            cookies,
        )
        .await;
    let bytes = axum::body::to_bytes(response.into_body(), 2_000_000)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&bytes);
    let pos = html
        .find("name=\"_token\"")
        .or_else(|| html.find("name=\"csrf_token\""))
        .expect("a CSRF token on the login page");
    let start = pos + html[pos..].find("value=\"").expect("a token value") + 7;
    let end = start + html[start..].find('"').expect("a closing quote");
    html[start..end].to_string()
}

/// A repeated non file field reaches the plugin as every value in arrival
/// order, next to the file; a single field stays a string, and a `[]` name is
/// an array even once.
#[test]
fn a_multipart_post_hands_the_plugin_every_value_of_a_repeated_field() {
    common::run_test(async {
        let app = app();
        // A name of its own: the suite runs twice against one database and
        // two processes of this binary may run at once.
        let name = format!("b344echo{}", Uuid::now_v7().simple());
        let cookies = app
            .create_and_login_admin(
                &name,
                "correct-horse-battery-staple",
                &format!("{name}@test.local"),
            )
            .await;
        let db = app.db.clone();
        let user = name.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(&user)
                .execute(&db)
                .await;
        });
        let token = csrf_token(app, &cookies).await;

        let png = small_png();
        let boundary = "----B344EchoBoundary";
        let body = multipart_body(
            boundary,
            &png,
            &[
                ("tag", "a"),
                ("tag", "b"),
                ("title", "x"),
                ("tag", "c"),
                ("opts[]", "only"),
            ],
        );
        let response = app
            .request_with_cookies(
                Request::post("/tme/echo")
                    .header(
                        header::CONTENT_TYPE,
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .header("X-CSRF-Token", &token)
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 2_000_000)
            .await
            .unwrap();
        let echoed: serde_json::Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&bytes)));
        assert_eq!(status, StatusCode::OK, "{echoed}");
        assert_eq!(echoed["fields"]["tag"], serde_json::json!(["a", "b", "c"]));
        assert_eq!(echoed["fields"]["title"], "x", "{echoed}");
        assert_eq!(echoed["fields"]["opts[]"], serde_json::json!(["only"]));
        assert_eq!(echoed["files"][0]["filename"], "logo.png", "{echoed}");
        assert_eq!(echoed["files"][0]["size"], png.len() as i64, "{echoed}");

        if let Some(id) = echoed["files"][0]["id"]
            .as_str()
            .and_then(|s| s.parse::<Uuid>().ok())
        {
            let files = app.state.files().clone();
            common::defer_cleanup(move || async move {
                let _ = files.delete(id).await;
            });
        }
    });
}
