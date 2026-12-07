#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B332: a registered content type never leaves `ContentTypeRegistry::get` or
//! `ContentTypeRegistry::list` because a clock ran out.
//!
//! The registry is filled once at boot (`sync_from_plugins`) and reread by a
//! background task in `AppState::new` every `CACHE_TTL_CONTENT_TYPES`. Before
//! B332 the same duration was also the cache's time to live, so every entry
//! expired at about the moment the next reload was due, and between the expiry
//! and the reload's writes the registry held nothing: the MCP
//! `content_type_list` tool answered `{"data": [], "total": 0}` (Ritrovo's
//! finding), and every other cache only reader answered "unknown type". The
//! gather query registry had the same defect and B349b fixed it the same way
//! (`gather_query_reload_race_test.rs`).

mod common;

use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test};
use sqlx::PgPool;
use trovato_kernel::content::ContentTypeRegistry;
use trovato_kernel::models::api_token::ApiToken;
use trovato_test_utils::ScratchDb;

/// The reload interval (before B332, also the time to live) every test here
/// runs at: short enough that three periods take seconds.
const INTERVAL: Duration = Duration::from_secs(1);

/// How many full periods each poll covers.
const PERIODS: u32 = 3;

/// A registry on a fresh database with `interval` as its
/// `CACHE_TTL_CONTENT_TYPES`, holding one type, `known`, cached the way boot
/// caches it.
async fn registry_with_interval(
    label: &str,
    interval: Duration,
) -> (ScratchDb, ContentTypeRegistry) {
    let db = ScratchDb::create(label).await;
    let pool = db.pool().clone();
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("run kernel migrations");
    let registry = ContentTypeRegistry::new(pool, interval, Default::default());
    registry
        .create("known", "Known", None, serde_json::json!({}))
        .await
        .expect("create the known type");
    (db, registry)
}

/// The background task `AppState::new` spawns, as it spawns it: an interval
/// of `interval` whose immediate first tick is skipped, then a reload on
/// every tick. Aborted when the returned handle drops.
fn spawn_reload_task(registry: ContentTypeRegistry, interval: Duration) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        let mut tick = tokio::time::interval(interval);
        tick.tick().await;
        loop {
            tick.tick().await;
            registry
                .reload_from_db()
                .await
                .expect("reload content types");
        }
    }))
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Polls `list()` and `get("known")` every few milliseconds for
/// [`PERIODS`] full periods while the production reload task runs, and
/// requires both to answer every time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_and_get_never_come_up_empty_across_reloads() {
    let (_db, registry) = registry_with_interval("ct_reload_race", INTERVAL).await;
    assert!(registry.get("known").is_some());

    // Boot caches the types, then does the rest of its setup before it spawns
    // the reload task; this pause stands in for that setup.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _task = spawn_reload_task(registry.clone(), INTERVAL);

    let started = Instant::now();
    let mut polls = 0u32;
    let mut first_miss: Option<(Duration, usize, bool)> = None;
    while started.elapsed() < INTERVAL * PERIODS + INTERVAL / 2 {
        let listed = registry.list().len();
        let got = registry.get("known").is_some();
        polls += 1;
        if (listed == 0 || !got) && first_miss.is_none() {
            first_miss = Some((started.elapsed(), listed, got));
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
    }

    assert!(polls > 100, "polled only {polls} times");
    assert!(
        first_miss.is_none(),
        "the registry forgot a stored type between two reloads: at {:?} after the \
         reload task started, list() held {} types and get(\"known\") was {}",
        first_miss.map(|m| m.0),
        first_miss.map_or(0, |m| m.1),
        if first_miss.is_some_and(|m| m.2) {
            "Some"
        } else {
            "None"
        }
    );
}

/// The reload, not a clock, is what carries a change made behind this server's
/// back (another server whose generation bump was missed, an import, a direct
/// database write): a row inserted straight into the database appears in
/// `list()` within one reload interval, and a row deleted straight from it
/// leaves within one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_type_written_straight_to_the_database_arrives_and_leaves_with_the_reload() {
    let (db, registry) = registry_with_interval("ct_reload_external", INTERVAL).await;
    let _task = spawn_reload_task(registry.clone(), INTERVAL);
    let pool = db.pool().clone();

    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ('elsewhere', 'Elsewhere', '', true, 'Title', 'core', '{}'::jsonb)",
    )
    .execute(&pool)
    .await
    .expect("insert a type row directly");
    assert!(
        wait_for(&registry, |r| has(r, "elsewhere")).await,
        "a type inserted straight into the database never appeared in list()"
    );
    assert!(registry.get("elsewhere").is_some());

    sqlx::query("DELETE FROM item_type WHERE type = 'elsewhere'")
        .execute(&pool)
        .await
        .expect("delete the type row directly");
    assert!(
        wait_for(&registry, |r| !has(r, "elsewhere")).await,
        "a type deleted straight from the database stayed in list()"
    );
    assert!(registry.get("elsewhere").is_none());
    assert!(
        registry.get("known").is_some(),
        "a type still stored left the registry with the deleted one"
    );
}

