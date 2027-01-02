#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What keeps the page cache safe to have on by default (B644): it stops
//! storing before Redis fills, so the sessions beside it are never refused,
//! and a purge recorded just before the server stops is not lost.
//!
//! The memory ceiling is read from Redis (`INFO memory`) at most once every
//! five seconds; these tests set the reading the server acts on, since the
//! suite's Redis is shared and its `maxmemory` is not this test's to change.
//!
//! Requires Postgres + Redis.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::{TestApp, run_test};
use trovato_kernel::cache::page::{MemoryReading, NETWORK_PURGES_KEY, site_purges_key};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const ITEM_TYPE: &str = "b644_limits_item";
const TYPE_SEED_LOCK: i64 = 0x_B644_0000_0002;
const HOST: &str = "b644-limits.test";
const HIT_HEADER: &str = "x-trovato-page-cache";
const MIB: u64 = 1024 * 1024;

async fn app_with_page_cache() -> TestApp {
    let app = TestApp::with_config(|c| {
        c.database_max_connections = 4;
        c.runtime.page_cache.ttl_secs = 300;
        c.runtime.edge_cache.max_age = 60;
        c.runtime.edge_cache.s_maxage = 600;
    })
    .await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        pool.close().await;
    });
    app
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn create_item(app: &TestApp, title: &str) -> Uuid {
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");
    let settings = serde_json::json!({ "fields": [] });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'B644 Limits', 'Fixture type', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .expect("seed the item type");
    tx.commit().await.expect("commit type seed");
    if !app.state.content_types().exists(ITEM_TYPE) {
        app.state.content_types().reload_from_db().await.unwrap();
    }
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

fn page(id: Uuid) -> String {
    format!("/it/item/{id}?b644={}", Uuid::now_v7().simple())
}

async fn get(app: &TestApp, path: &str) -> Response {
    app.request(
        Request::get(path)
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

fn marker(response: &Response) -> Option<String> {
    response
        .headers()
        .get(HIT_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

async fn body_of(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

/// The tests of this file run one at a time: each writes an item of the
/// default site, which purges the other's pages.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The purge counters a page of the default site depends on: its site's and
/// every site's. Read to tell a purge another process made (which may end an
/// entry this test expects to stay stored) from a fault of the ceiling.
async fn purge_counters(app: &TestApp) -> (Option<u64>, Option<u64>) {
    let mut conn = app
        .state
        .redis()
        .get_multiplexed_async_connection()
        .await
        .expect("a Redis connection");
    redis::pipe()
        .get(site_purges_key(DEFAULT_TENANT_ID))
        .get(NETWORK_PURGES_KEY)
        .query_async(&mut conn)
        .await
        .expect("read the purge counters")
}

/// Fails with `what` unless `path` is served from the page cache.
async fn expect_hit(app: &TestApp, path: &str, what: &str) -> Result<(), String> {
    match marker(&get(app, path).await).as_deref() {
        Some("hit") => Ok(()),
        other => Err(format!("{what}: {path} was {other:?}, not a hit")),
    }
}

/// One pass of [`no_page_is_stored_at_the_memory_ceiling`]. A page expected
/// to be stored and found missing is an `Err`, which the caller retries only
/// when another process purged the site meanwhile; every other check panics.
async fn ceiling_pass(app: &TestApp, id: Uuid) -> Result<(), String> {
    let gauge = app.state.page_cache_memory();
    gauge.set_reading_for_test(Some(MemoryReading {
        used: 10 * MIB,
        maxmemory: 100 * MIB,
    }));
    let kept = page(id);
    assert_eq!(marker(&get(app, &kept).await).as_deref(), Some("miss"));
    expect_hit(app, &kept, "stored below the ceiling").await?;

    let refused_before = app.state.metrics().page_cache_stores_refused();
    for reading in [
        Some(MemoryReading {
            used: 75 * MIB,
            maxmemory: 100 * MIB,
        }),
        Some(MemoryReading {
            used: 512 * MIB,
            maxmemory: 0,
        }),
        None,
    ] {
        gauge.set_reading_for_test(reading);
        for _ in 0..3 {
            let path = page(id);
            let first = get(app, &path).await;
            assert_eq!(first.status(), StatusCode::OK);
            assert!(body_of(first).await.contains("B644 ceiling"));
            let second = get(app, &path).await;
            assert_ne!(
                marker(&second).as_deref(),
                Some("hit"),
                "{reading:?}: a page was stored at the ceiling"
            );
        }
        // What was stored before is still served.
        expect_hit(
            app,
            &kept,
            &format!("{reading:?}: stored before the ceiling"),
        )
        .await?;
    }
    assert!(
        app.state.metrics().page_cache_stores_refused() >= refused_before + 9,
        "every refused store is counted"
    );

    // Sessions are untouched: an account signs in.
    let (name, _) = common::owned_login(app, "b644ceiling", false).await;
    assert!(!name.is_empty());

    gauge.set_reading_for_test(Some(MemoryReading {
        used: 512 * MIB - 1,
        maxmemory: 0,
    }));
    let path = page(id);
    assert_eq!(marker(&get(app, &path).await).as_deref(), Some("miss"));
    expect_hit(app, &path, "storing resumes below the ceiling").await
}

/// At or over 75% of `maxmemory`, or over 512 MiB used with no `maxmemory`,
/// or when the figure cannot be read, no page is stored; below, pages are.
/// A page stored before the ceiling is still served, and signing in works.
#[test]
fn no_page_is_stored_at_the_memory_ceiling() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let app = app_with_page_cache().await;
        let id = create_item(&app, "B644 ceiling").await;
        trovato_kernel::edge_cache::drain_now(&app.state).await;
        for attempt in 0.. {
            assert!(attempt < 10, "another process purged the site each time");
            let before = purge_counters(&app).await;
            let Err(fault) = ceiling_pass(&app, id).await else {
                return;
            };
            assert_ne!(before, purge_counters(&app).await, "{fault}");
        }
    });
}

/// A purge recorded and not yet drained when the server stops is applied by
/// the drain the shutdown runs.
#[test]
fn a_pending_purge_is_drained_at_shutdown() {
    run_test(async {
        let _serial = SERIAL.lock().await;
        let app = app_with_page_cache().await;
        let id = create_item(&app, "B644 shutdown").await;
        trovato_kernel::edge_cache::drain_now(&app.state).await;
        let path = page(id);
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        let mut hit = false;
        for _ in 0..20 {
            if marker(&get(&app, &path).await).as_deref() == Some("hit") {
                hit = true;
                break;
            }
        }
        assert!(hit, "the page was stored");

        app.state
            .items()
            .update(
                id,
                UpdateItem {
                    title: Some("B644 shutdown, edited".to_string()),
                    log: None,
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &admin(),
            )
            .await
            .expect("edit the item");
        trovato_kernel::edge_cache::drain_at_shutdown(&app.state).await;

        let next = get(&app, &path).await;
        assert_eq!(marker(&next).as_deref(), Some("miss"));
        assert!(body_of(next).await.contains("B644 shutdown, edited"));
    });
}
