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

/// The bumps of the main site's lenses in Redis with an id after `after`. A lens
/// is one site's own, so its bump names the site: an entry of the stream beside
/// the counters.
async fn lens_bumps(app: &TestApp, after: &str) -> Vec<String> {
    let mut conn = app.state.redis().bounded_connection().await.unwrap();
    let entries: Vec<(String, std::collections::HashMap<String, String>)> = redis::cmd("XRANGE")
        .arg("cache:gen:scoped")
        .arg(format!("({after}"))
        .arg("+")
        .query_async(&mut conn)
        .await
        .expect("read the bumps");
    let main = trovato_kernel::models::tenant::DEFAULT_TENANT_ID.to_string();
    entries
        .into_iter()
        .filter(|(_, bump)| bump.get("k").is_some_and(|k| k == "lenses"))
        .filter(|(_, bump)| bump.get("t") == Some(&main))
        .map(|(id, _)| id)
        .collect()
}

/// Under concurrent page requests every save's generation bump reaches Redis:
/// as many arrive as there were saves. A lens configuration save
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
        let earlier = lens_bumps(app, "0-0").await;
        let before = earlier.last().map_or("0-0", String::as_str);
        const SAVES: usize = 60;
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
            counted = lens_bumps(app, before).await.len();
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

/// The id Redis gave the connection `conn` sends its commands over.
async fn client_id(conn: &mut impl redis::aio::ConnectionLike) -> i64 {
    redis::cmd("CLIENT")
        .arg("ID")
        .query_async(conn)
        .await
        .unwrap()
}

/// The shared connection is replaced at its maximum lifetime and after the
/// idle timeout, for a caller that asks for it again and for one that has held
/// its handle all along (the cache generation watcher does), with no command
/// lost; a connection in use and young is kept.
#[test]
fn an_old_or_idle_shared_connection_is_replaced() {
    use trovato_kernel::redis_conn::{REDIS_IDLE_TIMEOUT, REDIS_MAX_LIFETIME, test_hooks};
    run_test(async {
        TURN.hold().await;
        // Its own client setting, so its own shared connection: no other test's
        // request marks it used.
        let mut info = redis::Client::open(trovato_test_utils::env::redis_url())
            .unwrap()
            .get_connection_info()
            .clone();
        info.redis.db = 0;
        info.redis.protocol = redis::ProtocolVersion::RESP3;
        let client = redis::Client::open(info).unwrap();
        let minute = std::time::Duration::from_secs(60);

        let mut held = client.bounded_connection().await.unwrap();
        let first = client_id(&mut held).await;
        test_hooks::age(&client, REDIS_IDLE_TIMEOUT - minute);
        assert_eq!(client_id(&mut held).await, first, "still young and in use");

        test_hooks::age(&client, REDIS_IDLE_TIMEOUT + minute);
        let second = client_id(&mut held).await;
        assert_ne!(second, first, "an idle connection was used again");

        // In use every few minutes, so never idle, up to its lifetime.
        let step = REDIS_IDLE_TIMEOUT - minute;
        let mut lived = std::time::Duration::ZERO;
        while lived + step < REDIS_MAX_LIFETIME {
            test_hooks::age(&client, step);
            lived += step;
            assert_eq!(client_id(&mut held).await, second, "kept at {lived:?}");
        }
        test_hooks::age(&client, step);
        let third = client_id(&mut held).await;
        assert_ne!(third, second, "a connection outlived its maximum lifetime");
        let mut again = client.bounded_connection().await.unwrap();
        assert_eq!(client_id(&mut again).await, third, "both share the new one");
    });
}

/// The id Redis gave the session pool's connection.
async fn session_client_id(pool: &fred::clients::Pool) -> i64 {
    use fred::prelude::*;
    pool.custom(fred::cmd!("CLIENT"), vec!["ID"]).await.unwrap()
}

