//! A Postgres database created for one test and dropped when that test ends.
//!
//! # Why it drops itself
//!
//! Three test files had their own copy of create-use-drop, and all three
//! dropped the database on the last line of the test body. That is the line a
//! failing assertion skips, so every red run left a database behind on the
//! server — fourteen of them on one developer machine before anybody looked,
//! each a full migrated schema. The teardown belongs in [`Drop`], where
//! unwinding runs it too.
//!
//! Migrations are deliberately not run here: that would mean depending on the
//! kernel from a crate the kernel dev-depends on. The caller runs them, which
//! is one line and keeps the dependency pointing one way.

use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection, PgPool};
use uuid::Uuid;

/// The first key of the advisory lock that marks a kept template in use; the
/// second is `hashtext(<database name>)`.
const TEMPLATE_LOCK_CLASS: i32 = 0x7E57_DB01;

/// `name` as a quoted SQL identifier, any `"` in it doubled.
fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Hold the in-use lock for the template `name` until the process exits, on a
/// thread of its own: the lock lives as long as the connection, and the
/// connection as long as the thread, which waits forever. Returns once the
/// lock is held.
fn hold_while_running(server_url: &str, name: &str) {
    let url = format!("{server_url}/postgres");
    let name = name.to_string();
    let (held, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime for the template lock");
        rt.block_on(async move {
            let mut conn = PgConnection::connect(&url)
                .await
                .expect("connect to hold the template lock");
            sqlx::query("SELECT pg_advisory_lock($1, hashtext($2))")
                .bind(TEMPLATE_LOCK_CLASS)
                .bind(&name)
                .execute(&mut conn)
                .await
                .expect("take the template lock");
            let _ = held.send(());
            std::future::pending::<()>().await;
            drop(conn);
        });
    });
    wait.recv().expect("the template lock was not taken");
}

/// The templates to drop when this process exits: server URL and name.
static DROP_AT_EXIT: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// Drop every database in [`DROP_AT_EXIT`]. The C runtime calls it as the
/// process exits, after a passing run and a failing one alike.
///
/// Nothing here may panic, for a panic cannot leave an `extern "C"` function;
/// what cannot be dropped is left for the next run's [`ScratchDb::drop_stale`].
extern "C" fn drop_templates_at_exit() {
    let templates = DROP_AT_EXIT
        .lock()
        .map(|mut list| std::mem::take(&mut *list))
        .unwrap_or_default();
    // A thread of its own: the exiting thread's thread locals, which a tokio
    // runtime needs, may be gone. A panic in it ends there.
    let dropper = std::thread::Builder::new().spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        rt.block_on(async move {
            for (server_url, name) in templates {
                if let Ok(mut admin) =
                    PgConnection::connect(&format!("{server_url}/postgres")).await
                {
                    let _ = admin
                        .execute(AssertSqlSafe(format!(
                            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                            quote_ident(&name)
                        )))
                        .await;
                }
            }
        });
    });
    if let Ok(dropper) = dropper {
        let _ = dropper.join();
    }
}

/// A database created for one test, dropped when this value is.
pub struct ScratchDb {
    /// Connection URL of the server, without the database name.
    server_url: String,
    name: String,
    pool: Option<PgPool>,
}

impl ScratchDb {
    /// Create a database named for `label`, and connect to it.
    ///
    /// Unmigrated: the caller decides what schema it wants, which for the
    /// kernel's own tests is `trovato_kernel::db::run_migrations(db.pool())`.
    ///
    /// # Panics
    ///
    /// If `DATABASE_URL` is unset, or the server refuses the creation.
    pub async fn create(label: &str) -> Self {
        Self::create_with(label, "").await
    }

    /// Create a database named for `label` as a copy of `template`, and
    /// connect to it.
    ///
    /// For a fixture that takes seconds to build and that every test of a
    /// file needs afresh: build it once in a scratch database, keep that with
    /// [`ScratchDb::keep_as_template`], and copy it for each test. Postgres
    /// copies the files, so the copy has the template's rows, indexes and
    /// planner statistics exactly.
    ///
    /// # Panics
    ///
    /// If `DATABASE_URL` is unset, or the server refuses the creation (as it
    /// does while anybody is connected to `template`).
    pub async fn create_from_template(label: &str, template: &str) -> Self {
        Self::create_with(label, &format!(" TEMPLATE {}", quote_ident(template))).await
    }

