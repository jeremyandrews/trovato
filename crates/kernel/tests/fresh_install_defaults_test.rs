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
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CommentStatus, CreateItem};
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

        // And the published index, searched by its own pagefind.js the way the
        // visitor's browser searches it, finds the seeded page.
        if let Some(urls) = browser_search(&index_dir, &word) {
            assert!(
                urls.iter().any(|url| url.contains(&item.id.to_string())),
                "the browser search for {word} finds the seeded page, got {urls:?}"
            );
        }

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

/// Seed a published page on a fresh install, titled with `word`.
async fn seed_page(app: &TestApp, word: &str) -> trovato_kernel::models::Item {
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    app.state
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
        .expect("seed a published page")
}

/// The CSRF token the front page gives `cookies`, with the cookies to send it
/// with.
async fn csrf(app: &TestApp, cookies: &str) -> (String, String) {
    let response = app
        .request_with_cookies(Request::get("/").body(Body::empty()).unwrap(), cookies)
        .await;
    let fresh = common::extract_cookies(&response);
    let cookies = if fresh.is_empty() {
        cookies.to_string()
    } else {
        fresh
    };
    let html = body_of(response).await;
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("a csrf meta tag") + marker.len();
    let token = html[start..].split('"').next().unwrap().to_string();
    (cookies, token)
}

/// The whole stored comment row, to compare before and after.
async fn comment_row(app: &TestApp, id: Uuid) -> serde_json::Value {
    sqlx::query_scalar("SELECT to_jsonb(c) FROM comment c WHERE c.id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .expect("read the comment")
}

/// On a fresh install, with spam on and no AI provider, a comment posted
/// through the comment API is stored in the site's normal status for new
/// comments, its classification job finishes on the first attempt with no
/// retry and no dead letter, and the stored comment is exactly as it was.
#[test]
fn with_no_ai_provider_a_new_comment_is_untouched_and_its_spam_job_finishes() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("b82_fresh_spam").await;
        let index = tempfile::tempdir().unwrap();
        let app = fresh_app(&db, &index.path().join("pagefind")).await;
        assert!(enabled_on(&app, "trovato_spam").await);
        assert!(enabled_on(&app, "trovato_comments").await);

        let item = seed_page(&app, "commentable").await;
        let name = format!("b82_commenter_{}", Uuid::now_v7().simple());
        let cookies = app
            .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let user_id = common::user_id_of(&app, &name).await;
        common::grant_via_role(&app, user_id, &["post comments", "access content"]).await;
        app.state.permissions().invalidate_all();

        let (cookies, token) = csrf(&app, &cookies).await;
        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/item/{}/comments", item.id))
                    .header("content-type", "application/json")
                    .header("X-CSRF-Token", &token)
                    .body(Body::from(
                        serde_json::json!({"body": "Buy cheap watches at example.com"}).to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "posting a comment");
        let posted: serde_json::Value = serde_json::from_str(&body_of(response).await).unwrap();
        let comment_id: Uuid = posted["id"].as_str().unwrap().parse().unwrap();

        let before = comment_row(&app, comment_id).await;
        let normal = CommentStatus::default_for_new_comments(&app.db)
            .await
            .as_i16();
        assert_eq!(
            before["status"].as_i64(),
            Some(i64::from(normal)),
            "the comment is stored in the site's normal status for new comments"
        );
        let queued: Vec<serde_json::Value> = sqlx::query_scalar(
            "SELECT payload FROM plugin_queue WHERE plugin_name = 'trovato_spam'",
        )
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(queued.len(), 1, "the comment was queued for classification");
        assert_eq!(
            queued[0]["comment_id"].as_str(),
            Some(comment_id.to_string().as_str())
        );

        let stats = app
            .state
            .cron()
            .drain_plugin_queues()
            .await
            .expect("drain the plugin queues");
        assert_eq!(
            (stats.retried, stats.dead_lettered),
            (0, 0),
            "with no provider nothing is retried or dead lettered: {stats:?}"
        );
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM plugin_queue WHERE plugin_name = 'trovato_spam'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            left, 0,
            "the job finished on its first attempt, with no dead letter"
        );
        assert_eq!(
            comment_row(&app, comment_id).await,
            before,
            "the comment is exactly as it was posted"
        );

        drop(app);
        drop(db);
    });
}

/// Run `query` through the published bundle's own `pagefind.js` in Node, the
/// code an anonymous visitor's browser runs, and return the result URLs.
///
/// `None` when there is no `node` (`NODE_BIN`, else on `PATH`) and the run does
/// not require one; with `TROVATO_REQUIRE_PAGEFIND_CLI` set, as CI sets it, a
/// missing `node` fails the test instead.
fn browser_search(index_dir: &std::path::Path, query: &str) -> Option<Vec<String>> {
    let node = std::env::var_os("NODE_BIN")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            std::env::var_os("PATH").and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join("node"))
                    .find(|path| path.is_file())
            })
        });
    let Some(node) = node else {
        assert!(
            std::env::var_os("TROVATO_REQUIRE_PAGEFIND_CLI").is_none(),
            "TROVATO_REQUIRE_PAGEFIND_CLI is set but there is no node to run pagefind.js"
        );
        println!("SKIPPED the browser search: no node (set NODE_BIN or put node on PATH)");
        return None;
    };
    let scratch = tempfile::tempdir().unwrap();
    let queries = scratch.path().join("queries.json");
    std::fs::write(&queries, serde_json::to_vec(&[query]).unwrap()).unwrap();
    let script =
        common::project_root().join("crates/kernel/tests/fixtures/search_index_gate/query.mjs");
    let output = std::process::Command::new(node)
        .arg(&script)
        .arg(index_dir)
        .arg("en")
        .arg(&queries)
        .output()
        .expect("run node");
    assert!(
        output.status.success(),
        "query.mjs failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        parsed["missing"],
        serde_json::json!([]),
        "the browser asked for files the published index does not have"
    );
    let results = parsed["results"][query]
        .as_array()
        .unwrap_or_else(|| panic!("the browser search failed: {parsed}"));
    Some(
        results
            .iter()
            .map(|result| result["url"].as_str().unwrap_or_default().to_string())
            .collect(),
    )
}
