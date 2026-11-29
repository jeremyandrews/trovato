#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B349: a gather-backed page must stay served while the periodic reload
//! that keeps its query registry fresh is running.
//!
//! The production background task (`AppState::new`, `crates/kernel/src/state.rs`)
//! wakes once every `ttl_gather_queries` and calls `GatherService::reload_from_db`.
//! The queries registered at startup all got their cache entry at the same
//! instant, so when the cache's own time-to-live equals that same interval,
//! the first tick lands exactly when every entry is due to expire: a concurrent
//! lookup can observe the registry as empty for as long as the reload's
//! database round trip takes. This test reproduces that race directly against
//! `GatherService`, the layer that owns the cache and the reload, without going
//! through HTTP.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use trovato_kernel::gather::{
    CategoryService, GatherConfig, GatherExtensionRegistry, GatherQuery, GatherService,
    QueryDefinition, QueryDisplay,
};
use trovato_test_utils::ScratchDb;

/// Builds a `GatherService` whose registry cache's time-to-live equals its
/// reload interval, exactly as `AppState::new` builds the production one from
/// one `CACHE_TTL_GATHER_QUERIES` value.
async fn gather_with_ttl(label: &str, ttl: Duration) -> (ScratchDb, Arc<GatherService>) {
    let db = ScratchDb::create(label).await;
    let pool = db.pool().clone();
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("run kernel migrations");

    let categories =
        CategoryService::new(pool.clone(), Duration::from_secs(60), Default::default());
    let gather = GatherService::new(
        pool,
        categories,
        Arc::new(GatherExtensionRegistry::new()),
        GatherConfig {
            ttl,
            max_page_size: 100,
            access: Default::default(),
        },
        None,
        None,
        Default::default(),
    );
    (db, gather)
}

/// Drives the exact race the kernel's background task creates: register a
/// query (as startup's `load_queries` does), then run `reload_from_db` (what
/// the periodic task calls on its first tick) at the instant the cache's own
/// TTL says the entry is due to expire, while a concurrent reader hammers
/// `get_query` throughout. A route backed by this registry must never see it
/// come up empty while the query is still registered in the database.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gather_query_lookup_never_misses_across_the_reload_race() {
    let ttl = Duration::from_millis(80);
    let (_db, gather) = gather_with_ttl("gather_reload_race", ttl).await;

    gather
        .register_query(GatherQuery {
            query_id: "race_q".to_string(),
            label: "Race Q".to_string(),
            description: None,
            definition: QueryDefinition::default(),
            display: QueryDisplay::default(),
            plugin: "core".to_string(),
            created: 0,
            changed: 0,
        })
        .await
        .expect("register query");

    assert!(
        gather.get_query("race_q").is_some(),
        "the query must be visible right after registering it"
    );

    let missed = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let gather = gather.clone();
        let missed = missed.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                if gather.get_query("race_q").is_none() {
                    missed.store(true, Ordering::Relaxed);
                }
                tokio::task::yield_now().await;
            }
        })
    };

    // Mirrors the production task: sleep the interval, then reload. The
    // reload's database round trip is where the registry, with the bug, sits
    // empty: the entry already expired by its TTL, and the fresh copy has not
    // landed yet.
    tokio::time::sleep(ttl).await;
    gather.reload_from_db().await.expect("reload from db");

    stop.store(true, Ordering::Relaxed);
    reader.await.expect("reader task");

    assert!(
        !missed.load(Ordering::Relaxed),
        "a concurrent lookup saw the registered query disappear while the \
         periodic reload was refreshing the registry"
    );
}
