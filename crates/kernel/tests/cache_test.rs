#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Cache layer tests.
//!
//! Tests for the cache layer and for cache generations.

mod common;

use common::{run_test, shared_app, user_holding};
use trovato_kernel::cache::CacheLayer;
use trovato_kernel::cache::generation::{CacheKind, bump};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use uuid::Uuid;

#[test]
fn test_stage_key_live() {
    // Live stage uses bare keys
    assert_eq!(CacheLayer::stage_key("item:123", None), "item:123");
    assert_eq!(
        CacheLayer::stage_key("item:123", Some(LIVE_STAGE_ID)),
        "item:123"
    );
}

#[test]
fn test_stage_key_non_live() {
    // Non-live stages get prefixed with UUID
    let preview = Uuid::now_v7();
    let staging = Uuid::now_v7();
    assert_eq!(
        CacheLayer::stage_key("item:123", Some(preview)),
        format!("st:{preview}:item:123")
    );
    assert_eq!(
        CacheLayer::stage_key("gather:view", Some(staging)),
        format!("st:{staging}:gather:view")
    );
}

#[test]
fn test_stage_key_preserves_colons() {
    // Keys with existing colons work correctly
    let preview = Uuid::now_v7();
    assert_eq!(
        CacheLayer::stage_key("item:type:page:123", Some(preview)),
        format!("st:{preview}:item:type:page:123")
    );
}

#[test]
fn test_stage_key_empty_key() {
    // Empty keys work (edge case)
    let preview = Uuid::now_v7();
    assert_eq!(CacheLayer::stage_key("", None), "");
    assert_eq!(
        CacheLayer::stage_key("", Some(preview)),
        format!("st:{preview}:")
    );
}

#[tokio::test]
async fn test_cache_layer_creation() {
    // This test verifies the CacheLayer can be created
    // Actual caching tests require Redis
    let client = redis::Client::open(trovato_test_utils::env::redis_url()).unwrap();
    let cache = CacheLayer::new(client, Default::default());

    // The statistics come from Redis now that there is no in-process tier.
    assert!(cache.stats().await.redis_keys.is_some());
}

/// A bump clears the cache on the server that made it, too: one server polls
/// the generations like any other and drops its user cache on its own bump.
/// Here the row changes under the cache with no service call, as a write from
/// another server would, and only the bump makes it visible.
#[test]
fn a_bump_clears_this_servers_cache() {
    run_test(async {
        let app = shared_app().await;
        let (id, _) = user_holding(app, "genbump", &[]).await;
        // Creating the user bumped the user cache's generation from a
        // background task; let that clear land now, not between the read
        // below and the assertion that the cache still holds the old row.
        common::settle_cache_generations().await;
        let users = app.state.users();
        let before = users.find_by_id(id).await.unwrap().unwrap().name;

        let renamed = format!("{before}_x");
        sqlx::query("UPDATE users SET name = $1 WHERE id = $2")
            .bind(&renamed)
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(
            users.find_by_id(id).await.unwrap().unwrap().name,
            before,
            "the cache still holds the old row"
        );

        bump(CacheKind::Users);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if users.find_by_id(id).await.unwrap().unwrap().name == renamed {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the bump did not clear this server's user cache within 2 s"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });
}

// Generations across a Redis that loses data (B405). Each test runs its
// pollers on a runtime of its own and shuts that runtime down before it
// deletes what it wrote, so no poller writes the hash back after the cleanup.
// They use a Redis database of their own, so emptying the hash there clears
// nothing in the app the other tests share.

/// The Redis database the generation tests write to: not the app's, and not
/// the performance tests' (13).
const GENERATION_TEST_REDIS_DB: u32 = 12;

/// How long a test waits for a clear that must come: many polls, so a slow
/// machine does not make it flaky.
const CLEAR_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// `REDIS_URL` with its host and port, and the database number replaced.
fn redis_url_for(host_port: Option<&str>, db: u32) -> String {
    let base = trovato_test_utils::env::redis_url();
    let (base, query) = base
        .split_once('?')
        .map_or((base.as_str(), None), |(b, q)| (b, Some(q)));
    let after_scheme = base.find("://").map_or(0, |p| p + 3);
    let authority = match base[after_scheme..].find('/') {
        Some(p) => &base[after_scheme..after_scheme + p],
        None => &base[after_scheme..],
    };
    let authority = match host_port {
        // Keep any credentials in front of the host.
        Some(hp) => match authority.rsplit_once('@') {
            Some((creds, _)) => format!("{creds}@{hp}"),
            None => hp.to_string(),
        },
        None => authority.to_string(),
    };
    let url = format!("{}{authority}/{db}", &base[..after_scheme]);
    match query {
        Some(q) => format!("{url}?{q}"),
        None => url,
    }
}

fn generation_test_redis() -> redis::Client {
    redis::Client::open(redis_url_for(None, GENERATION_TEST_REDIS_DB)).unwrap()
}

/// Run `body` on a runtime of its own, shut that runtime down (stopping
/// every poller `body` spawned), then delete `keys`.
fn with_own_runtime_then_delete<F>(keys: &[&str], body: F)
where
    F: std::future::Future<Output = ()>,
{
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rt.block_on(body)));
    rt.shutdown_timeout(std::time::Duration::from_secs(5));
    let mut conn = generation_test_redis().get_connection().unwrap();
    for key in keys {
        let _: () = redis::cmd("DEL").arg(*key).query(&mut conn).unwrap();
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// Wait until `rx` reports `kind`, or [`CLEAR_DEADLINE`] passes.
async fn cleared_within_deadline(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<CacheKind>,
    kind: CacheKind,
) -> bool {
    let deadline = tokio::time::Instant::now() + CLEAR_DEADLINE;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(k)) if k == kind => return true,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return false,
        }
    }
}

