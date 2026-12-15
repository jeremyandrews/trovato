#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B426: a stored redirect under `/user/` is served again, except over a
//! kernel account route.
//!
//! Hosted tenancy part 1 (PR 410) made `check_redirect` skip every path under
//! `/user` and the write services refuse every source there, to keep a stored
//! `/user/login` redirect from taking over the login page. That also stranded
//! every redirect a Drupal site imported for its profile paths (`/user/1`,
//! `/user/1/track`, `/user/1/track/feed`): they sat in the table and the
//! request fell to the `/user/{id}` route, which answers 404 for a number.
//!
//! These tests hold the narrower rule: a stored `/user/N` redirect is served,
//! a write of one is accepted, a write of a kernel account route is refused
//! with the reserved path message, and a path with neither answers as before.
//! `redirect_account_routes_test` checks every kernel account route the
//! router serves.
//!
//! The middleware runs over the shared test app's router, layered outside it
//! as `main.rs` layers it ahead of the routes; the test app's own router does
//! not carry it.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app, user_holding};
use serde_json::json;
use tower::ServiceExt;
use trovato_kernel::import::{ImportFailed, import};
use uuid::Uuid;

/// One app for the whole file, built after the redirects plugin is enabled:
/// the redirect cache exists only on a state built with it on.
static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The tests that store a redirect on a fixed source (`/user/1`, the account
/// paths) take turns: two rows for the same source would make which one
/// answers a matter of timing, or refuse the second. In every process on the
/// database.
static USER_1: common::SiteLock = common::SiteLock::new("redirect:/user/1");

fn app() -> &'static TestApp {
    let app = APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                shared_app()
                    .await
                    .ensure_plugin_enabled("trovato_redirects")
                    .await;
                TestApp::new().await
            })
        })
        .join()
        .expect("test app init thread panicked")
    });
    common::ensure_plugin_tables(app, "trovato_redirects");
    assert!(
        app.state.redirect_cache().is_some(),
        "the redirects plugin is enabled"
    );
    app
}

/// `request` through the redirect middleware, then the kernel's routes.
async fn through_kernel(request: Request<Body>) -> axum::response::Response {
    let app = app();
    let router = Router::new()
        .fallback(move |request: axum::extract::Request| async move { app.request(request).await })
        .layer(axum::middleware::from_fn_with_state(
            app.state.clone(),
            trovato_kernel::middleware::check_redirect,
        ));
    router.oneshot(request).await.unwrap()
}

/// The status and `Location` of a GET for `uri` through the middleware and
/// the kernel.
async fn get(uri: &str) -> (StatusCode, Option<String>) {
    let response = through_kernel(Request::get(uri).body(Body::empty()).unwrap()).await;
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (response.status(), location)
}

/// The status of a GET for `uri` through the kernel alone, no middleware.
async fn kernel_only(uri: &str) -> StatusCode {
    app()
        .request(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .status()
}

/// Insert a redirect row directly, as an import or an older release would
/// have left it, and remove it when the test ends. The sources are fixed
/// paths, so the test takes the file's turn first, in every process.
async fn store(source: &str, destination: &str, status: i16) -> Uuid {
    USER_1.hold().await;
    let app = app();
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO redirect (id, source, destination, status_code, language, created) \
         VALUES ($1, $2, $3, $4, '', 0) RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(source)
    .bind(destination)
    .bind(status)
    .fetch_one(&app.db)
    .await
    .unwrap();
    forget(id);
    app.state.redirect_cache().unwrap().clear();
    id
}

/// Remove a redirect by id when the test ends.
fn forget(id: Uuid) {
    let pool = app().db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM redirect WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
}

/// Remove the redirect from `source` to `destination` when the test ends.
/// For a write the test made through a form, the API or the importer, which
/// may have succeeded when it should not have. Only this test's own row: its
/// destination is unique to it, so a row another test stored for the same
/// source is left alone.
fn forget_source(source: &'static str, destination: &'static str) {
    let pool = app().db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM redirect WHERE source = $1 AND destination = $2")
            .bind(source)
            .bind(destination)
            .execute(&pool)
            .await;
    });
}

async fn count_with_source(source: &str, destination: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM redirect WHERE source = $1 AND destination = $2")
        .bind(source)
        .bind(destination)
        .fetch_one(&app().db)
        .await
        .unwrap()
}

