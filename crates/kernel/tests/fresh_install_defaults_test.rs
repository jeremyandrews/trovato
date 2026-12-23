#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a fresh install turns on, and that what it turns on works with nothing
//! configured.
//!
//! Each test boots the real kernel against a scratch database of its own, so
//! `plugin_status` starts empty and every plugin on disk is discovered for the
//! first time: the only path on which a manifest's `default_enabled` decides
//! anything. The scratch database is dropped when the test ends, and the
//! search index goes to a temporary directory the test owns.
//!
//! Requires Postgres + Redis, and the plugins built
//! (`./scripts/ci-build-plugins.sh`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test};
use trovato_kernel::cron::CronResult;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The plugins this suite is about, and whether a fresh install turns each on.
const DEFAULTS: [(&str, bool); 5] = [
    ("trovato_ai", true),
    ("trovato_spam", true),
    ("trovato_captcha", true),
    ("trovato_search", true),
    ("trovato_oauth2", false),
];

/// Boot the kernel on `db` as a first install: every plugin in the tree on
/// disk, nothing in `DISABLED_PLUGINS`, the search index in `index_dir`.
async fn fresh_app(db: &trovato_test_utils::ScratchDb, index_dir: &std::path::Path) -> TestApp {
    trovato_kernel::db::run_migrations(db.pool()).await.unwrap();
    let index_dir = index_dir.to_path_buf();
    TestApp::with_config(move |config| {
        config.database_url = db.url();
        config.plugins_dirs = vec![common::project_root().join("plugins")];
        config.disabled_plugins = Vec::new();
        config.runtime.pagefind_output_dir = index_dir;
    })
    .await
}

async fn enabled_on(app: &TestApp, name: &str) -> bool {
    let status: Option<i16> =
        sqlx::query_scalar("SELECT status FROM plugin_status WHERE name = $1")
            .bind(name)
            .fetch_optional(&app.db)
            .await
            .unwrap();
    status == Some(trovato_kernel::plugin::status::STATUS_ENABLED)
}

async fn body_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A fresh install turns on AI, spam, captcha and search, and leaves OAuth2
/// off, with its routes answering 404.
#[test]
fn a_fresh_install_enables_ai_spam_captcha_and_search_but_not_oauth2() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("b82_fresh_defaults").await;
        let index = tempfile::tempdir().unwrap();
        let app = fresh_app(&db, &index.path().join("pagefind")).await;

        let mut actual = Vec::new();
        for (name, _) in DEFAULTS {
            actual.push((name, enabled_on(&app, name).await));
        }
        assert_eq!(actual, DEFAULTS, "what a fresh install enables");

        // OAuth2 off: its routes are gated to a 404.
        let response = app
            .request(
                Request::get("/oauth/authorize?response_type=code&client_id=x")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "OAuth2 is off on a fresh install, so /oauth/authorize is not served"
        );

        drop(app);
        drop(db);
    });
}

/// On a fresh install with published content, the first cron run builds the
/// Pagefind index with no manual step, and search finds the content.
#[test]
fn the_first_cron_run_on_a_fresh_install_builds_the_search_index() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("b82_fresh_search").await;
        let index = tempfile::tempdir().unwrap();
        let index_dir = index.path().join("pagefind");
        let app = fresh_app(&db, &index_dir).await;

        let word = format!("zephyrine{}", Uuid::now_v7().simple());
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "page".to_string(),
                    title: format!("A page about {word}"),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin,
            )
            .await
            .expect("seed a published page");

        // One cron run that is not skipped for another holder of the lock.
        let mut ran = false;
        for _ in 0..240 {
            match app.state.cron().run().await {
                CronResult::Skipped => {
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
                CronResult::Completed { .. } => {
                    ran = true;
                    break;
                }
                CronResult::Failed(error) => panic!("cron failed: {error}"),
            }
        }
        assert!(ran, "cron never got its turn");

        assert!(
            index_dir.join("pagefind-entry.json").is_file(),
            "the first cron run publishes the Pagefind index"
        );
        let indexed: Option<String> =
            sqlx::query_scalar("SELECT fragment FROM search_page_terms WHERE item_id = $1")
                .bind(item.id)
                .fetch_optional(&app.db)
                .await
                .unwrap();
        assert!(
            indexed.is_some_and(|fragment| fragment.contains(&word)),
            "the seeded page is in the Pagefind index"
        );

        // An anonymous visitor's /search is the Pagefind page, now that an
        // index is published.
        let response = app
            .request(
                Request::get(format!("/search?q={word}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_of(response).await;
        assert!(
            html.contains("pagefind"),
            "an anonymous /search is answered by the published Pagefind index"
        );

        // And the server engine, the one a signed in editor gets, finds it.
        let response = app
            .request(
                Request::get(format!("/search?q={word}&engine=server"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_of(response).await;
        assert!(
            html.contains(&item.id.to_string()) || html.contains(&format!("A page about {word}")),
            "/search finds the seeded page"
        );

        drop(app);
        drop(db);
    });
}