/// Throw away whatever `rx` holds once the pollers have settled.
async fn drain_after_settle(rx: &mut tokio::sync::mpsc::UnboundedReceiver<CacheKind>) {
    tokio::time::sleep(trovato_kernel::cache::generation::SETTLE).await;
    while rx.try_recv().is_ok() {}
}

/// A Redis that comes back with the counter a server last saw, here because
/// the hash was emptied and bumped back up to that same value between two of
/// that server's polls, must still clear that server's cache: the bumps after
/// the loss are writes it has not seen. This is what a restart without
/// persistence followed by a few writes looks like to a poller, and what a
/// failover to a replica that lagged looks like after as many writes as it
/// lagged. Before B405 the poller compared counters only and kept serving
/// what it had.
#[test]
fn a_hash_emptied_and_bumped_back_to_the_seen_value_clears_the_other_server() {
    use trovato_kernel::cache::generation::{bump_now, spawn_watcher};
    const KEY: &str = "cache:gen";
    with_own_runtime_then_delete(&[KEY], async {
        let redis = generation_test_redis();
        let mut conn = redis.get_multiplexed_async_connection().await.unwrap();
        let _: () = redis::cmd("DEL")
            .arg(KEY)
            .query_async(&mut conn)
            .await
            .unwrap();

        // The other server: a poller that reports each kind it clears.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        spawn_watcher(redis.clone(), move |kind| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(kind);
            }
        });

        // Bump until the poller clears items: from then on it has a value
        // it saw. Its first read only records, so the first bump may be
        // absorbed by it.
        let mut synced = false;
        for _ in 0..10 {
            bump_now(&redis, &[CacheKind::Items]).await.unwrap();
            if cleared_within_deadline(&mut rx, CacheKind::Items).await {
                synced = true;
                break;
            }
        }
        assert!(synced, "the poller never cleared items after a bump");
        drain_after_settle(&mut rx).await;
        let seen: i64 = redis::cmd("HGET")
            .arg(KEY)
            .arg(CacheKind::Items.as_str())
            .query_async(&mut conn)
            .await
            .unwrap();

        // In one transaction, so it lands between two polls whatever the
        // timing: the hash is lost, then as many writes bump items as it
        // takes to reach the value the poller saw.
        let mut pipe = redis::pipe();
        pipe.atomic().del(KEY).ignore();
        for _ in 0..seen {
            pipe.hincr(KEY, CacheKind::Items.as_str(), 1).ignore();
        }
        let _: () = pipe.query_async(&mut conn).await.unwrap();

        assert!(
            cleared_within_deadline(&mut rx, CacheKind::Items).await,
            "the hash went back to items = {seen}, the value the poller had seen, \
             through {seen} new bumps, and the poller did not clear items within {CLEAR_DEADLINE:?}"
        );
    });
}

