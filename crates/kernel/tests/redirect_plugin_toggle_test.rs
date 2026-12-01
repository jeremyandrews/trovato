#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Redirects follow the redirects plugin's state on a running server (B371).
//!
//! The kernel made its redirect cache only when `trovato_redirects` was
//! enabled at startup, so a server that started with the plugin disabled
//! ignored every redirect after it was enabled, until a restart, and the
//! redirect middleware had no way to stop once it was disabled again.
//! `import_test`'s redirect test failed on a fresh database for this reason:
//! its shared app had started before the test enabled the plugin.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use tower::ServiceExt;
use trovato_kernel::services::redirect::Redirect;
use uuid::Uuid;

/// The status and `Location` of `uri` through the redirect middleware alone.
async fn follow(app: &TestApp, uri: &str) -> (StatusCode, Option<String>) {
    let router = Router::new().fallback(|| async { "no redirect" }).layer(
        axum::middleware::from_fn_with_state(
            app.state.clone(),
            trovato_kernel::middleware::check_redirect,
        ),
    );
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

#[test]
fn redirects_start_and_stop_with_the_plugin_without_a_restart() {
    run_test(async {
        // Its own app: the plugin is switched off and on in this app's state
        // only, which no other test shares.
        let app = TestApp::new().await;
        common::ensure_plugin_tables(&app, "trovato_redirects");
        let source = format!("/b371-old/{}", Uuid::now_v7().simple());
        let created = Redirect::create(&app.db, &source, "/b371-new", 301, "")
            .await
            .expect("create redirect");
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM redirect WHERE id = $1")
                .bind(created.id)
                .execute(&pool)
                .await;
        });

        app.state.set_plugin_enabled("trovato_redirects", false);
        assert!(app.state.redirect_cache().is_none());
        assert_eq!(
            follow(&app, &source).await,
            (StatusCode::OK, None),
            "a disabled plugin redirects nothing"
        );

        app.state.set_plugin_enabled("trovato_redirects", true);
        assert_eq!(
            follow(&app, &source).await,
            (StatusCode::MOVED_PERMANENTLY, Some("/b371-new".to_string())),
            "enabled on the running server, it redirects"
        );

        app.state.set_plugin_enabled("trovato_redirects", false);
        assert_eq!(
            follow(&app, &source).await,
            (StatusCode::OK, None),
            "and disabled again, it stops"
        );
    });
}
