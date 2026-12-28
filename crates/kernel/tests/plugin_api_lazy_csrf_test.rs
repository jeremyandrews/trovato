#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A plugin page mints a CSRF token only when it uses one (B549).
//!
//! Drives the real `plugins/test_plugin_api` wasm through the full router over
//! HTTP. Requires Postgres + Redis and the fixture `.wasm`.

mod common;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::Response;
use common::TestApp;

const PLUGIN: &str = "test_plugin_api";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The shared app with the fixture enabled, disabled again once the calling
/// test is done.
fn app() -> &'static TestApp {
    common::defer_cleanup(|| async {
        let app = APP.get().expect("app was built");
        common::plugin_turns::switch_plugins_off(&app.db, &[PLUGIN]).await;
    });
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns(
                &[PLUGIN],
                build_app(),
            ))
        })
        .join()
        .expect("lazy csrf fixture app init thread panicked")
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
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
    pool.close().await;
    TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await
}

async fn text_body(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 2_000_000)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn header_of<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).map(|v| v.to_str().unwrap())
}

/// The text between `start` and the next `end` in `html`.
fn between<'a>(html: &'a str, start: &str, end: &str) -> &'a str {
    let from = html
        .find(start)
        .unwrap_or_else(|| panic!("no {start} in: {html}"))
        + start.len();
    &html[from..from + html[from..].find(end).unwrap()]
}

async fn get(app: &TestApp, path: &str, cookies: &str) -> Response {
    app.request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await
}

/// POST `body` form-encoded to `path`.
async fn post(app: &TestApp, path: &str, cookies: &str, body: String) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    (response.status(), text_body(response).await)
}

/// Post `token` to the fixture's plain form and return the status.
async fn post_token(app: &TestApp, cookies: &str, token: &str) -> StatusCode {
    let (status, _) = post(
        app,
        "/tpa/form",
        cookies,
        format!("_token={token}&message=x"),
    )
    .await;
    status
}

#[test]
fn a_page_with_no_form_creates_no_session_and_stays_publicly_cacheable() {
    common::run_test(async {
        let response = get(app(), "/tpa/download", "").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        assert_eq!(
            header_of(response.headers(), "cache-control"),
            Some("public, s-maxage=600")
        );
    });
}

#[test]
fn a_form_page_gets_a_real_single_use_token() {
    common::run_test(async {
        let app = app();
        let response = get(app, "/tpa/form", "").await;
        let cookies = common::extract_cookies(&response);
        assert!(!cookies.is_empty(), "a form page opens the session");
        let token =
            between(&text_body(response).await, r#"name="_token" value=""#, "\"").to_string();

        assert_eq!(post_token(app, &cookies, &token).await, StatusCode::OK);
        assert_eq!(
            post_token(app, &cookies, &token).await,
            StatusCode::FORBIDDEN,
            "single use"
        );
    });
}

#[test]
fn every_occurrence_is_replaced_by_one_token_and_the_stand_in_never_reaches_the_visitor() {
    common::run_test(async {
        let app = app();
        let response = get(app, "/tpa/stand-in", "").await;
        let cookies = common::extract_cookies(&response);
        // The fixture also copies the stand in into a header, which is left alone.
        let stand_in = header_of(response.headers(), "etag").unwrap().to_string();
        let body = text_body(response).await;

        assert!(!body.contains(&stand_in), "{body}");
        let first = between(&body, "first=[", "]");
        assert_eq!(first, between(&body, "second=[", "]"));
        assert_eq!(first.len(), stand_in.len());
        assert_eq!(post_token(app, &cookies, first).await, StatusCode::OK);
        assert_eq!(
            post_token(app, &cookies, &stand_in).await,
            StatusCode::FORBIDDEN
        );
    });
}

#[test]
fn a_stand_in_in_a_themed_title_is_replaced() {
    common::run_test(async {
        let app = app();
        let response = get(app, "/tpa/stand-in?themed=1", "").await;
        let cookies = common::extract_cookies(&response);
        let stand_in = header_of(response.headers(), "etag").unwrap().to_string();
        let html = text_body(response).await;

        assert!(!html.contains(&stand_in), "{html}");
        assert!(!cookies.is_empty(), "the title took a token");
    });
}

#[test]
fn a_failed_form_post_shows_the_form_again_with_a_fresh_valid_token() {
    common::run_test(async {
        let app = app();
        let response = get(app, "/tpa/pipeline", "").await;
        let cookies = common::extract_cookies(&response);
        let html = text_body(response).await;
        let token = between(&html, r#"name="_token" value=""#, "\"");
        let build_id = between(&html, r#"name="_form_build_id" value=""#, "\"");

        let (status, html) = post(
            app,
            "/tpa/pipeline",
            &cookies,
            format!("_token={token}&_form_build_id={build_id}&message=+&mood=loud"),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{html}");
        assert_eq!(
            post_token(app, &cookies, between(&html, "data-token=\"", "\"")).await,
            StatusCode::OK
        );
    });
}

#[test]
fn a_bearer_request_mints_nothing_and_gets_an_empty_token() {
    common::run_test(async {
        let app = app();
        let name = common::username("lazycsrf");
        app.create_test_user(
            &name,
            "correct-horse-battery-staple",
            &format!("{name}@test.local"),
        )
        .await;
        let user = common::user_id_of(app, &name).await;
        common::defer_cleanup(move || async move {
            let app = APP.get().expect("app was built");
            sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(user)
                .execute(&app.db)
                .await
                .ok();
        });
        let (_, raw) = trovato_kernel::models::api_token::ApiToken::create(
            &app.db,
            user,
            "lazy",
            &trovato_kernel::auth_scope::TokenGrant::full(),
        )
        .await
        .expect("mint api token");

        let response = app
            .request(
                Request::get("/tpa/stand-in")
                    .header(header::AUTHORIZATION, format!("Bearer {raw}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        assert_eq!(
            text_body(response).await,
            "first=[] second=[]",
            "nothing to substitute"
        );
    });
}

#[test]
fn a_signed_in_user_posts_a_form_page_end_to_end() {
    common::run_test(async {
        let app = app();
        let name = common::username("lazycsrf");
        let cookies = app
            .create_and_login_user(
                &name,
                "correct-horse-battery-staple",
                &format!("{name}@test.local"),
            )
            .await;
        let user = common::user_id_of(app, &name).await;
        common::defer_cleanup(move || async move {
            let app = APP.get().expect("app was built");
            sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(user)
                .execute(&app.db)
                .await
                .ok();
        });

        let html = text_body(get(app, "/tpa/form", &cookies).await).await;
        let token = between(&html, r#"name="_token" value=""#, "\"");
        assert_eq!(post_token(app, &cookies, token).await, StatusCode::OK);
    });
}