    async fn create_with(label: &str, clause: &str) -> Self {
        let database_url = crate::env::database_url();

        // Split `postgres://user:pass@host:port/dbname` into server and name,
        // tolerating a query string after the database name.
        let without_query = database_url
            .split_once('?')
            .map_or(database_url.as_str(), |(base, _)| base);
        let cut = without_query
            .rfind('/')
            .expect("DATABASE_URL must include a database name");
        let server_url = without_query[..cut].to_string();

        let name = format!("trovato_{label}_{}", Uuid::now_v7().simple());

        let mut admin = PgConnection::connect(&format!("{server_url}/postgres"))
            .await
            .expect("failed to connect to the postgres maintenance database");
        admin
            .execute(AssertSqlSafe(format!(
                "CREATE DATABASE {}{clause}",
                quote_ident(&name)
            )))
            .await
            .unwrap_or_else(|e| panic!("failed to create scratch database {name}: {e}"));
        drop(admin);

        let pool = PgPool::connect(&format!("{server_url}/{name}"))
            .await
            .expect("failed to connect to the scratch database");

        Self {
            server_url,
            name,
            pool: Some(pool),
        }
    }

    /// Drop every database `create(label)` made more than five minutes ago that
    /// nobody is connected to.
    ///
    /// For a scratch database held in a `static`, which Rust never drops: the
    /// next run clears what the last one left. A database in use by a run
    /// going on now has a connection, so it is left alone.
    ///
    /// # Panics
    ///
    /// If `DATABASE_URL` is unset or the server cannot be reached.
    pub async fn drop_stale(label: &str) {
        Self::drop_stale_older_than(label, std::time::Duration::from_secs(5 * 60)).await;
    }