/// A TCP proxy in front of the test Redis that can be cut: while it is down
/// it closes every connection it holds and every new one at once, which is
/// what a server cut off from Redis sees.
struct RedisCut {
    addr: std::net::SocketAddr,
    down: tokio::sync::watch::Sender<bool>,
}

impl RedisCut {
    async fn start() -> Self {
        let target = {
            let client = generation_test_redis();
            match &client.get_connection_info().addr {
                redis::ConnectionAddr::Tcp(host, port) => format!("{host}:{port}"),
                other => panic!("the generation tests need a TCP Redis, not {other:?}"),
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (down, _) = tokio::sync::watch::channel(false);
        let watch = down.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut inbound, _)) = listener.accept().await else {
                    return;
                };
                let mut cut = watch.subscribe();
                if *cut.borrow() {
                    drop(inbound);
                    continue;
                }
                let target = target.clone();
                tokio::spawn(async move {
                    let Ok(mut outbound) = tokio::net::TcpStream::connect(&target).await else {
                        return;
                    };
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound) => {}
                        _ = cut.wait_for(|down| *down) => {}
                    }
                });
            }
        });
        Self { addr, down }
    }

    fn client(&self) -> redis::Client {
        redis::Client::open(redis_url_for(
            Some(&self.addr.to_string()),
            GENERATION_TEST_REDIS_DB,
        ))
        .unwrap()
    }

    fn set_down(&self, down: bool) {
        self.down.send_replace(down);
    }
}

/// A write whose bump cannot reach Redis is not lost: the writing server owes
/// the bump and its poller sends it once Redis answers, and the other server
/// then clears. Before B405 the failed bump was logged and dropped, and the
/// other server served the old value until its TTL.
#[test]
fn a_bump_that_fails_while_redis_is_unreachable_arrives_after_reconnect() {
    use trovato_kernel::cache::generation::Generations;
    let key = format!("cache:gen:test:{}", Uuid::now_v7());
    with_own_runtime_then_delete(&[key.as_str()], async {
        let cut = RedisCut::start().await;

        // The writer reaches Redis through the proxy; the other server
        // directly, so cutting the proxy cuts only the writer.
        let writer = Generations::new(cut.client(), key.clone());
        writer.spawn_watcher(|_| async {});
        let other = Generations::new(generation_test_redis(), key.clone());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        other.spawn_watcher(move |kind| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(kind);
            }
        });

        // Bump until the other server clears items: from then on it has a
        // value it saw.
        let mut synced = false;
        for _ in 0..10 {
            writer.bump(CacheKind::Items);
            if cleared_within_deadline(&mut rx, CacheKind::Items).await {
                synced = true;
                break;
            }
        }
        assert!(synced, "the other server never cleared items after a bump");
        drain_after_settle(&mut rx).await;

        // Cut the writer off, and write.
        cut.set_down(true);
        writer.bump(CacheKind::Items);
        let deadline = tokio::time::Instant::now() + CLEAR_DEADLINE;
        while !writer.owes(CacheKind::Items) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the bump sent while Redis was cut off did not fail into an owed bump"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        tokio::time::sleep(trovato_kernel::cache::generation::SETTLE).await;
        assert!(
            rx.try_recv().is_err(),
            "the other server cleared something while the writer was cut off"
        );

        // Redis answers the writer again: the owed bump goes out.
        cut.set_down(false);
        assert!(
            cleared_within_deadline(&mut rx, CacheKind::Items).await,
            "the owed bump did not reach the other server within {CLEAR_DEADLINE:?} of Redis answering"
        );
        assert!(
            !writer.owes(CacheKind::Items),
            "the bump was sent, so nothing is owed"
        );
    });
}

