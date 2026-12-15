#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The kernel reuses its Redis connections (TP11).
//!
//! Every Redis command used to open a connection of its own, so a busy server
//! opened thousands per second, ran out of ephemeral ports, and lost cache
//! generation bumps to failed connects. These tests pin what replaced that: a
//! small fixed number of connections, every bump arriving under load, and a
//! connection that breaks being replaced without a restart.
//!
//! The timeout half is `redis_stuck_test.rs`, which sends its commands over the
//! shared connection too.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for, username};
use trovato_kernel::cache::generation::{CacheKind, current};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::redis_conn::BoundedRedis;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The tests of this file share one Redis server counter and one connection;
/// they take turns, in every process on the database, so none sees another's
/// reconnect as its own.
static TURN: common::SiteLock = common::SiteLock::new("redis_connections");

/// Redis's count of connections accepted since it started.
async fn connections_received() -> u64 {
    let mut conn = redis::Client::open(trovato_test_utils::env::redis_url())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let info: String = redis::cmd("INFO")
        .arg("stats")
        .query_async(&mut conn)
        .await
        .unwrap();
    info.lines()
        .find_map(|l| l.strip_prefix("total_connections_received:"))
        .expect("INFO stats has total_connections_received")
        .trim()
        .parse()
        .unwrap()
}

async fn get(app: &TestApp, path: &str, cookies: &str, who: &str) -> StatusCode {
    let request = Request::get(path)
        .header(header::ACCEPT, "text/html")
        .header("x-forwarded-for", test_ip_for(who))
        .body(Body::empty())
        .unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    let _ = to_bytes(response.into_body(), 8 * 1024 * 1024).await;
    status
}

/// A published item of a type this test owns: its type and the path of its
/// page. Both are removed when the test ends.
async fn an_item(app: &TestApp) -> (String, String) {
    let item_type = format!("tp11_{}", &Uuid::new_v4().simple().to_string()[..16]);
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Redis reuse test', 'Fixture type', true, 'Title', 'core', '{}'::jsonb)",
    )
    .bind(&item_type)
    .execute(&app.db)
    .await
    .expect("seed the item type");
    app.cleanup_content_type_on_exit(&item_type);
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: item_type.clone(),
                title: "Redis reuse item".to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("redis reuse test".to_string()),
            },
            &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
        )
        .await
        .expect("create the item")
        .id;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    (item_type, format!("/item/{id}"))
}

/// Serving requests opens no Redis connection per request: the delta is a small
/// constant, where it grows with the request count on the code that opened one
/// per command (21 for these 70 requests, measured).
///
/// The counter is the server's, so a test binary running at the same moment
/// against the same Redis could add to it; the slack covers a couple of those,
/// and 21 is far outside it.
#[test]
fn page_views_open_no_redis_connection_of_their_own() {
    run_test(async {
        TURN.hold().await;
        let app = shared_app().await;
        let (_, item) = an_item(app).await;
        let name = username("tp11-reuse");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        // Warm everything lazily opened once: the shared connection, caches.
        assert_eq!(get(app, &item, "", &name).await, StatusCode::OK);
        get(app, "/admin/content", &cookies, &name).await;

        let before = connections_received().await;
        for _ in 0..50 {
            assert_eq!(get(app, &item, "", &name).await, StatusCode::OK);
        }
        for _ in 0..20 {
            assert_eq!(
                get(app, "/admin/content", &cookies, &name).await,
                StatusCode::OK
            );
        }
        // The probe's own connection is one of the delta.
        let opened = connections_received().await - before;
        eprintln!("redis connections opened by 70 requests: {opened}");
        assert!(
            opened <= 3,
            "70 requests opened {opened} Redis connections; they must reuse the shared one"
        );
    });
}

/// Under concurrent page requests every save's generation bump reaches Redis:
/// the counter rises by exactly the number of saves. A lens configuration save
/// is the save: it bumps `Lenses`, which nothing else in this target does.
#[test]
fn every_save_bump_reaches_redis_under_load() {
    run_test(async {
        TURN.hold().await;
        let app = shared_app().await;
        let (item_type, item) = an_item(app).await;
        let pool = app.db.clone();
        let cleanup_type = item_type.clone();
        common::defer_cleanup(move || async move {
            let _ = trovato_kernel::display::store::delete(&pool, &cleanup_type, "full").await;
        });
        // Warm the connection and let any bump owed by setup land.
        assert_eq!(get(app, &item, "", "tp11-load").await, StatusCode::OK);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let before = current(app.state.redis(), CacheKind::Lenses)
            .await
            .unwrap_or(0);
        const SAVES: i64 = 60;
        let mut set = tokio::task::JoinSet::new();
        for i in 0..100 {
            let item = item.clone();
            let app: &'static TestApp = app;
            set.spawn(async move { get(app, &item, "", &format!("tp11-load-{}", i % 5)).await });
        }
        for _ in 0..SAVES {
            let pool = app.db.clone();
            let item_type = item_type.clone();
            set.spawn(async move {
                let saved = trovato_kernel::display::store::save(
                    &pool,
                    &item_type,
                    "full",
                    &trovato_kernel::display::lens::LensConfig::default(),
                    &[],
                )
                .await
                .expect("save the lens configuration");
                assert!(saved.is_ok(), "{saved:?}");
                StatusCode::OK
            });
        }
        while let Some(done) = set.join_next().await {
            assert_eq!(done.expect("a task panicked"), StatusCode::OK);
        }
        // The bumps run detached; wait for them to land, up to a bound.
        let mut counted = 0;
        for _ in 0..100 {
            counted = current(app.state.redis(), CacheKind::Lenses)
                .await
                .unwrap_or(0)
                - before;
            if counted >= SAVES {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(counted, SAVES, "saves' bumps were lost");
    });
}

/// Killing the server's connection does not need a restart: the next request
/// is served, and the cache works again through the application's own layer.
#[test]
fn the_connection_is_replaced_after_redis_drops_it() {
    run_test(async {
        TURN.hold().await;
        let app = shared_app().await;
        let (_, item) = an_item(app).await;
        assert_eq!(get(app, &item, "", "tp11-kill").await, StatusCode::OK);
        let mut admin = redis::Client::open(trovato_test_utils::env::redis_url())
            .unwrap()
            .get_multiplexed_async_connection()
            .await
            .unwrap();
        // Kill exactly the shared connection: ask it for its own id.
        let mut shared = app.state.redis().bounded_connection().await.unwrap();
        let shared_id: i64 = redis::cmd("CLIENT")
            .arg("ID")
            .query_async(&mut shared)
            .await
            .unwrap();
        let killed: i64 = redis::cmd("CLIENT")
            .arg("KILL")
            .arg("ID")
            .arg(shared_id)
            .query_async(&mut admin)
            .await
            .unwrap();
        assert_eq!(killed, 1);
        // Straight away: no probe of Redis first.
        assert_eq!(get(app, &item, "", "tp11-kill").await, StatusCode::OK);
        // The one command that finds the dead socket may fail, and starts the
        // reconnect; every command after it must work, with no retry.
        let key = format!("tp11:recover:{}", Uuid::new_v4());
        let _ = app.state.cache().get(&key).await;
        app.state.cache().set(&key, "back", 60, &[]).await;
        assert_eq!(
            app.state.cache().get(&key).await.as_deref(),
            Some("back"),
            "the cache did not work again after the connection was killed"
        );
        app.state.cache().invalidate(&key).await;
    });
}