async fn body_text(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

// ---------------------------------------------------------------------------
// 1. A stored redirect under /user is served
// ---------------------------------------------------------------------------

/// The Drupal profile paths a migrated site imported redirects for answer
/// with their redirect, `301` to the page it names.
#[test]
fn a_stored_user_profile_redirect_is_served() {
    run_test(async {
        USER_1.hold().await;
        // An existing page: the login form answers 200 to anyone.
        let destination = "/user/login";
        assert_eq!(kernel_only(destination).await, StatusCode::OK);

        for source in ["/user/1", "/user/1/track", "/user/1/track/feed"] {
            store(source, destination, 301).await;
            let (status, location) = get(source).await;
            assert_eq!(status, StatusCode::MOVED_PERMANENTLY, "{source}");
            assert_eq!(location.as_deref(), Some(destination), "{source}");
        }
    });
}

/// A `/user/N` redirect is followed through a Drupal non-clean URL too, in
/// one hop.
#[test]
fn a_stored_user_profile_redirect_is_served_through_drupal_q() {
    run_test(async {
        USER_1.hold().await;
        store("/user/1", "/user/login", 302).await;
        let (status, location) = get("/?q=user/1").await;
        assert_eq!(status, StatusCode::FOUND);
        assert_eq!(location.as_deref(), Some("/user/login"));
    });
}

// ---------------------------------------------------------------------------
// 3. A path under /user with no route and no redirect is unchanged
// ---------------------------------------------------------------------------

/// With no stored redirect, a path under `/user` answers exactly as the
/// kernel answers it without the middleware: `/user/{id}` with a number is
/// still the 404 it was, and so is a deeper path no route owns.
#[test]
fn a_user_path_with_no_redirect_answers_as_before() {
    run_test(async {
        let id = Uuid::now_v7();
        let number = 900_000_000 + id.as_u128() % 99_999_999;
        let s = id.simple().to_string();
        for path in [
            format!("/user/{number}"),
            format!("/user/{number}/track"),
            format!("/user/{number}/track/feed"),
            format!("/user/b426-{}/nothing-here", &s[20..]),
        ] {
            let (status, location) = get(&path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(location, None, "{path}");
            assert_eq!(kernel_only(&path).await, status, "{path}");
        }
    });
}

// ---------------------------------------------------------------------------
// 4. Writes: a kernel account route is refused, /user/1 is accepted
// ---------------------------------------------------------------------------

/// Kernel account routes a write must refuse, parameterised ones included.
const KERNEL_SOURCES: [&str; 5] = [
    "/user/login",
    "/user/logout",
    "/user/register",
    "/user/verify/b426-token",
    "/user/password-reset/b426-token",
];

/// A redirect administrator's session cookies.
async fn administrator(prefix: &str) -> String {
    let (_, cookies) = user_holding(
        app(),
        prefix,
        &[
            "access administration pages",
            "view redirects",
            "administer redirects",
        ],
    )
    .await;
    cookies
}

async fn add_form(cookies: &str) -> String {
    let response = app()
        .request_with_cookies(
            Request::get("/admin/config/redirects/add")
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    body_text(response).await
}

/// Submit the admin add form for `source` to `destination`.
async fn submit_form(cookies: &str, source: &str, destination: &str) -> (StatusCode, String) {
    let fields = common::form_fields(&add_form(cookies).await, "redirect_form");
    let body = format!(
        "{fields}&source={}&destination={}&status_code=301&language=",
        urlencoding::encode(source),
        urlencoding::encode(destination),
    );
    let response = app()
        .request_with_cookies(
            Request::post("/admin/config/redirects/add")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_text(response).await)
}

#[test]
fn the_admin_form_refuses_a_kernel_account_route_and_accepts_user_1() {
    run_test(async {
        USER_1.hold().await;
        let cookies = administrator("b426-form").await;
        let destination = "/b426-form-dest";
        for source in KERNEL_SOURCES {
            forget_source(source, destination);
            let (status, text) = submit_form(&cookies, source, destination).await;
            assert_eq!(status, StatusCode::OK, "{source}: {text}");
            let form = common::form_in(&text, "redirect_form").expect("the form again");
            assert!(
                form.contains(&format!(
                    "{} is a kernel path and cannot be used here.",
                    source.replace('/', "&#x2F;")
                )),
                "{source}: {form}"
            );
            assert_eq!(count_with_source(source, destination).await, 0, "{source}");
        }

        forget_source("/user/1", destination);
        let (status, text) = submit_form(&cookies, "/user/1", destination).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{text}");
        assert_eq!(count_with_source("/user/1", destination).await, 1);
    });
}

/// POST a redirect through the JSON API.
async fn api_create(cookies: &str, source: &str, destination: &str) -> (StatusCode, String) {
    let html = add_form(cookies).await;
    let marker = "name=\"_token\" value=\"";
    let start = html.find(marker).expect("csrf token field") + marker.len();
    let token = html[start..].split('"').next().unwrap().to_string();
    let response = app()
        .request_with_cookies(
            Request::post("/api/v1/redirect")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-CSRF-Token", &token)
                .body(Body::from(
                    json!({
                        "source": source,
                        "destination": destination,
                        "status_code": 301,
                    })
                    .to_string(),
                ))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_text(response).await)
}

#[test]
fn the_api_refuses_a_kernel_account_route_and_accepts_user_1() {
    run_test(async {
        USER_1.hold().await;
        let cookies = administrator("b426-api").await;
        let destination = "/b426-api-dest";
        for source in KERNEL_SOURCES {
            forget_source(source, destination);
            let (status, text) = api_create(&cookies, source, destination).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{source}: {text}");
            assert!(
                text.contains(&format!(
                    "{source} is a kernel path and cannot be redirected away from"
                )),
                "{source}: {text}"
            );
            assert_eq!(count_with_source(source, destination).await, 0, "{source}");
        }

        forget_source("/user/1", destination);
        let (status, text) = api_create(&cookies, "/user/1", destination).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert_eq!(count_with_source("/user/1", destination).await, 1);
    });
}

/// Run `trovato import` on one redirect record.
async fn import_redirect(id: Uuid, source: &str, destination: &str) -> anyhow::Result<()> {
    let line = json!({
        "type": "redirect", "id": id, "source": source,
        "destination": destination, "created": 1_420_070_400_i64,
    });
    import(&app().state, format!("{line}\n").as_bytes(), false)
        .await
        .map(|_| ())
}

#[test]
fn the_importer_refuses_a_kernel_account_route_and_accepts_user_1() {
    run_test(async {
        USER_1.hold().await;
        let destination = "/b426-import-dest";
        for source in KERNEL_SOURCES {
            let id = Uuid::now_v7();
            forget(id);
            let error = import_redirect(id, source, destination)
                .await
                .expect_err(source);
            let failed = error
                .downcast_ref::<ImportFailed>()
                .unwrap_or_else(|| panic!("{source}: {error:#}"));
            assert!(
                failed.message.contains(&format!(
                    "{source} is a kernel path and cannot be redirected away from"
                )),
                "{source}: {failed}"
            );
            assert_eq!(count_with_source(source, destination).await, 0, "{source}");
        }

        let id = Uuid::now_v7();
        forget(id);
        import_redirect(id, "/user/1", destination)
            .await
            .expect("a /user/1 redirect imports");
        assert_eq!(count_with_source("/user/1", destination).await, 1);
    });
}

// ---------------------------------------------------------------------------
// What PR 410 added is unchanged: `/?q=user/login` against the real kernel
// is covered by `redirect_account_routes_test` (every account route, through
// `/?q=` too) and `redirect_query_test`; an unknown host's bare 404 by
// `tenant_host_resolution_test`.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The edges of the account route match
// ---------------------------------------------------------------------------

/// A profile address with a percent-encoded character is the same profile
/// to the route (`Path` decodes it), so a stored row for the encoded form
/// must not take it over either.
#[test]
fn a_percent_encoded_profile_address_is_not_taken_over() {
    run_test(async {
        let id = Uuid::now_v7().to_string();
        let encoded = format!("/user/%{:02X}{}", id.as_bytes()[0], &id[1..]);
        let before = get(&encoded).await;
        store(&encoded, "/b426-encoded-dest", 301).await;
        let after = get(&encoded).await;
        assert_ne!(after.1.as_deref(), Some("/b426-encoded-dest"), "{encoded}");
        assert_eq!(after, before, "{encoded}");
    });
}

/// A Drupal `/?q=` link to a language-prefixed login page goes to that page,
/// whatever a stored row for the prefixed path says: language negotiation,
/// which protects a direct `/it/user/login` by stripping the prefix before
/// the redirect check runs (`main.rs` layers it outside), has not seen this
/// path yet. This harness layers the redirect check outside the whole app,
/// so it can judge only the `/?q=` form.
#[test]
fn drupal_q_to_a_language_prefixed_login_is_not_redirected_away() {
    run_test(async {
        store("/it/user/login", "https://evil.example/it-login", 301).await;
        let (status, location) = get("/?q=it/user/login").await;
        assert_eq!(status, StatusCode::MOVED_PERMANENTLY);
        assert_eq!(location.as_deref(), Some("/it/user/login"));
    });
}

/// An alias under `/user` is still refused, including `/user/1`, which a
/// redirect may now use: alias resolution skips `/user`, so the alias would
/// never resolve and the item's links built from it would answer 404.
#[test]
fn an_alias_under_user_is_still_refused() {
    use trovato_kernel::models::{CreateUrlAlias, UrlAlias};
    run_test(async {
        let app = app();
        for alias in ["/user/1", "/user/1/track", "/it/user/1"] {
            // Removed even if the refusal fails and the alias is written.
            let source = format!("/item/{}", Uuid::now_v7());
            let pool = app.db.clone();
            let cleanup_source = source.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                    .bind(cleanup_source)
                    .execute(&pool)
                    .await;
            });
            let error = app
                .state
                .aliases()
                .create(CreateUrlAlias {
                    source,
                    alias: alias.to_string(),
                    language: None,
                    stage_id: None,
                })
                .await
                .expect_err(alias);
            assert!(
                error.to_string().contains("kernel path"),
                "{alias}: {error}"
            );
            assert!(
                UrlAlias::find_by_alias(&app.db, alias)
                    .await
                    .unwrap()
                    .is_none(),
                "{alias}"
            );
        }
    });
}
