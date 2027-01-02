//! Who waits for whom, for `profile_waits_test` and `profile_save_waits_test`, through
//! `#[path]`.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use sqlx::PgPool;

pub async fn backend(conn: &mut sqlx::PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .unwrap()
}

/// Until `asked` answers. One that never does hangs: the test says what it
/// waited for, rather than run until something stops it. No other test waits by
/// the clock, and none is quicker or slower for this.
pub async fn until<T>(what: &str, mut asked: impl AsyncFnMut() -> Option<T>) -> T {
    let hangs = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(answer) = asked().await {
            return answer;
        }
        assert!(
            std::time::Instant::now() < hangs,
            "it hangs: {what} did not come about"
        );
        tokio::task::yield_now().await;
    }
}

/// The session that waits for a lock one of `holders` has, in a statement that
/// says `says`: the one of `run`, not any other on a shared database. An index that
/// another test builds concurrently waits for every open transaction by its virtual
/// id, and is none. `None` when `run` ended without.
pub async fn waiter<T>(
    db: &PgPool,
    run: &tokio::task::JoinHandle<T>,
    holders: &[i32],
    says: &str,
) -> Option<i32> {
    until(&format!("a wait for the lock by `{says}`"), async || {
        let ended = run.is_finished();
        // As who signed in: the role a session takes sees no other's statement.
        let mut asking = db.begin().await.unwrap();
        sqlx::raw_sql("SET LOCAL ROLE NONE")
            .execute(&mut *asking)
            .await
            .unwrap();
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE datname = current_database() \
             AND pid <> ALL($1) AND pg_blocking_pids(pid) && $1 \
             AND position($2 IN query) > 0 \
             AND EXISTS (SELECT 1 FROM pg_locks l WHERE l.pid = pg_stat_activity.pid \
               AND NOT l.granted AND l.locktype <> 'virtualxid') LIMIT 1",
        )
        .bind(holders)
        .bind(says)
        .fetch_optional(&mut *asking)
        .await
        .unwrap();
        asking.rollback().await.unwrap();
        found.map(Some).or(ended.then_some(None))
    })
    .await
}

/// Until `run` waits for a lock `holder` has, in a statement that says `says`:
/// whether it does. `false` when it ended without.
pub async fn waits_for<T>(
    db: &PgPool,
    run: &tokio::task::JoinHandle<T>,
    holder: i32,
    says: &str,
) -> bool {
    waiter(db, run, &[holder], says).await.is_some()
}
