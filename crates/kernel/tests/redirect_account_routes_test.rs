#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B426: no stored redirect takes over a kernel account route.
//!
//! Every kernel route under `/user` comes from the one definition the router
//! is built from (`routes::account`), so this walks that definition rather
//! than a list of its own: a route added there is checked here with no edit.
//! For each, a redirect row with exactly that source, inserted straight into
//! the table as an import or an older release could have left it, must not
//! change what the request answers, whatever its status code, asked for
//! directly or through a Drupal `/?q=`.
//!
//! The middleware runs over the shared test app's router, layered outside it
//! as `main.rs` layers it ahead of the routes.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use tower::ServiceExt;
use trovato_kernel::routes::account::{Param, account_routes};
use uuid::Uuid;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// One app for the file, built after the redirects plugin is enabled: the
/// redirect cache exists only on a state built with it on.
fn app() -> &'static TestApp {
    let app = APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                shared_app()
                    .await
                    .ensure_plugin_enabled("trovato_redirects")
                    .await;
                let app = TestApp::new().await;
                // Plugins whose routes sit under `/user` in the definition,
                // on here so every route it lists is served. OAuth2 is off on
                // a fresh install, and it owns `/user/connected-apps`.
                app.state.set_plugin_enabled("trovato_oidc_login", true);
                app.state.set_plugin_enabled("trovato_oauth2", true);
                app
            })
        })
        .join()
        .expect("test app init thread panicked")
    });
    common::ensure_plugin_tables(app, "trovato_redirects");
    assert!(app.state.redirect_cache().is_some());
    app
}

/// The status and `Location` of a GET for `uri`, through the redirect
/// middleware and then the kernel's routes.
async fn get(uri: &str) -> (StatusCode, Option<String>) {
    let app = app();
    let router = Router::new()
        .fallback(move |request: axum::extract::Request| async move { app.request(request).await })
        .layer(axum::middleware::from_fn_with_state(
            app.state.clone(),
            trovato_kernel::middleware::check_redirect,
        ));
    let response = router
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (response.status(), location)
}

/// A concrete path for a route pattern: each `{param}` filled with a value
/// the kernel serves for it.
fn example(path: &str, param: Param, token: &str) -> String {
    path.split('/')
        .map(|segment| {
            if segment.starts_with('{') && segment.ends_with('}') {
                match param {
                    Param::Uuid => Uuid::now_v7().to_string(),
                    Param::Any => token.to_string(),
                }
            } else {
                segment.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[test]
fn no_stored_redirect_takes_over_a_kernel_account_route() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "redirect_account_routes_test:no_stored_redirect_takes_over_a_kernel_account_route",
        );
        TURN.hold().await;
        let app = app();
        let s = Uuid::now_v7().simple().to_string();
        let token = format!("b426-token-{}", &s[20..]);
        let routes: Vec<_> = account_routes().collect();

        // The definition covers the pages this must protect; a floor, not
        // the list the loop below walks.
        let patterns: Vec<&str> = routes.iter().map(|r| r.path).collect();
        for page in [
            "/user",
            "/user/login",
            "/user/logout",
            "/user/register",
            "/user/password-reset",
            "/user/password-reset/{token}",
            "/user/verify/{token}",
            "/user/profile",
        ] {
            assert!(patterns.contains(&page), "{page} missing from {patterns:?}");
        }

        let statuses: [i16; 5] = [301, 302, 303, 307, 308];
        for (n, route) in routes.iter().enumerate() {
            let path = example(route.path, route.param, &token);
            let before = get(&path).await;
            // The unsubscribe link with a token no one holds is still served
            // by the kernel: `confirm` in routes/mail_preference.rs renders
            // its "invalid link" page with a 404 on purpose. Every
            // protection check below still runs for it.
            if route.param == Param::Any && route.path != "/user/mail/unsubscribe/{token}" {
                assert_ne!(
                    before.0,
                    StatusCode::NOT_FOUND,
                    "{} is in the definition but the router does not serve {path}",
                    route.path
                );
            }

            let destination = format!("/b426-hijack-{}-{n}", &s[20..]);
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO redirect (id, source, destination, status_code, language, created) \
                 VALUES ($1, $2, $3, $4, '', 0) RETURNING id",
            )
            .bind(Uuid::now_v7())
            .bind(&path)
            .bind(&destination)
            .bind(statuses[n % statuses.len()])
            .fetch_one(&app.db)
            .await
            .unwrap();
            let pool = app.db.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM redirect WHERE id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            });
            app.state.redirect_cache().unwrap().clear();

            let after = get(&path).await;
            assert_ne!(
                after.1.as_deref(),
                Some(destination.as_str()),
                "a stored redirect took over {path} ({})",
                route.path
            );
            assert_eq!(
                after, before,
                "{path} ({}) answered differently",
                route.path
            );

            let (status, location) = get(&format!("/?q={}", &path[1..])).await;
            assert_eq!(status, StatusCode::MOVED_PERMANENTLY, "/?q= for {path}");
            assert_eq!(location.as_deref(), Some(path.as_str()), "/?q= for {path}");
        }
    });
}
