//! A lock on install-wide state that holds across processes: [`SiteLock`].
//!
//! A test that changes something every other test can see (a `site_config`
//! key, a built-in role's grants, a plugin's `plugin_status` row, a shared
//! queue) takes its turn with that state. A file-level
//! `static LOCK: tokio::sync::Mutex<()>` gives that turn against the other
//! tests of its own process only. Two processes of one binary on one
//! database (the flake gate's two lanes, two local shards) each took their
//! own mutex and changed the row at once: one copy restored a setting in the
//! middle of the other's assertions, and a save-and-restore pair that
//! interleaved left the other copy's value behind for later targets.
//!
//! A [`SiteLock`] takes the in-process lock first, so the tests of one
//! process queue without a database connection each, and then a PostgreSQL
//! advisory lock under its name, on a connection of its own, which every
//! process on the database shares. It waits for the advisory lock by asking
//! again every few milliseconds on an idle connection rather than blocking
//! in a statement, so a waiter never holds the snapshot a concurrent index
//! build waits for. Both are held until the running test's
//! cleanups have run, as [`crate::hold_until_cleanup`] holds a guard, so the
//! cleanup that puts the state back runs inside the turn.
//!
//! The advisory key is the one [`crate::hold_across_processes`] takes for the
//! same name, so the two meet. Name a lock for the state it guards, not for
//! the file: every test, in any file, that changes `upload_limits` takes
//! `SiteLock::new("upload_limits")`, and they exclude each other.

use std::cell::RefCell;
use std::collections::HashMap;

use sqlx::{Connection, PgConnection};
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// How long a waiting [`SiteLock`] leaves its connection idle before it asks
/// for the advisory lock again (see `SiteLock::take`).
const ASK_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_millis(20);

/// How the running test holds a [`SiteLock`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Held {
    Shared,
    Exclusive,
}

thread_local! {
    /// The locks the test on this thread holds, by name.
    ///
    /// [`crate::run_test`] polls a test's body on libtest's own thread for that
    /// test, and its cleanups run there too, so this is per test. It makes a
    /// second `hold` of a lock the test already holds a no-op: a helper that
    /// takes the lock may be called twice in one test, and a second advisory
    /// lock on another connection would wait for the first forever.
    static HELD: RefCell<HashMap<&'static str, Held>> = RefCell::new(HashMap::new());
}