/// A watcher that could not read the generations when its server started
/// clears every kind on its first successful read: the server may have
/// cached something that a write elsewhere replaced before that read, and
/// with no earlier value to compare with, a changed counter looks like any
/// other.
#[test]
fn a_watcher_that_starts_while_redis_is_unreachable_clears_on_its_first_read() {
    use trovato_kernel::cache::generation::Generations;
    let key = format!("cache:gen:test:{}", Uuid::now_v7());
    with_own_runtime_then_delete(&[key.as_str()], async {
        let cut = RedisCut::start().await;
        cut.set_down(true);

        let late = Generations::new(cut.client(), key.clone());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        late.spawn_watcher(move |kind| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(kind);
            }
        });

        // Another server writes while this one cannot read.
        let writer = Generations::new(generation_test_redis(), key.clone());
        writer.bump(CacheKind::Items);
        tokio::time::sleep(trovato_kernel::cache::generation::SETTLE).await;
        assert!(
            rx.try_recv().is_err(),
            "nothing can be cleared while Redis is cut off"
        );

        cut.set_down(false);
        assert!(
            cleared_within_deadline(&mut rx, CacheKind::Items).await,
            "the first read after Redis answered did not clear items within {CLEAR_DEADLINE:?}"
        );
    });
}

/// A watcher that starts from a baseline read before its server cached
/// anything sees a write that lands between that read and its first poll.
#[test]
fn a_write_between_the_baseline_and_the_first_poll_is_cleared() {
    use trovato_kernel::cache::generation::Generations;
    let key = format!("cache:gen:test:{}", Uuid::now_v7());
    with_own_runtime_then_delete(&[key.as_str()], async {
        let server = Generations::new(generation_test_redis(), key.clone());
        server.take_baseline().await;

        let writer = Generations::new(generation_test_redis(), key.clone());
        writer.bump(CacheKind::Users);
        let redis = generation_test_redis();
        let mut conn = redis.get_multiplexed_async_connection().await.unwrap();
        let deadline = tokio::time::Instant::now() + CLEAR_DEADLINE;
        loop {
            let users: Option<i64> = redis::cmd("HGET")
                .arg(&key)
                .arg(CacheKind::Users.as_str())
                .query_async(&mut conn)
                .await
                .unwrap();
            if users.is_some() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the bump never landed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        server.spawn_watcher(move |kind| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(kind);
            }
        });
        assert!(
            cleared_within_deadline(&mut rx, CacheKind::Users).await,
            "the write after the baseline was not cleared within {CLEAR_DEADLINE:?}"
        );
    });
}

/// A clear that did not take (its reload from Postgres failed, so the old
/// entries are still served) is tried again on the next poll, without
/// waiting for another write to bump the kind.
#[test]
fn a_clear_that_did_not_take_is_tried_again_without_a_new_bump() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use trovato_kernel::cache::generation::Generations;
    let key = format!("cache:gen:test:{}", Uuid::now_v7());
    with_own_runtime_then_delete(&[key.as_str()], async {
        let server = Generations::new(generation_test_redis(), key.clone());
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&attempts);
        // No baseline: the first read clears every kind, and the first
        // clear of items fails.
        server.spawn_watcher(move |kind| {
            let counted = std::sync::Arc::clone(&counted);
            async move {
                if kind != CacheKind::Items {
                    return true;
                }
                counted.fetch_add(1, Ordering::SeqCst) > 0
            }
        });

        let deadline = tokio::time::Instant::now() + CLEAR_DEADLINE;
        while attempts.load(Ordering::SeqCst) < 2 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the failed clear of items was not tried again within {CLEAR_DEADLINE:?} \
                 ({} attempt(s))",
                attempts.load(Ordering::SeqCst)
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        tokio::time::sleep(trovato_kernel::cache::generation::SETTLE).await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "once a clear takes it is not tried again"
        );
    });
}

