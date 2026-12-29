#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Plugin `api` routes read the request headers they declare, set response
//! headers from a fixed list, and redirect (B489).
//!
//! Drives the real `plugins/test_plugin_api` wasm through the real router over
//! HTTP, like `plugin_api_test.rs`. Requires Postgres + Redis and the fixture
//! `.wasm` built into `plugins/test_plugin_api/`.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use common::TestApp;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;

const PLUGIN: &str = "test_plugin_api";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The shared app with the fixture enabled, disabled again once the calling
/// test is done so the setting does not leak into other test binaries.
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
        .expect("plugin api headers fixture app init thread panicked")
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

/// Everything logged while `future` runs.
async fn logged<F: std::future::Future>(future: F) -> (F::Output, String) {
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);
    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    common::scoped_subscribers_see_every_callsite();
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .finish();
    let output = future.with_subscriber(subscriber).await;
    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    (output, log)
}

/// A visitor's session cookies and a CSRF token minted for it.
async fn session() -> (String, String) {
    let response = app()
        .request(Request::get("/tpa/form").body(Body::empty()).unwrap())
        .await;
    let cookies = common::extract_cookies(&response);
    let html = text_body(response).await;
    let needle = r#"name="_token" value=""#;
    let start = html.find(needle).unwrap() + needle.len();
    let token = html[start..start + html[start..].find('"').unwrap()].to_string();
    (cookies, token)
}

/// The text of the page `cookies` get next, messages and all.
async fn next_page(cookies: &str) -> String {
    let response = app()
        .request_with_cookies(
            Request::get("/tpa/themed").body(Body::empty()).unwrap(),
            cookies,
        )
        .await;
    text_body(response).await
}

