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
use trovato_kernel::cache::generation::{CacheKind, bump, current};
use trovato_kernel::redis_conn::BoundedRedis;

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

/// The page the tests read: the front page, which lists items and so reads the
/// caches an item page does. Not a conference item page: other targets in the
/// shared bundle create and remove content types, which made that page a 404
/// in a rerun on the same database.
async fn an_item_path(_app: &TestApp) -> String {
    "/".to_string()
}

/// Serving requests opens no Redis connection per request: the delta is a small
/// constant (the shared connection, and the one this test's own probe opens),
/// where it used to be hundreds.
#[test]
fn page_views_open_no_redis_connection_of_their_own() {
    run_test(async {
        let app = shared_app().await;
        let item = an_item_path(app).await;
        let name = username("tp11-reuse");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        // Warm everything lazily opened once: the shared connection, caches.
        get(app, &item, "", &name).await;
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
        let after = connections_received().await;
        // The probe's own connection is one (measured: 1 here, 21 on the code before the
        // shared connection, from 70 requests); the rest is slack for other
        // tests' servers sharing this Redis; never proportional to the 70
        // requests (each used to open several).
        let opened = after - before;
        eprintln!("redis connections opened by 70 requests: {opened}");
        assert!(
            opened <= 3,
            "70 requests opened {opened} Redis connections; they must reuse the shared one"
        );
    });
}

/// Under concurrent page requests every bump reaches Redis: the counter rises by
/// exactly the number of bumps, and none is left owed.
#[test]
fn every_bump_reaches_redis_under_load() {
    run_test(async {
        let app = shared_app().await;
        let item = an_item_path(app).await;
        // No other test bumps lenses.
        let kind = CacheKind::Lenses;
        let before = current(app.state.redis(), kind).await.unwrap_or(0);
        const BUMPS: i64 = 200;
        let pages = async {
            let mut set = tokio::task::JoinSet::new();
            for i in 0..100 {
                let item = item.clone();
                let app: &'static TestApp = app;
                set.spawn(
                    async move { get(app, &item, "", &format!("tp11-load-{}", i % 5)).await },
                );
            }
            while set.join_next().await.is_some() {}
        };
        let bumps = async {
            for _ in 0..BUMPS {
                bump(kind);
                tokio::task::yield_now().await;
            }
        };
        tokio::join!(pages, bumps);
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let after = current(app.state.redis(), kind).await.unwrap_or(0);
        assert_eq!(after - before, BUMPS, "bumps were lost");
    });
}

/// Killing the server's connections does not need a restart: the next commands
/// work again.
#[test]
fn the_connection_is_replaced_after_redis_drops_it() {
    run_test(async {
        let app = shared_app().await;
        let item = an_item_path(app).await;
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
        // The first command may find the dead connection and fail; the ones
        // after it must work.
        let mut ok = false;
        for _ in 0..5 {
            let ping = async {
                let mut conn = app.state.redis().bounded_connection().await?;
                redis::cmd("PING").query_async::<String>(&mut conn).await
            }
            .await;
            if ping.is_ok() {
                ok = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert!(ok, "the shared connection was not replaced");
        let key = format!("tp11:recover:{}", uuid::Uuid::new_v4());
        let mut conn = app.state.redis().bounded_connection().await.unwrap();
        let _: () = redis::cmd("SET")
            .arg(&key)
            .arg("1")
            .arg("EX")
            .arg(60)
            .query_async(&mut conn)
            .await
            .unwrap();
        let back: Option<String> = redis::cmd("GET")
            .arg(&key)
            .query_async(&mut conn)
            .await
            .unwrap();
        assert_eq!(back.as_deref(), Some("1"));
        assert_eq!(get(app, &item, "", "tp11-kill").await, StatusCode::OK);
    });
}
