//! Writing rows past a table's own triggers, as its owner may.
//!
//! A test does this to make rows the triggers refuse now, as data from before a
//! rule, or thousands of rows whose triggers would cost more than the test. A
//! replica session (`session_replication_role`) would skip the triggers too, but
//! only a superuser may start one, and it skips the foreign keys as well. The
//! role of the tests is no superuser (`docker/postgres/init`).

use std::time::{Duration, Instant};

use sqlx::{AssertSqlSafe, PgPool, Postgres, Transaction};

/// How long one try waits for the tables. Shorter than PostgreSQL's
/// `deadlock_timeout` (1 s), so two sessions that lock the tables in another
/// order never end in a deadlock: this one lets go first and tries again.
const LOCK_TRY: &str = "SET LOCAL lock_timeout = '200ms'";

/// The code of a statement that ran out of `lock_timeout`.
const LOCK_NOT_AVAILABLE: &str = "55P03";

/// A transaction in which the triggers of `tables` are off, but for the foreign
/// keys. End it with [`commit_with_triggers`]; one that is dropped changes
/// nothing. Nobody else writes to `tables` meanwhile, and no other session runs
/// without the triggers.
///
/// # Panics
///
/// If the tables are not free within a minute, or this role does not own them.
pub async fn begin_without_triggers(
    pool: &PgPool,
    tables: &[&str],
) -> Transaction<'static, Postgres> {
    let lock = format!(
        "LOCK TABLE {} IN SHARE ROW EXCLUSIVE MODE",
        tables.join(", ")
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let mut tx = pool.begin().await.expect("begin without triggers");
        sqlx::query(LOCK_TRY)
            .execute(&mut *tx)
            .await
            .expect("set the lock timeout");
        match sqlx::query(AssertSqlSafe(lock.clone()))
            .execute(&mut *tx)
            .await
        {
            Ok(_) => {
                sqlx::query("SET LOCAL lock_timeout = DEFAULT")
                    .execute(&mut *tx)
                    .await
                    .expect("reset the lock timeout");
                switch(&mut tx, tables, "DISABLE").await;
                return tx;
            }
            Err(sqlx::Error::Database(e))
                if e.code().as_deref() == Some(LOCK_NOT_AVAILABLE) && Instant::now() < deadline =>
            {
                tx.rollback().await.expect("let the tables go");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => panic!("lock {tables:?} to write without triggers: {e}"),
        }
    }
}

/// Turn the triggers of `tables` on again and commit.
///
/// # Panics
///
/// If the commit fails.
pub async fn commit_with_triggers(mut tx: Transaction<'static, Postgres>, tables: &[&str]) {
    switch(&mut tx, tables, "ENABLE").await;
    tx.commit().await.expect("commit without triggers");
}

async fn switch(tx: &mut Transaction<'static, Postgres>, tables: &[&str], how: &str) {
    for table in tables {
        sqlx::query(AssertSqlSafe(format!(
            "ALTER TABLE {table} {how} TRIGGER USER"
        )))
        .execute(&mut **tx)
        .await
        .unwrap_or_else(|e| panic!("{how} the triggers of {table}: {e}"));
    }
}