/// Two servers' pollers on one Redis, both started from a baseline so their
/// first read clears nothing, each reporting what it is told to drop.
async fn two_scoped_servers(
    key: &str,
) -> (
    std::sync::Arc<trovato_kernel::cache::generation::Generations>,
    std::sync::Arc<trovato_kernel::cache::generation::Generations>,
    tokio::sync::mpsc::UnboundedReceiver<trovato_kernel::cache::generation::Invalidation>,
    tokio::sync::mpsc::UnboundedReceiver<trovato_kernel::cache::generation::Invalidation>,
) {
    use trovato_kernel::cache::generation::Generations;
    let writer = Generations::new(generation_test_redis(), key);
    let other = Generations::new(generation_test_redis(), key);
    writer.take_baseline().await;
    other.take_baseline().await;
    let (wtx, wrx) = tokio::sync::mpsc::unbounded_channel();
    let (otx, orx) = tokio::sync::mpsc::unbounded_channel();
    writer.spawn_watcher_scoped(move |inv| {
        let wtx = wtx.clone();
        async move {
            let _ = wtx.send(inv);
        }
    });
    other.spawn_watcher_scoped(move |inv| {
        let otx = otx.clone();
        async move {
            let _ = otx.send(inv);
        }
    });
    (writer, other, wrx, orx)
}

/// Everything a poller reports within a few polls.
async fn reported(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<trovato_kernel::cache::generation::Invalidation>,
) -> Vec<trovato_kernel::cache::generation::Invalidation> {
    tokio::time::sleep(trovato_kernel::cache::generation::SETTLE).await;
    let mut seen = Vec::new();
    while let Ok(inv) = rx.try_recv() {
        seen.push(inv);
    }
    seen
}

/// BG62: a bump for one blog tells every server, the writing one included, to
/// drop that blog's entries of the kind and nothing else: no whole kind, no
/// other blog.
#[test]
fn a_bump_for_one_blog_reaches_every_server_as_that_blog_only() {
    use trovato_kernel::cache::generation::Invalidation;
    let key = format!("cache:gen:test:{}", Uuid::now_v7());
    let stream = format!("{key}:scoped");
    with_own_runtime_then_delete(&[key.as_str(), stream.as_str()], async {
        let (writer, other, mut wrx, mut orx) = two_scoped_servers(&key).await;
        let (blog_a, blog_b) = (Uuid::now_v7(), Uuid::now_v7());
        writer.bump_tenant(CacheKind::Items, blog_a);
        writer.bump_tenant(CacheKind::Items, blog_a);
        writer.bump_tenant(CacheKind::Permissions, blog_a);
        for rx in [&mut wrx, &mut orx] {
            let got = reported(rx).await;
            assert!(got.contains(&Invalidation::Tenant(CacheKind::Items, blog_a)));
            assert!(got.contains(&Invalidation::Tenant(CacheKind::Permissions, blog_a)));
            // A repeated bump is one clear within a poll and may be two across
            // polls: no more than that, and nothing else.
            let distinct: std::collections::HashSet<_> = got.iter().copied().collect();
            assert_eq!(distinct.len(), 2, "{got:?}");
            assert!(
                !got.iter().any(|i| matches!(i, Invalidation::Kind(_))
                    || i == &Invalidation::Tenant(CacheKind::Items, blog_b)),
                "only blog A's entries may be dropped: {got:?}"
            );
        }
        // A bump of the whole kind still reaches both as the whole kind.
        other.bump(CacheKind::Items);
        for rx in [&mut wrx, &mut orx] {
            let got = reported(rx).await;
            assert_eq!(got, [Invalidation::Kind(CacheKind::Items)]);
        }
    });
}

