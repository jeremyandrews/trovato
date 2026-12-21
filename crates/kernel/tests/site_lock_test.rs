#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `common::SiteLock`: a turn taken with `hold_while` is the turn of any code
//! that runs inside it, and the advisory lock is free again when it ends.

mod common;

use common::{SiteLock, run_test};
use sqlx::Connection;

/// A lock of this test's own: a name no other test or process takes, so
/// whether its advisory key is free says what this test did.
fn own_lock() -> &'static SiteLock {
    let name: &'static str = Box::leak(common::owned_name("site_lock_test").into_boxed_str());
    Box::leak(Box::new(SiteLock::new(name)))
}

/// Whether another connection could take the lock's advisory key now; takes
/// it and lets it go again when it could.
async fn free_elsewhere(name: &str) -> bool {
    trovato_test_utils::env::load_dotenv();
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let mut conn = sqlx::PgConnection::connect(&url).await.expect("connect");
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
        .bind(name)
        .fetch_one(&mut conn)
        .await
        .expect("try the lock");
    if got {
        sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
            .bind(name)
            .execute(&mut conn)
            .await
            .expect("let the lock go");
    }
    conn.close().await.ok();
    got
}

#[test]
fn a_helper_taking_the_lock_inside_hold_while_runs_on_the_same_turn() {
    run_test(async {
        let lock = own_lock();
        let ran = lock
            .hold_while(async {
                assert!(
                    !free_elsewhere(lock.name()).await,
                    "hold_while holds the advisory lock while its body runs"
                );
                // A helper of the body that takes the same lock, both ways.
                let inner = lock.hold_while(async { "inner" }).await;
                lock.hold().await;
                inner
            })
            .await;
        assert_eq!(ran, "inner");
        assert!(
            free_elsewhere(lock.name()).await,
            "the advisory lock is free once hold_while returns"
        );
    });
}

#[test]
fn hold_after_hold_while_takes_a_turn_of_its_own() {
    run_test(async {
        let lock = own_lock();
        lock.hold_while(async {}).await;
        lock.hold().await;
        assert!(
            !free_elsewhere(lock.name()).await,
            "a hold after hold_while returned takes the advisory lock again"
        );
    });
}

#[test]
fn hold_shared_while_holds_the_key_shared_and_lets_it_go() {
    run_test(async {
        let lock = own_lock();
        let ran = lock
            .hold_shared_while(async {
                assert!(
                    !free_elsewhere(lock.name()).await,
                    "a reader holds the advisory key while its body runs"
                );
                // A nested read, and a nested hold of the same turn's mode.
                lock.hold_shared_while(async { "inner" }).await
            })
            .await;
        assert_eq!(ran, "inner");
        assert!(
            free_elsewhere(lock.name()).await,
            "the advisory key is free once the body returns"
        );
        // Taking it for writing afterwards works: the shared record is gone.
        lock.hold_while(async {}).await;
    });
}

#[test]
fn an_exclusive_request_inside_hold_shared_while_is_rejected_not_deadlocked() {
    run_test(async {
        let lock = own_lock();
        let nested = tokio::spawn(async move {
            lock.hold_shared_while(async {
                lock.hold_while(async {}).await;
            })
            .await;
        });
        let err = nested.await.expect_err("the upgrade panics");
        assert!(err.is_panic());
        // The record went with the unwind: the lock can be taken alone now.
        lock.hold_while(async {}).await;
        assert!(free_elsewhere(lock.name()).await);
    });
}