/// With no clock expiring entries, the reload is the only thing that drops a
/// type deleted behind this server's back, so nothing may stop it: not one
/// row whose `settings` is NULL (the column allows it, and one such row used to
/// fail the whole reload), and not an interval of zero (which panics
/// `tokio::time::interval` and so would end the reload task).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reload_drops_a_deleted_type_beside_a_null_settings_row_at_interval_zero() {
    let (db, registry) = registry_with_interval("ct_reload_null", Duration::ZERO).await;
    let interval = registry.reload_interval();
    assert!(
        !interval.is_zero(),
        "the registry took a reload interval of zero"
    );
    let _task = spawn_reload_task(registry.clone(), interval);
    let pool = db.pool().clone();

    registry
        .create("doomed", "Doomed", None, serde_json::json!({}))
        .await
        .expect("create the doomed type");
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ('nullish', 'Nullish', '', true, 'Title', 'core', NULL)",
    )
    .execute(&pool)
    .await
    .expect("insert a type row with NULL settings");
    sqlx::query("DELETE FROM item_type WHERE type = 'doomed'")
        .execute(&pool)
        .await
        .expect("delete the doomed type directly");

    registry
        .reload_from_db()
        .await
        .expect("a NULL settings row failed the reload");
    assert!(
        registry.get("doomed").is_none(),
        "a deleted type stayed cached"
    );
    assert!(registry.get("nullish").is_some_and(|t| t.fields.is_empty()));
    assert!(registry.get("known").is_some());
}

fn has(registry: &ContentTypeRegistry, name: &str) -> bool {
    registry.list().iter().any(|t| t.machine_name == name)
}

/// Whether `done` holds within one reload interval and a margin for the
/// reload's own round trip.
async fn wait_for(
    registry: &ContentTypeRegistry,
    done: impl Fn(&ContentTypeRegistry) -> bool,
) -> bool {
    let deadline = Instant::now() + INTERVAL + Duration::from_millis(1500);
    while Instant::now() < deadline {
        if done(registry) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    done(registry)
}

/// A token for a new user holding `access content`, removed when the test ends.
async fn reader_token(app: &TestApp) -> String {
    let (user_id, _cookies) = common::user_holding(app, "ct_reload", &["access content"]).await;
    let pool: PgPool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user_id)
            .execute(&pool)
            .await;
    });
    let (token, raw) = ApiToken::create(&app.db, user_id, "content type reload test", None)
        .await
        .expect("mint token");
    let pool: PgPool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = ApiToken::delete(&pool, token.id, user_id).await;
        let _ = sqlx::query("DELETE FROM tool_invocation WHERE user_id = $1")
            .bind(user_id)
            .execute(&pool)
            .await;
    });
    raw
}

async fn json(app: &TestApp, request: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = app.request(request).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8_000_000).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// The surfaces a client lists content types through, the Ritrovo finding's
/// among them: `content_type_list` over `POST /api/v1/tools/{name}` (the tool
/// the MCP server serves) and `GET /api/v1/content-types`, asked again and again
/// on an app whose `CACHE_TTL_CONTENT_TYPES` is [`INTERVAL`], across the first
/// expiry window (boot caches the types well before it spawns the reload task)
/// and [`PERIODS`] periods in all. A call every 15 ms or more keeps the
/// user under the tools' 600 reads a minute. Reliable alone; in a bundle,
/// another test's content type write makes this app reload, which can close
/// the window, so `list_and_get_never_come_up_empty_across_reloads` is the
/// check that never depends on timing.
#[test]
fn the_content_type_listing_a_client_calls_never_answers_empty() {
    run_test(async {
        let app = TestApp::with_config(|config| config.cache.ttl_content_types = INTERVAL).await;
        let token = reader_token(&app).await;
        let mut calls = 0u32;
        let started = Instant::now();
        while started.elapsed() < INTERVAL * PERIODS + INTERVAL / 2 {
            let ip = format!("10.33.{}.{}", calls / 250 % 250, calls % 250 + 1);
            let (status, body) = json(
                &app,
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/tools/content_type_list")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-forwarded-for", &ip)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "content_type_list: {body}");
            let total = body["total"].as_u64().unwrap_or(0);
            assert!(
                total > 0,
                "content_type_list answered no types {:?} after the app was built: {body}",
                started.elapsed()
            );

            let (status, body) = json(
                &app,
                Request::builder()
                    .uri("/api/v1/content-types")
                    .header("x-forwarded-for", &ip)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "/api/v1/content-types: {body}");
            assert!(
                body["total"].as_u64().unwrap_or(0) > 0,
                "/api/v1/content-types answered no types {:?} after the app was built: {body}",
                started.elapsed()
            );
            calls += 1;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(calls > 50, "called only {calls} times");
    });
}