    /// [`ScratchDb::drop_stale`], for databases made more than `age` ago.
    ///
    /// A database kept with [`ScratchDb::keep_as_template`] by a process still
    /// running is left alone whatever its age: it has no connection of its
    /// own, but its process holds a lock that says it is in use.
    ///
    /// # Panics
    ///
    /// If `DATABASE_URL` is unset or the server cannot be reached.
    pub async fn drop_stale_older_than(label: &str, age: std::time::Duration) {
        let database_url = crate::env::database_url();
        let without_query = database_url
            .split_once('?')
            .map_or(database_url.as_str(), |(base, _)| base);
        let cut = without_query
            .rfind('/')
            .expect("DATABASE_URL must include a database name");
        let server_url = &without_query[..cut];
        let mut admin = PgConnection::connect(&format!("{server_url}/postgres"))
            .await
            .expect("failed to connect to the postgres maintenance database");
        let prefix = format!("trovato_{label}_");
        let pattern = format!("{}%", prefix.replace('_', "\\_"));
        let listed: Vec<String> = sqlx::query_scalar(
            "SELECT datname FROM pg_database d WHERE datname LIKE $1 \
             AND NOT EXISTS (SELECT 1 FROM pg_stat_activity a WHERE a.datname = d.datname) \
             AND NOT EXISTS (SELECT 1 FROM pg_locks l WHERE l.locktype = 'advisory' \
                             AND l.granted AND l.objsubid = 2 \
                             AND l.classid = $2::int4::oid \
                             AND l.objid = hashtext(d.datname)::oid)",
        )
        .bind(&pattern)
        .bind(TEMPLATE_LOCK_CLASS)
        .fetch_all(&mut admin)
        .await
        .expect("list stale scratch databases");
        // Only names `create(label)` makes, so `perf` does not match `perf_x_...`,
        // and only ones made a while ago: a run that has created its database
        // but not yet connected to it has no connection to protect it.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let stale = listed.into_iter().filter(|name| {
            name.strip_prefix(&prefix)
                .and_then(|id| Uuid::try_parse(id).ok())
                .and_then(|id| id.get_timestamp())
                .is_some_and(|ts| {
                    let (secs, nanos) = ts.to_unix();
                    let made_ms = u128::from(secs) * 1000 + u128::from(nanos / 1_000_000);
                    now_ms.saturating_sub(made_ms) > age.as_millis()
                })
        });
        // No `FORCE`: a run that connects between the list and the drop keeps
        // its database, because a plain drop refuses one in use.
        for name in stale {
            let _ = admin
                .execute(AssertSqlSafe(format!(
                    "DROP DATABASE IF EXISTS {}",
                    quote_ident(&name)
                )))
                .await;
        }
    }

    /// Close this database's connections and keep it, for
    /// [`ScratchDb::create_from_template`]; returns its name.
    ///
    /// Nothing drops it afterwards, as nothing drops a scratch database held
    /// in a `static`: call [`ScratchDb::drop_stale`] with the same label before
    /// creating it, and the next run clears what this one left.
    ///
    /// Until this process exits, a connection to the maintenance database
    /// holds an advisory lock named for the template, and `drop_stale` leaves
    /// a locked template alone: a run that takes longer than the stale age
    /// does not lose its template to an overlapping run's cleanup.
    pub async fn keep_as_template(mut self) -> String {
        hold_while_running(&self.server_url, &self.name);
        if let Some(pool) = self.pool.take() {
            // Waits for every connection to close: Postgres refuses to copy a
            // database anybody is connected to.
            pool.close().await;
        }
        // `Drop` does nothing for a database whose name has been taken.
        std::mem::take(&mut self.name)
    }

    /// [`ScratchDb::keep_as_template`], and drop the database when this
    /// process exits.
    ///
    /// Rust drops no `static`, and a test binary has no end of its own to
    /// clean up at, so the C runtime's `atexit` does it, whether the tests
    /// passed or failed. A process that was killed runs nothing: call
    /// [`ScratchDb::drop_stale`] first here too.
    ///
    /// # Panics
    ///
    /// If the template lock cannot be taken, or `atexit` refuses.
    pub async fn keep_as_template_until_exit(self) -> String {
        unsafe extern "C" {
            fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
        }
        static EXIT_DROP_REGISTERED: std::sync::Once = std::sync::Once::new();

        DROP_AT_EXIT
            .lock()
            .expect("the list of templates to drop")
            .push((self.server_url.clone(), self.name.clone()));
        EXIT_DROP_REGISTERED.call_once(|| {
            // SAFETY: `atexit` is the C standard library's, which std links on
            // every platform, declared here with its own signature; the
            // callback is a plain function that never unwinds.
            let refused = unsafe { atexit(drop_templates_at_exit) };
            assert_eq!(refused, 0, "atexit refused the template cleanup");
        });
        self.keep_as_template().await
    }

    /// The pool connected to this database.
    pub fn pool(&self) -> &PgPool {
        self.pool.as_ref().expect("scratch pool was already closed")
    }

    /// The database's name on the server.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The full connection URL of this database.
    pub fn url(&self) -> String {
        format!("{}/{}", self.server_url, self.name)
    }
}

impl Drop for ScratchDb {
    fn drop(&mut self) {
        // Dropping the pool closes it; `WITH (FORCE)` deals with any connection
        // the test left open elsewhere.
        self.pool.take();

        let server_url = std::mem::take(&mut self.server_url);
        let name = std::mem::take(&mut self.name);
        if name.is_empty() {
            // Kept with `keep_as_template`.
            return;
        }

        // A dedicated thread with its own runtime. `Drop` here runs inside the
        // test's runtime, where `Runtime::block_on` panics, and dropping a
        // database is work that has to be awaited. Joined, so the database is
        // gone before the test function returns.
        let _ = std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                if let Ok(mut admin) =
                    PgConnection::connect(&format!("{server_url}/postgres")).await
                {
                    let _ = admin
                        .execute(AssertSqlSafe(format!(
                            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                            quote_ident(&name)
                        )))
                        .await;
                }
            });
        })
        .join();
    }
}

#[cfg(test)]
mod tests {
    use super::quote_ident;

    #[test]
    fn an_identifier_is_quoted_and_its_quotes_doubled() {
        assert_eq!(quote_ident("trovato_x_1"), r#""trovato_x_1""#);
        assert_eq!(quote_ident(r#"a" OR "b"#), r#""a"" OR ""b""#);
    }
}
