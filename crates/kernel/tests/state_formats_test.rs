#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Shared state written by one release and read by the release next to it
//! (B553): a cache entry in a later format is a miss that is left in place, a
//! kernel job from a later release is left for it, and a session written
//! before this change still loads.
//!
//! The other formats' committed samples are read by the unit test
//! `state_formats` in the library; the mail and timer cases are in
//! `mail_queue_test` and `timer_test`, beside their helpers.

mod common;

use common::{defer_cleanup, run_test, shared_app};
use redis::AsyncCommands;
use trovato_kernel::batch::{
    BATCH_QUEUE_NAME, GATHER_EXPORT_QUEUE_NAME, KERNEL_BATCH_PLUGIN, KERNEL_GATHER_EXPORT_PLUGIN,
};
use trovato_kernel::cache::CacheLayer;
use trovato_kernel::cache::page::{Lookup, PageCache};
use trovato_kernel::content::comment_kind;
use trovato_kernel::services::catalogue_split;
use uuid::Uuid;

const LATER: &str = "v2:written by a later release";

async fn redis() -> redis::aio::MultiplexedConnection {
    redis::Client::open(trovato_test_utils::env::redis_url())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap()
}

/// A key of this test's own, deleted when it ends.
async fn own_key(prefix: &str) -> String {
    let key = format!("{prefix}b553:{}", Uuid::now_v7().simple());
    let k = key.clone();
    defer_cleanup(move || async move {
        let _: Result<(), _> = redis().await.del(k).await;
    });
    key
}

#[test]
fn a_cache_value_in_a_later_format_is_a_miss_and_is_kept() {
    run_test(async {
        let client = redis::Client::open(trovato_test_utils::env::redis_url()).unwrap();
        let cache = CacheLayer::new(client, Default::default());
        let key = own_key("").await;
        let _: () = redis().await.set(&key, LATER).await.unwrap();

        assert_eq!(cache.get(&key).await, None);
        assert_eq!(cache.get_many(std::slice::from_ref(&key)).await, vec![None]);
        cache.set(&key, "older", 60, &[]).await;
        let kept: String = redis().await.get(&key).await.unwrap();
        assert_eq!(kept, LATER, "the later release's entry is not overwritten");
    });
}

#[test]
fn a_cache_value_from_before_formats_were_numbered_still_reads() {
    run_test(async {
        let client = redis::Client::open(trovato_test_utils::env::redis_url()).unwrap();
        let cache = CacheLayer::new(client, Default::default());
        let key = own_key("").await;
        let _: () = redis().await.set(&key, "[\"unnumbered\"]").await.unwrap();

        assert_eq!(cache.get(&key).await.as_deref(), Some("[\"unnumbered\"]"));
        cache.set(&key, "mine", 60, &[]).await;
        assert_eq!(cache.get(&key).await.as_deref(), Some("mine"));
    });
}

#[test]
fn a_page_in_a_later_format_is_a_miss_and_is_kept() {
    run_test(async {
        let client = redis::Client::open(trovato_test_utils::env::redis_url()).unwrap();
        let pages = PageCache::new(client, Default::default(), 60);
        let key = own_key(trovato_kernel::cache::page::KEY_PREFIX).await;
        let site = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        let _: () = redis().await.set(&key, LATER).await.unwrap();

        // A purge by another process between lookup and store also refuses
        // the store, for another reason: try until one passed without.
        for _ in 0..20 {
            let Lookup::Miss {
                purges: Some(purges),
            } = pages.lookup(&key, site).await
            else {
                panic!("a later format is a miss");
            };
            let stored = pages
                .store(
                    &key,
                    site,
                    purges,
                    200,
                    "text/html",
                    None,
                    "<p>older</p>".to_string(),
                    vec!["site".to_string()],
                    false,
                )
                .await;
            assert!(!stored);
            let (on_site, everywhere): (Option<u64>, Option<u64>) = redis()
                .await
                .mget(&[
                    trovato_kernel::cache::page::site_purges_key(site),
                    trovato_kernel::cache::page::NETWORK_PURGES_KEY.to_string(),
                ])
                .await
                .unwrap();
            let now = trovato_kernel::cache::page::Purges {
                site: on_site.unwrap_or(0),
                network: everywhere.unwrap_or(0),
            };
            if now == purges {
                let kept: String = redis().await.get(&key).await.unwrap();
                assert_eq!(kept, LATER, "the later release's page is not overwritten");
                return;
            }
        }
        panic!("every store met a purge");
    });
}