/// The thread's record that a [`SiteLock::hold_while`] holds the lock alone,
/// removed when dropped.
struct Recorded(&'static str);

impl Recorded {
    fn new(name: &'static str) -> Self {
        Self::with(name, Held::Exclusive)
    }

    fn with(name: &'static str, how: Held) -> Self {
        HELD.with(|held| held.borrow_mut().insert(name, how));
        Self(name)
    }
}

impl Drop for Recorded {
    fn drop(&mut self) {
        HELD.with(|held| held.borrow_mut().remove(self.0));
    }
}

/// The in-process guard a turn keeps, dropped after the advisory lock goes.
/// Never read: holding it is the point.
enum LocalGuard {
    Shared(RwLockReadGuard<'static, ()>),
    Exclusive(RwLockWriteGuard<'static, ()>),
}

/// A turn with install-wide state, exclusive against every test of every
/// process on the database that takes the same name. See the module docs.
///
/// ```ignore
/// static LIMITS: common::SiteLock = common::SiteLock::new("upload_limits");
///
/// LIMITS.hold().await; // before the cleanup that restores the setting
/// ```
pub struct SiteLock {
    name: &'static str,
    local: RwLock<()>,
}

impl SiteLock {
    /// A lock named for the state it guards.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            local: RwLock::const_new(()),
        }
    }

    /// The name, which is also the advisory lock's.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Hold the lock alone until the running test's cleanups have run.
    ///
    /// Call it before registering any cleanup that touches the guarded state:
    /// cleanups run last-registered-first, so the lock is released after
    /// them. A test that already holds it alone gets it again at once.
    ///
    /// # Panics
    ///
    /// When the test holds it shared already (a shared turn cannot become an
    /// exclusive one without letting another writer in between), or when the
    /// database cannot be reached.
    pub async fn hold(&'static self) {
        match self.held() {
            Some(Held::Exclusive) => return,
            Some(Held::Shared) => panic!(
                "SiteLock {:?}: this test holds it shared and asked for it alone; take it alone first",
                self.name
            ),
            None => {}
        }
        let guard = LocalGuard::Exclusive(self.local.write().await);
        self.take(guard, Held::Exclusive).await;
    }

    /// Hold the lock shared until the running test's cleanups have run: any
    /// number of shared holders at once, never beside an exclusive one. For a
    /// test that reads the guarded state and must not see it change.
    ///
    /// # Panics
    ///
    /// When the database cannot be reached.
    pub async fn hold_shared(&'static self) {
        if self.held().is_some() {
            return;
        }
        let guard = LocalGuard::Shared(self.local.read().await);
        self.take(guard, Held::Shared).await;
    }

    /// Hold the lock alone while `body` runs, and release it when `body`
    /// returns: for code that is not a [`crate::run_test`] body, whose
    /// cleanups never run (a test on a runtime of its own, a thread that
    /// builds an app). Inside a test that already holds the lock alone, just
    /// runs `body`. A `hold` or `hold_while` of the same lock inside `body`
    /// runs on this turn, which ends when `body` returns.
    ///
    /// # Panics
    ///
    /// As [`SiteLock::hold`].
    pub async fn hold_while<T>(&'static self, body: impl std::future::Future<Output = T>) -> T {
        match self.held() {
            Some(Held::Exclusive) => return body.await,
            Some(Held::Shared) => panic!(
                "SiteLock {:?}: this test holds it shared and asked for it alone; take it alone first",
                self.name
            ),
            None => {}
        }
        let guard = self.local.write().await;
        let conn = self.acquire(Held::Exclusive).await;
        // Recorded as held while `body` runs, so a helper in `body` that takes
        // the same lock runs on this turn instead of waiting for it; the
        // record goes when `body` ends, even by a panic.
        let recorded = Recorded::new(self.name);
        let out = body.await;
        drop(recorded);
        release(self.name, Held::Exclusive, conn).await;
        drop(guard);
        out
    }

    /// Hold the lock shared while `body` runs and release it when `body`
    /// returns: [`SiteLock::hold_while`] for a reader. For code that reads the
    /// guarded state once and keeps what it read (an app that snapshots a
    /// setting as it is built), so a writer in the other process never leaves
    /// its value in the app. Inside a test that already holds the lock, in
    /// either mode, just runs `body`.
    ///
    /// # Panics
    ///
    /// When the database cannot be reached.
    pub async fn hold_shared_while<T>(
        &'static self,
        body: impl std::future::Future<Output = T>,
    ) -> T {
        if self.held().is_some() {
            return body.await;
        }
        let guard = self.local.read().await;
        let conn = self.acquire(Held::Shared).await;
        // Recorded as held shared while `body` runs, so a nested exclusive
        // request is rejected instead of waiting on this turn's own guard;
        // the record goes when `body` ends, even by a panic.
        let recorded = Recorded::with(self.name, Held::Shared);
        let out = body.await;
        drop(recorded);
        release(self.name, Held::Shared, conn).await;
        drop(guard);
        out
    }

    fn held(&self) -> Option<Held> {
        HELD.with(|held| held.borrow().get(self.name).copied())
    }

    /// Connect and take the advisory lock, waiting on an idle connection.
    async fn acquire(&self, how: Held) -> PgConnection {
        // The database the test was pointed at, never a default: taking a
        // lock migrates it.
        trovato_test_utils::env::load_dotenv();
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| panic!("SiteLock {:?}: DATABASE_URL must be set", self.name));
        // Migrate before taking or waiting: the first process on a fresh
        // database migrates while the second may already wait here.
        crate::ensure_database_migrated(&url).await;
        let mut conn = PgConnection::connect(&url)
            .await
            .unwrap_or_else(|e| panic!("SiteLock {:?}: connect: {e}", self.name));
        // Wait by asking, not by blocking in `pg_advisory_lock`. A backend
        // blocked in a statement holds a snapshot, and `CREATE INDEX
        // CONCURRENTLY` (a migration, a field index the kernel builds) waits
        // for every snapshot to end: a holder building one would wait for the
        // waiter, which waits for the holder. Between two asks this
        // connection is idle, in no transaction, and nothing waits on it.
        let try_lock = match how {
            Held::Exclusive => "SELECT pg_try_advisory_lock(hashtextextended($1, 0))",
            Held::Shared => "SELECT pg_try_advisory_lock_shared(hashtextextended($1, 0))",
        };
        loop {
            let got: bool = sqlx::query_scalar(try_lock)
                .bind(self.name)
                .fetch_one(&mut conn)
                .await
                .unwrap_or_else(|e| panic!("SiteLock {:?}: lock: {e}", self.name));
            if got {
                break;
            }
            tokio::time::sleep(ASK_AGAIN_AFTER).await;
        }
        conn
    }

    async fn take(&'static self, guard: LocalGuard, how: Held) {
        let conn = self.acquire(how).await;
        HELD.with(|held| held.borrow_mut().insert(self.name, how));
        let name = self.name;
        crate::defer_cleanup(move || async move {
            release(name, how, conn).await;
            HELD.with(|held| held.borrow_mut().remove(name));
            drop(guard);
        });
    }
}

/// Give the advisory lock back and close its connection. Closing the session
/// would release the lock too; unlocking first hands it on without waiting
/// for the server to see the close.
async fn release(name: &'static str, how: Held, mut conn: PgConnection) {
    let unlock = match how {
        Held::Exclusive => "SELECT pg_advisory_unlock(hashtextextended($1, 0))",
        Held::Shared => "SELECT pg_advisory_unlock_shared(hashtextextended($1, 0))",
    };
    let _ = sqlx::query(unlock).bind(name).execute(&mut conn).await;
    let _ = conn.close().await;
}