/// The session pool's connection is replaced on a schedule too, and commands
/// sent while it is being replaced are answered.
#[test]
fn the_session_connection_is_renewed_without_losing_a_command() {
    use fred::prelude::*;
    run_test(async {
        TURN.hold().await;
        let pool =
            trovato_kernel::session::create_session_pool(&trovato_test_utils::env::redis_url())
                .await
                .unwrap();
        let before: i64 = session_client_id(&pool).await;
        let renewing = tokio::spawn(trovato_kernel::session::renew_connections(
            pool.clone(),
            std::time::Duration::from_millis(200),
        ));
        let key = format!("bg16e:renew:{}", Uuid::new_v4());
        let mut ids = std::collections::BTreeSet::from([before]);
        // Until the connection has been replaced twice, up to a bound.
        for n in 0..2000_i64 {
            let _: () = pool
                .set(&key, n, Some(Expiration::EX(60)), None, false)
                .await
                .expect("a write failed while the connection was renewed");
            let got: i64 = pool
                .get(&key)
                .await
                .expect("a read failed while the connection was renewed");
            assert_eq!(got, n);
            ids.insert(session_client_id(&pool).await);
            if ids.len() > 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        renewing.abort();
        let _: i64 = pool.del(&key).await.unwrap();
        assert!(ids.len() > 2, "the session connection was never replaced");
    });
}

/// A stand-in for a primary that a failover made a replica while its
/// connections stayed open: the first connection it takes answers every `SET`
/// with `READONLY`, any later one (the address now leads to the new primary)
/// takes it. Returns its address and how many connections it took.
async fn a_demoted_primary() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("redis://{}/", listener.local_addr().unwrap());
    let taken = Arc::new(AtomicUsize::new(0));
    let count = taken.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let demoted = count.fetch_add(1, Ordering::SeqCst) == 0;
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut buf = [0_u8; 4096];
                while let Ok(n) = socket.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    seen.extend_from_slice(&buf[..n]);
                    // One reply for each whole command that has arrived.
                    while let Some((name, used)) = one_command(&seen) {
                        seen.drain(..used);
                        let reply: &[u8] = if name == "SET" && demoted {
                            b"-READONLY You can't write against a read only replica.\r\n"
                        } else {
                            b"+OK\r\n"
                        };
                        if socket.write_all(reply).await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    (address, taken)
}

/// The name of the first command in `bytes` (an array of bulk strings) and its
/// length, once all of it is there.
fn one_command(bytes: &[u8]) -> Option<(String, usize)> {
    fn line(bytes: &[u8], from: usize) -> Option<(usize, usize)> {
        let end = from + bytes.get(from..)?.windows(2).position(|w| w == b"\r\n")?;
        let number = std::str::from_utf8(&bytes[from + 1..end])
            .unwrap()
            .parse()
            .unwrap();
        Some((number, end + 2))
    }
    let (parts, mut at) = line(bytes, 0)?;
    let mut name = None;
    for _ in 0..parts {
        let (length, start) = line(bytes, at)?;
        let word = bytes.get(start..start + length + 2)?;
        name.get_or_insert_with(|| String::from_utf8_lossy(&word[..length]).into_owned());
        at = start + length + 2;
    }
    Some((name?, at))
}

/// After a failover the old primary, now a replica, refuses writes over
/// connections that stay open. The first refusal replaces the connection, for
/// new callers and for a handle held since before, by command and by pipeline.
#[test]
fn a_connection_to_a_demoted_primary_is_replaced_on_the_first_refused_write() {
    use std::sync::atomic::Ordering;
    run_test(async {
        for pipelined in [false, true] {
            let (address, taken) = a_demoted_primary().await;
            let client = redis::Client::open(address).unwrap();
            let mut held = client.bounded_connection().await.unwrap();
            let refused: redis::RedisResult<()> = if pipelined {
                redis::pipe()
                    .set("a", 1)
                    .set("b", 2)
                    .query_async(&mut held)
                    .await
            } else {
                redis::cmd("SET")
                    .arg("a")
                    .arg(1)
                    .query_async(&mut held)
                    .await
            };
            assert_eq!(
                refused.expect_err("a replica takes no write").kind(),
                redis::ErrorKind::ReadOnly,
                "pipelined: {pipelined}"
            );
            let mut fresh = client.bounded_connection().await.unwrap();
            for conn in [&mut fresh, &mut held] {
                let () = redis::cmd("SET")
                    .arg("a")
                    .arg(1)
                    .query_async(conn)
                    .await
                    .expect("the next write goes to the new primary");
            }
            assert_eq!(
                taken.load(Ordering::SeqCst),
                2,
                "one replacement, shared (pipelined: {pipelined})"
            );
        }
    });
}