/// A bump for one blog that could not reach Redis is owed and sent once
/// Redis answers, as a bump of the blog and not of the whole kind.
#[test]
fn a_bump_for_one_blog_that_fails_is_owed_and_arrives() {
    use trovato_kernel::cache::generation::{Generations, Invalidation};
    let key = format!("cache:gen:test:{}", Uuid::now_v7());
    let stream = format!("{key}:scoped");
    with_own_runtime_then_delete(&[key.as_str(), stream.as_str()], async {
        let cut = RedisCut::start().await;
        let writer = Generations::new(cut.client(), key.clone());
        writer.take_baseline().await;
        writer.spawn_watcher(|_| async {});
        let other = Generations::new(generation_test_redis(), key.clone());
        other.take_baseline().await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        other.spawn_watcher_scoped(move |inv| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(inv);
            }
        });
        let blog = Uuid::now_v7();
        cut.set_down(true);
        writer.bump_tenant(CacheKind::Items, blog);
        let deadline = tokio::time::Instant::now() + CLEAR_DEADLINE;
        while !writer.owes_tenant(CacheKind::Items, blog) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the failed bump was not owed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(reported(&mut rx).await.is_empty());
        cut.set_down(false);
        let deadline = tokio::time::Instant::now() + CLEAR_DEADLINE;
        let mut got = Vec::new();
        while got.is_empty() && tokio::time::Instant::now() < deadline {
            got = reported(&mut rx).await;
        }
        assert_eq!(got, [Invalidation::Tenant(CacheKind::Items, blog)]);
        assert!(!writer.owes_tenant(CacheKind::Items, blog));
    });
}

/// A stream entry this server cannot read says nothing about which blog
/// changed, so it clears every kind, as a Redis reset does.
#[test]
fn an_unreadable_per_blog_bump_clears_every_kind() {
    use trovato_kernel::cache::generation::Generations;
    let key = format!("cache:gen:test:{}", Uuid::now_v7());
    let stream = format!("{key}:scoped");
    with_own_runtime_then_delete(&[key.as_str(), stream.as_str()], async {
        let other = Generations::new(generation_test_redis(), key.clone());
        other.take_baseline().await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        other.spawn_watcher_scoped(move |inv| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(inv);
            }
        });
        let mut conn = generation_test_redis()
            .get_multiplexed_async_connection()
            .await
            .unwrap();
        let _: String = redis::cmd("XADD")
            .arg(&stream)
            .arg("*")
            .arg("k")
            .arg("no_such_kind")
            .arg("t")
            .arg(Uuid::now_v7().to_string())
            .query_async(&mut conn)
            .await
            .unwrap();
        let got = reported(&mut rx).await;
        assert_eq!(got.len(), CacheKind::ALL.len());
    });
}

/// A stream that lost entries without the hash noticing (the key evicted, or
/// evicted and made again by a later write) is a shortfall against the count
/// the writers kept, so every kind is cleared rather than the blogs' entries
/// the stream no longer names.
#[test]
fn a_stream_that_lost_entries_clears_every_kind() {
    use trovato_kernel::cache::generation::Generations;
    let key = format!("cache:gen:test:{}", Uuid::now_v7());
    let stream = format!("{key}:scoped");
    with_own_runtime_then_delete(&[key.as_str(), stream.as_str()], async {
        let other = Generations::new(generation_test_redis(), key.clone());
        other.take_baseline().await;
        let mut conn = generation_test_redis()
            .get_multiplexed_async_connection()
            .await
            .unwrap();
        // What a writer does: an entry and the count, together.
        let add = |blog: Uuid| {
            let mut pipe = redis::pipe();
            pipe.atomic()
                .cmd("XADD")
                .arg(&stream)
                .arg("*")
                .arg("k")
                .arg("items")
                .arg("t")
                .arg(blog.to_string())
                .ignore()
                .hincr(&key, "_scoped_seq", 1)
                .ignore();
            pipe
        };
        add(Uuid::now_v7())
            .query_async::<()>(&mut conn)
            .await
            .unwrap();
        let _: () = redis::cmd("DEL")
            .arg(&stream)
            .query_async(&mut conn)
            .await
            .unwrap();
        // Made again by a later write, so the stream is not simply absent.
        add(Uuid::now_v7())
            .query_async::<()>(&mut conn)
            .await
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        other.spawn_watcher_scoped(move |inv| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(inv);
            }
        });
        let got = reported(&mut rx).await;
        assert_eq!(got.len(), CacheKind::ALL.len(), "{got:?}");
    });
}