/// A kernel job whose payload a later release wrote is given back unclaimed,
/// its attempt not counted, for a server of that release to run.
#[test]
fn a_kernel_job_from_a_later_release_is_left_for_it() {
    run_test(async {
        let app = shared_app().await;
        for (plugin, queue) in [
            (KERNEL_BATCH_PLUGIN, BATCH_QUEUE_NAME),
            (KERNEL_GATHER_EXPORT_PLUGIN, GATHER_EXPORT_QUEUE_NAME),
            (comment_kind::QUEUE_PLUGIN, comment_kind::QUEUE_NAME),
            (
                catalogue_split::VECTORS_PLUGIN,
                catalogue_split::VECTORS_QUEUE,
            ),
        ] {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
                 VALUES ($1, $2, $3, extract(epoch FROM now())::bigint) RETURNING id",
            )
            .bind(plugin)
            .bind(queue)
            .bind(serde_json::json!({ "v": 2, "job": "a later shape" }))
            .fetch_one(&app.db)
            .await
            .unwrap();
            let pool = app.db.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM plugin_queue WHERE id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            });

            let cron = app.state.cron();
            match plugin {
                KERNEL_BATCH_PLUGIN => cron.drain_batch_jobs().await,
                KERNEL_GATHER_EXPORT_PLUGIN => cron.drain_gather_export_jobs().await,
                catalogue_split::VECTORS_PLUGIN => cron.drain_search_vectors().await,
                _ => cron.drain_comment_deletes().await,
            }
            .unwrap();

            // Another process's drain may hold the claim for a moment.
            let mut row: Option<(String, i32)> = None;
            for _ in 0..100 {
                row = sqlx::query_as(
                    "SELECT status, attempts FROM plugin_queue \
                     WHERE id = $1 AND next_attempt_at > extract(epoch FROM now())::bigint",
                )
                .bind(id)
                .fetch_optional(&app.db)
                .await
                .unwrap();
                if row.as_ref().is_some_and(|(status, _)| status == "ready") {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            assert_eq!(
                row,
                Some(("ready".to_string(), 0)),
                "{plugin}: kept, ready later, no attempt counted"
            );
        }
    });
}

/// A session the previous release wrote (taken from a server built from `main`
/// before formats were numbered) loads through today's store, and each value
/// the kernel keeps in it reads as the type it is read as.
#[test]
fn a_session_written_by_the_previous_release_still_loads() {
    use tower_sessions::SessionStore;
    use tower_sessions::session::Id;
    run_test(async {
        let sample = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/state-formats/session-record.msgpack"
        ))
        .unwrap();
        let id = Id::default();
        let key = id.to_string();
        let _: () = redis().await.set(&key, sample).await.unwrap();
        let k = key.clone();
        defer_cleanup(move || async move {
            let _: Result<(), _> = redis().await.del(k).await;
        });

        let pool =
            trovato_kernel::session::create_session_pool(&trovato_test_utils::env::redis_url())
                .await
                .unwrap();
        let record = tower_sessions_redis_store::RedisStore::new(pool)
            .load(&id)
            .await
            .unwrap()
            .expect("the record decodes");
        let value = |name: &str| record.data.get(name).cloned().unwrap_or_default();
        serde_json::from_value::<Uuid>(value("user_id")).unwrap();
        serde_json::from_value::<Uuid>(value("device_id")).unwrap();
        assert!(serde_json::from_value::<bool>(value("session_registered")).unwrap());
        let tokens = serde_json::from_value::<Vec<String>>(value("csrf_tokens")).unwrap();
        assert!(
            tokens.iter().all(|t| t.split(':').count() == 2),
            "{tokens:?}"
        );
    });
}

/// A worker that gives a later release's job back after its lease ran out and
/// another worker claimed the job again leaves that claim alone.
#[test]
fn a_stale_worker_does_not_give_back_another_workers_claim() {
    use trovato_kernel::cron::{QUEUE_CLAIM_SQL, QUEUE_LEAVE_SQL};
    run_test(async {
        let app = shared_app().await;
        let plugin = format!("b553_{}", Uuid::now_v7().simple());
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ($1, 'default', '{\"v\": 2}', extract(epoch FROM now())::bigint) \
             RETURNING id",
        )
        .bind(&plugin)
        .fetch_one(&app.db)
        .await
        .unwrap();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM plugin_queue WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
        let now = chrono::Utc::now().timestamp();
        // The first claim's lease has already run out; the second takes it.
        for lease_until in [now - 1, now + 300] {
            sqlx::query(QUEUE_CLAIM_SQL)
                .bind(&plugin)
                .bind(lease_until)
                .bind(now)
                .bind(1_i64)
                .bind("default")
                .execute(&app.db)
                .await
                .unwrap();
        }
        let leave = |attempts: i32| {
            sqlx::query(QUEUE_LEAVE_SQL)
                .bind(id)
                .bind(now + 60)
                .bind(attempts)
                .execute(&app.db)
        };
        let row = || {
            sqlx::query_as::<_, (String, i32)>(
                "SELECT status, attempts FROM plugin_queue WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&app.db)
        };

        assert_eq!(leave(1).await.unwrap().rows_affected(), 0);
        assert_eq!(row().await.unwrap(), ("claimed".to_string(), 2));
        assert_eq!(leave(2).await.unwrap().rows_affected(), 1);
        assert_eq!(row().await.unwrap(), ("ready".to_string(), 1));
    });
}