/// GET `path` with `headers`, answering the status and the plugin's echo of
/// the request headers it received.
async fn echoed(path: &str, headers: &[(&str, &str)]) -> (StatusCode, serde_json::Value) {
    let mut request = Request::get(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app().request(request.body(Body::empty()).unwrap()).await;
    let status = response.status();
    let body = text_body(response).await;
    (
        status,
        serde_json::from_str(&body).unwrap_or_else(|_| panic!("not JSON: {body}")),
    )
}

#[test]
fn a_route_receives_the_headers_it_declares_and_no_others() {
    common::run_test(async {
        let (status, echoed) = echoed(
            "/tpa/headers",
            &[
                ("Accept-Language", "it, en;q=0.5"),
                ("Stripe-Signature", "t=1,v1=abc"),
                ("X-Repeat", "a"),
                ("X-Repeat", "b"),
                ("X-Undeclared", "nope"),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            echoed,
            serde_json::json!({
                "accept-language": "it, en;q=0.5",
                "stripe-signature": "t=1,v1=abc",
                "x-repeat": "a, b",
            })
        );
    });
}

#[test]
fn a_route_declaring_nothing_receives_no_headers() {
    common::run_test(async {
        let (status, echoed) = echoed("/tpa/headers/none", &[("Accept-Language", "it")]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(echoed, serde_json::json!({}));
    });
}

#[test]
fn credential_headers_never_reach_a_plugin_and_are_refused_at_registration() {
    common::run_test(async {
        let app = app();
        let (cookies, _) = session().await;
        let response = app
            .request_with_cookies(
                Request::get("/tpa/headers/credentials")
                    .header(header::AUTHORIZATION, "Basic dXNlcjpwYXNz")
                    .header(header::PROXY_AUTHORIZATION, "Basic dXNlcjpwYXNz")
                    .header("X-Kept", "yes")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = text_body(response).await;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"x-kept": "yes"}),
            "only the one valid declared name arrives"
        );

        let menus: Vec<_> = app.state.menu_registry().all().cloned().collect();
        let (_, log) = logged(async {
            trovato_kernel::routes::plugin_api::build_plugin_api_router(&menus, 0)
        })
        .await;
        for refused in ["cookie", "authorization", "proxy-authorization", "bad name"] {
            assert!(
                log.lines().any(|line| line.contains(PLUGIN)
                    && line.contains("/tpa/headers/credentials")
                    && line.contains(&format!("header={refused}"))),
                "no warning naming {refused:?}: {log}"
            );
        }
    });
}

/// A page with no form opens no session, so the `cache-control` the plugin
/// asked for is served.
#[test]
fn a_response_serves_only_the_allowed_headers() {
    common::run_test(async {
        let response = app()
            .request(Request::get("/tpa/download").body(Body::empty()).unwrap())
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        assert_eq!(
            header_of(&headers, "content-disposition"),
            Some("attachment; filename=\"notes.csv\"")
        );
        assert_eq!(header_of(&headers, "etag"), Some("\"v1\""));
        assert_eq!(
            header_of(&headers, "cache-control"),
            Some("public, s-maxage=600")
        );
        assert_eq!(
            header_of(&headers, "content-type"),
            Some("text/csv; charset=utf-8")
        );
        assert!(headers.get(header::LOCATION).is_none());
        assert!(
            headers.get(header::LINK).is_none(),
            "a value with a newline"
        );
        assert!(
            headers
                .get_all(header::SET_COOKIE)
                .iter()
                .all(|c| !c.to_str().unwrap().starts_with("plugin=")),
            "{headers:?}"
        );
        assert_eq!(text_body(response).await, "slug,text\n");

        let response = app()
            .request(
                Request::get("/tpa/download?themed=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(header_of(response.headers(), "etag"), Some("\"v1\""));
        assert!(
            response
                .headers()
                .get(header::CONTENT_DISPOSITION)
                .is_none(),
            "a themed page is not a download"
        );
    });
}

/// The cache middleware keeps a plugin's own `cache-control` only on a
/// response no visitor's session or credentials went into.
#[test]
fn a_plugin_cache_control_survives_only_a_cookie_free_request() {
    common::run_test(async {
        let app = app();
        let router = axum::Router::new()
            .route(
                "/",
                axum::routing::get(|| async {
                    let mut response =
                        ([(header::CACHE_CONTROL, "public, s-maxage=600")], "page").into_response();
                    response
                        .extensions_mut()
                        .insert(trovato_kernel::middleware::PluginBody);
                    response
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                app.state.clone(),
                trovato_kernel::middleware::set_cache_headers,
            ));
        let session_cookie = format!("{}=abc", trovato_kernel::session::SESSION_COOKIE_NAME);
        for (name, value, expected) in [
            ("x-none", "", "public, s-maxage=600"),
            ("cookie", session_cookie.as_str(), "private, no-store"),
            ("authorization", "Bearer x", "private, no-store"),
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::get("/")
                        .header(name, value)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                header_of(response.headers(), "cache-control"),
                Some(expected),
                "with {name}"
            );
        }
    });
}

/// What the cache middleware sends for a plugin response carrying the given
/// `Cache-Control` lines (and `Vary`, if any) to an anonymous request: the
/// `Cache-Control` values and the `Vary` values, in order.
async fn plugin_cache_headers(
    method: &str,
    cache_control: &[&str],
    vary: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    let app = app();
    let lines: Vec<String> = cache_control.iter().map(|s| (*s).to_string()).collect();
    let vary = vary.map(str::to_string);
    let router = axum::Router::new()
        .route(
            "/",
            axum::routing::any(move || {
                let lines = lines.clone();
                let vary = vary.clone();
                async move {
                    let mut response = "page".into_response();
                    for line in &lines {
                        response.headers_mut().append(
                            header::CACHE_CONTROL,
                            header::HeaderValue::from_str(line).unwrap(),
                        );
                    }
                    if let Some(vary) = vary {
                        response
                            .headers_mut()
                            .insert(header::VARY, header::HeaderValue::from_str(&vary).unwrap());
                    }
                    response
                        .extensions_mut()
                        .insert(trovato_kernel::middleware::PluginBody);
                    response
                }
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            app.state.clone(),
            trovato_kernel::middleware::set_cache_headers,
        ));
    let response = router
        .oneshot(
            Request::builder()
                .method(method)
                .uri("/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let values = |name| {
        response
            .headers()
            .get_all(name)
            .iter()
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
            .collect::<Vec<_>>()
    };
    (values(header::CACHE_CONTROL), values(header::VARY))
}

/// A request whose method is not GET or HEAD is private, whatever a plugin
/// said (B400h).
#[test]
fn a_plugin_public_cache_control_on_a_post_is_private_no_store() {
    common::run_test(async {
        let (cache_control, _) =
            plugin_cache_headers("POST", &["public, s-maxage=600"], None).await;
        assert_eq!(cache_control, ["private, no-store"]);
    });
}

/// A plugin's contradicting directives are tightened: `private` beats
/// `public`, and `no-store` drops `public` and `s-maxage` (B400h).
#[test]
fn a_plugin_contradicting_cache_control_is_tightened() {
    common::run_test(async {
        let (cache_control, vary) = plugin_cache_headers("GET", &["public, private"], None).await;
        assert_eq!(cache_control, ["private"]);
        assert!(
            vary.is_empty(),
            "a private response needs no Vary: {vary:?}"
        );
        let (cache_control, _) =
            plugin_cache_headers("GET", &["public, no-store, s-maxage=600"], None).await;
        assert_eq!(cache_control, ["no-store"]);
    });
}

/// A malformed or unknown plugin directive is dropped, never passed through
/// (B400h).
#[test]
fn a_plugin_malformed_cache_control_directive_is_dropped() {
    common::run_test(async {
        let (cache_control, vary) =
            plugin_cache_headers("GET", &["public, s-maxage=6x0, foo=bar"], None).await;
        assert_eq!(cache_control, ["public"]);
        assert_eq!(vary, ["Cookie"]);
    });
}

/// Repeated `Cache-Control` lines are merged into one header: the smallest
/// `max-age` wins (B400h).
#[test]
fn repeated_plugin_cache_control_lines_merge_into_one() {
    common::run_test(async {
        let (cache_control, _) = plugin_cache_headers(
            "GET",
            &["public, max-age=600", "MAX-AGE=60, s-maxage=30"],
            None,
        )
        .await;
        assert_eq!(cache_control, ["public, max-age=60, s-maxage=30"]);
    });
}

/// A plugin response a shared cache may store gains `Vary: Cookie` once,
/// beside every dimension the plugin named (B400h).
#[test]
fn a_shared_cacheable_plugin_response_varies_on_cookie() {
    common::run_test(async {
        let (cache_control, vary) =
            plugin_cache_headers("GET", &["public, s-maxage=600"], Some("Accept-Language")).await;
        assert_eq!(cache_control, ["public, s-maxage=600"]);
        assert_eq!(vary, ["Accept-Language, Cookie"]);
        let (_, vary) =
            plugin_cache_headers("GET", &["s-maxage=600"], Some("cookie, Accept")).await;
        assert_eq!(vary, ["cookie, Accept"]);
    });
}

/// A comma inside a quoted value is part of that value: directives written
/// inside an unknown extension's quotes are not read as directives.
#[test]
fn directives_inside_a_quoted_value_are_not_read() {
    common::run_test(async {
        let (cache_control, vary) = plugin_cache_headers(
            "GET",
            &["x=\"a, public, s-maxage=600, b\", no-transform"],
            None,
        )
        .await;
        assert_eq!(cache_control, ["no-transform"]);
        assert_eq!(vary, ["Cookie"]);
    });
}

/// A qualified `private="field"` or `no-cache="field"` is kept as the
/// stricter unqualified directive, never dropped.
#[test]
fn a_qualified_private_is_kept_as_private() {
    common::run_test(async {
        let (cache_control, vary) = plugin_cache_headers(
            "GET",
            &["private=\"Content-Disposition, Set-Cookie\", s-maxage=600"],
            None,
        )
        .await;
        assert_eq!(cache_control, ["private, s-maxage=600"]);
        assert!(
            vary.is_empty(),
            "a private response needs no Vary: {vary:?}"
        );
        let (cache_control, _) =
            plugin_cache_headers("GET", &["public, no-cache=\"Set-Cookie\""], None).await;
        assert_eq!(cache_control, ["public, no-cache"]);
    });
}

/// A `Vary` value that is not ASCII keeps every dimension it names.
#[test]
fn a_vary_value_that_is_not_ascii_keeps_every_dimension() {
    common::run_test(async {
        let (_, vary) =
            plugin_cache_headers("GET", &["public"], Some("Origin, X-\u{e9}t\u{e9}")).await;
        assert_eq!(vary, ["Origin, X-\u{e9}t\u{e9}, Cookie"]);
    });
}

#[test]
fn a_redirect_answers_with_its_status_and_location() {
    common::run_test(async {
        for (query, status, location) in [
            ("to=/thanks", StatusCode::SEE_OTHER, "/thanks"),
            (
                "to=https://pay.example.com/c/1&status=302",
                StatusCode::FOUND,
                "https://pay.example.com/c/1",
            ),
        ] {
            let response = app()
                .request(
                    Request::get(format!("/tpa/redirect?{query}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            assert_eq!(response.status(), status, "{query}");
            assert_eq!(header_of(response.headers(), "location"), Some(location));
        }
    });
}

#[test]
fn an_unsafe_redirect_is_served_as_500_and_logged() {
    common::run_test(async {
        let (cookies, _) = session().await;
        for query in [
            "to=//evil.example",
            "to=javascript:alert(1)",
            "to=/%5Cevil.example",
            "to=ftp://x",
            "to=/thanks&status=200",
            "to=https%3A%2F%2Fpay.example.com%2Fc%2F1%3Fsession%3Ds3cr3t&status=200",
        ] {
            let (response, log) = logged(
                app().request_with_cookies(
                    Request::get(format!("/tpa/redirect?{query}"))
                        .body(Body::empty())
                        .unwrap(),
                    &cookies,
                ),
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::INTERNAL_SERVER_ERROR,
                "{query}"
            );
            assert!(response.headers().get(header::LOCATION).is_none());
            assert!(
                log.contains(PLUGIN) && log.contains("redirect"),
                "{query}: {log}"
            );
            assert!(
                !log.contains("s3cr3t"),
                "a location's query is not logged: {log}"
            );
        }
        let html = next_page(&cookies).await;
        assert!(
            !html.contains("Redirected."),
            "a refused redirect's message is not shown: {html}"
        );
    });
}

#[test]
fn a_checked_post_that_redirects_keeps_its_message_for_the_next_page() {
    common::run_test(async {
        let app = app();
        let (cookies, token) = session().await;

        let checkout = |body: String| {
            Request::post("/tpa/checkout")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap()
        };
        let response = app
            .request_with_cookies(checkout("amount=5".into()), &cookies)
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response.headers().get(header::LOCATION).is_none());

        let response = app
            .request_with_cookies(checkout(format!("_token={token}&amount=5")), &cookies)
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            header_of(response.headers(), "location"),
            Some("/tpa/themed")
        );

        let html = next_page(&cookies).await;
        assert!(html.contains("Payment started."), "{html}");
    });
}

/// A failed submission is answered with the page the form was served on,
/// which gets the headers that page's route declares, not the POST route's.
#[test]
fn a_form_shown_again_gets_the_headers_its_page_declares() {
    common::run_test(async {
        let response = app()
            .request(Request::get("/tpa/pipeline").body(Body::empty()).unwrap())
            .await;
        let cookies = common::extract_cookies(&response);
        let html = text_body(response).await;
        let hidden = |name: &str| {
            let needle = format!(r#"name="{name}" value=""#);
            let start = html.find(&needle).unwrap() + needle.len();
            html[start..start + html[start..].find('"').unwrap()].to_string()
        };
        let body = format!(
            "_token={}&_form_build_id={}&message=",
            hidden("_token"),
            hidden("_form_build_id")
        );
        let response = app()
            .request_with_cookies(
                Request::post("/tpa/pipeline")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header(header::ACCEPT_LANGUAGE, "it")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let html = text_body(response).await;
        assert!(html.contains(r#"data-accept-language="it""#), "{html}");
    });
}

/// A route that declares and sets no headers answers exactly as before.
#[test]
fn a_route_without_headers_is_served_as_before() {
    common::run_test(async {
        let response = app()
            .request(
                Request::get("/tpa/headers/none")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut names: Vec<&str> = response
            .headers()
            .keys()
            .map(|name| name.as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names,
            EXPECTED_NOTES_HEADER_NAMES,
            "{:?}",
            response.headers()
        );
        assert_eq!(
            header_of(response.headers(), "content-type"),
            Some("application/json")
        );
        assert_eq!(text_body(response).await, "{}");
    });
}

/// The header names served on an anonymous `GET /tpa/headers/none`. A page with no
/// form opens no session, so there is no cookie and no `no-store`.
const EXPECTED_NOTES_HEADER_NAMES: &[&str] = &[
    "content-length",
    "content-security-policy",
    "content-type",
    "permissions-policy",
    "referrer-policy",
    "server-timing",
    "x-content-type-options",
    "x-frame-options",
];
