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

use crate::login_role::{act_as_login_role, force_drop};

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
    hold_lock_while_running(server_url, name, "pg_advisory_lock");
}

/// [`hold_while_running`] with the lock function `take`.
fn hold_lock_while_running(server_url: &str, name: &str, take: &'static str) {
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
            sqlx::query(AssertSqlSafe(format!("SELECT {take}($1, hashtext($2))")))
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
    blocking(|| wait.recv()).expect("the template lock was not taken");
}

/// The scratch databases to drop when this process exits.
static DROP_AT_EXIT: std::sync::Mutex<Vec<ScratchDb>> = std::sync::Mutex::new(Vec::new());

/// How many of [`DROP_AT_EXIT`] are dropped at once. Their checkpoints then
/// run together, and two test processes that exit side by side still hold a
/// handful of the server's connections, not one per database.
const EXIT_DROP_LANES: usize = 4;

/// Put `db` in [`DROP_AT_EXIT`], and have the C runtime drop it as this
/// process exits.
///
/// # Panics
///
/// If `atexit` refuses.
fn drop_at_process_exit(db: ScratchDb) {
    unsafe extern "C" {
        fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
    }
    static EXIT_DROP_REGISTERED: std::sync::Once = std::sync::Once::new();

    EXIT_DROP_REGISTERED.call_once(|| {
        // SAFETY: `atexit` is the C standard library's, which std links on
        // every platform, declared here with its own signature; the callback
        // is a plain function that never unwinds.
        let refused = unsafe { atexit(drop_databases_at_exit) };
        assert_eq!(refused, 0, "atexit refused the database cleanup");
    });
    DROP_AT_EXIT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(db);
}

/// Drop every database in [`DROP_AT_EXIT`], on [`EXIT_DROP_LANES`] threads
/// that each take the next one left until none is. The C runtime calls it as
/// the process exits, after a passing run and a failing one alike.
///
/// What cannot be dropped is left for the next [`ScratchRun::begin_scratch_run`].
extern "C" fn drop_databases_at_exit() {
    // A panic cannot leave an `extern "C"` function.
    let _ = std::panic::catch_unwind(|| {
        let databases = std::sync::Mutex::new(
            std::mem::take(
                &mut *DROP_AT_EXIT
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            )
            .into_iter(),
        );
        std::thread::scope(|scope| {
            for _ in 0..EXIT_DROP_LANES {
                scope.spawn(|| {
                    loop {
                        let next = databases
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .next();
                        let Some(mut db) = next else { break };
                        // No runtime runs on this thread, so the drop can
                        // block here rather than on a thread of its own.
                        db.pool.take();
                        let server_url = std::mem::take(&mut db.server_url);
                        let name = std::mem::take(&mut db.name);
                        drop_database_blocking(&server_url, &name);
                    }
                });
            }
        });
    });
}

/// `DROP DATABASE name WITH (FORCE)` on the server at `server_url`, on a
/// runtime of this thread's own, ignoring any failure: what is left behind
/// the next [`ScratchRun::begin_scratch_run`] drops.
///
/// Must not be called from inside a Tokio runtime, where `block_on` panics.
fn drop_database_blocking(server_url: &str, name: &str) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    rt.block_on(async move {
        if let Ok(mut admin) = PgConnection::connect(&format!("{server_url}/postgres")).await
            && act_as_login_role(&mut admin).await.is_ok()
        {
            let _ = force_drop(&mut admin, name).await;
        }
    });
}

/// The scratch databases of one test process, told apart from every other
/// process's by a tag in their names.
///
/// While the process lives it holds an advisory lock named for the tag, which
/// the server releases when the process ends, however it ends. So a database
/// whose tag nobody holds has no owner left, and the next process can drop it
/// at once: it need not wait until the database is old enough to be nobody's,
/// as [`ScratchDb::drop_stale`] must.
pub struct ScratchRun {
    tag: String,
}

/// What a [`ScratchRun`] tag starts with; eight hexadecimal digits follow.
const RUN_TAG_PREFIX: &str = "run";

/// The most of a label that fits in a [`ScratchRun::scratch_label`]. Postgres cuts a
/// name at 63 bytes; `trovato_`, the tag, two underscores and the id take 53.
const RUN_LABEL_MAX: usize = 10;

impl ScratchRun {
    /// Take this process's tag and its lock, then drop every database of a
    /// run that has ended without dropping its own.
    ///
    /// Call it once per process, before creating the first database.
    ///
    /// # Panics
    ///
    /// If `DATABASE_URL` is unset or the server cannot be reached.
    pub async fn begin_scratch_run() -> Self {
        let id = Uuid::now_v7().simple().to_string();
        // The end of a version 7 id is random; its start is the time.
        let tag = format!("{RUN_TAG_PREFIX}{}", &id[id.len() - 8..]);

        let database_url = crate::env::database_url();
        let without_query = database_url
            .split_once('?')
            .map_or(database_url.as_str(), |(base, _)| base);
        let (server_url, _) = without_query
            .rsplit_once('/')
            .expect("DATABASE_URL must include a database name");
        // Before the first database exists, so that no other process ever
        // sees one of them without its lock.
        hold_while_running(server_url, &tag);

        let mut admin = PgConnection::connect(&format!("{server_url}/postgres"))
            .await
            .expect("failed to connect to the postgres maintenance database");
        let ownerless: Vec<String> = sqlx::query_scalar(
            "SELECT datname FROM pg_database d WHERE datname ~ $1 \
             AND NOT EXISTS (SELECT 1 FROM pg_locks l WHERE l.locktype = 'advisory' \
                             AND l.granted AND l.objsubid = 2 \
                             AND l.classid = $2::int4::oid \
                             AND l.objid = hashtext(split_part(d.datname, '_', 2))::oid)",
        )
        .bind(format!("^trovato_{RUN_TAG_PREFIX}[0-9a-f]{{8}}_"))
        .bind(TEMPLATE_LOCK_CLASS)
        .fetch_all(&mut admin)
        .await
        .expect("list the databases of ended runs");
        act_as_login_role(&mut admin)
            .await
            .expect("act as the login role");
        for name in ownerless {
            // `IF EXISTS`: another process may be clearing the same ones.
            let _ = force_drop(&mut admin, &name).await;
        }
        Self { tag }
    }

    /// The label to create a database of this run with
    /// ([`ScratchDb::create`], [`ScratchDb::create_from_template`]): the tag
    /// and as much of `label` as leaves the name whole.
    pub fn scratch_label(&self, label: &str) -> String {
        let cut = label.floor_char_boundary(RUN_LABEL_MAX);
        format!("{}_{}", self.tag, &label[..cut])
    }
}

/// What the name of a standing template starts with; its key follows.
const STANDING_PREFIX: &str = "trovato_standing_";

/// What the comment on a standing template starts with; the time it was made, in
/// seconds since 1970, follows. Only a database that says so is ever dropped, so
/// one that somebody else named alike stays.
const STANDING_MARK: &str = "trovato standing template, made ";

/// How long a standing template that no process uses is kept.
const STANDING_KEPT_SECS: i64 = 24 * 60 * 60;

/// The name of the template `key`, for [`ScratchDb::create_from_template`]:
/// built by the first process on this server that asks for it, and then used by
/// every later one.
///
/// For a database that depends on nothing but its key, which names what it was
/// built from (a hash of the migrations): a CI shard runs some hundred test
/// processes against one server, and each used to build its own (B686). `build`
/// fills the empty database it is given. Two processes that ask at once take
/// turns, and a build that failed or was killed leaves nothing under the
/// template's name: the database gets it only once it is complete.
///
/// A process holds a shared lock on each template it uses. Whoever builds one
/// drops those made more than a day ago that nobody holds, and no database that
/// was not made here, whatever its name.
///
/// # Panics
///
/// If `DATABASE_URL` is unset, the server cannot be reached, or `build` panics.
pub async fn standing_template<F, Fut>(run: &ScratchRun, key: &str, build: F) -> String
where
    F: FnOnce(PgPool) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let name = format!("{STANDING_PREFIX}{key}");
    assert!(name.len() <= 63, "{name} is longer than a database's name");
    let database_url = crate::env::database_url();
    let without_query = database_url
        .split_once('?')
        .map_or(database_url.as_str(), |(base, _)| base);
    let (server_url, _) = without_query
        .rsplit_once('/')
        .expect("DATABASE_URL must include a database name");
    // Before the look whether it exists, so nobody drops it in between.
    hold_lock_while_running(server_url, &name, "pg_advisory_lock_shared");
    let mut admin = PgConnection::connect(&format!("{server_url}/postgres"))
        .await
        .expect("failed to connect to the postgres maintenance database");
    if database_exists(&mut admin, &name).await {
        return name;
    }
    // One builder at a time; the lock goes with the connection.
    sqlx::query("SELECT pg_advisory_lock($1, hashtext($2))")
        .bind(TEMPLATE_LOCK_CLASS)
        .bind(format!("build {name}"))
        .execute(&mut admin)
        .await
        .expect("wait for another builder of the template");
    if database_exists(&mut admin, &name).await {
        return name;
    }
    drop_old_standing(&mut admin, &format!("{server_url}/postgres")).await;
    let mut db = ScratchDb::create(&run.scratch_label("standing")).await;
    build(db.pool().clone()).await;
    if let Some(pool) = db.pool.take() {
        // Postgres renames and copies only a database nobody is connected to.
        pool.close().await;
    }
    for sql in [
        // That it is one, and when it was made, for `drop_old_standing`.
        format!(
            "COMMENT ON DATABASE {} IS '{STANDING_MARK}{}'",
            quote_ident(&db.name),
            unix_now()
        ),
        format!(
            "ALTER DATABASE {} RENAME TO {}",
            quote_ident(&db.name),
            quote_ident(&name)
        ),
    ] {
        admin
            .execute(AssertSqlSafe(sql))
            .await
            .unwrap_or_else(|e| panic!("failed to keep {name}: {e}"));
    }
    // `Drop` does nothing for a database whose name has been taken.
    db.name.clear();
    name
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

async fn database_exists(admin: &mut PgConnection, name: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
        .bind(name)
        .fetch_one(admin)
        .await
        .expect("look for the template")
}

/// Drop the standing templates older than [`STANDING_KEPT_SECS`] that no
/// process holds. A database without [`STANDING_MARK`] is not ours to drop.
async fn drop_old_standing(admin: &mut PgConnection, maintenance_url: &str) {
    let old: Vec<String> = sqlx::query_scalar(
        "SELECT d.datname::text FROM pg_database d \
         WHERE starts_with(d.datname, $1) \
         AND substring(shobj_description(d.oid, 'pg_database') \
                       FROM '^' || $3 || '([0-9]{1,18})$')::bigint < $2",
    )
    .bind(STANDING_PREFIX)
    .bind(unix_now() - STANDING_KEPT_SECS)
    .bind(STANDING_MARK)
    .fetch_all(&mut *admin)
    .await
    .expect("list the standing templates");
    for name in old {
        // Exclusive while it is dropped: refused when a process uses it, and a
        // process that comes for it meanwhile waits and then builds its own.
        let Ok(mut conn) = PgConnection::connect(maintenance_url).await else {
            return;
        };
        let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1, hashtext($2))")
            .bind(TEMPLATE_LOCK_CLASS)
            .bind(&name)
            .fetch_one(&mut conn)
            .await
            .unwrap_or(false);
        if free {
            let _ = conn
                .execute(AssertSqlSafe(format!(
                    "DROP DATABASE IF EXISTS {}",
                    quote_ident(&name)
                )))
                .await;
        }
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

    /// [`ScratchDb::create_from_template`], with Postgres copying the
    /// template's files as they are (`STRATEGY FILE_COPY`) rather than writing
    /// every page of the copy to its log, the default since Postgres 15.
    ///
    /// For a test file that makes many copies and drops them with
    /// [`ScratchDb::drop_at_exit`]: a copy made this way has nothing left to
    /// write out at a later checkpoint, where a logged copy leaves every page
    /// for the next one, and Postgres checkpoints for every `DROP DATABASE`.
    /// Measured on `config_import_test`, its 55 copies cost the server about
    /// 360 MB of log a run the default way.
    ///
    /// # Panics
    ///
    /// As [`ScratchDb::create_from_template`].
    pub async fn create_from_template_file_copy(label: &str, template: &str) -> Self {
        Self::create_with(
            label,
            &format!(" TEMPLATE {} STRATEGY FILE_COPY", quote_ident(template)),
        )
        .await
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

    /// Close this database's connections and keep it, for
    /// [`ScratchDb::create_from_template`], until this process exits; returns
    /// its name.
    ///
    /// Rust drops no `static`, and a test binary has no end of its own to
    /// clean up at, so the C runtime's `atexit` does it, whether the tests
    /// passed or failed. A process that was killed runs nothing: create the
    /// database with a [`ScratchRun`]'s label, and the next run clears it.
    ///
    /// # Panics
    ///
    /// If `atexit` refuses.
    pub async fn keep_until_exit(mut self) -> String {
        if let Some(pool) = self.pool.take() {
            // Waits for every connection to close: Postgres refuses to copy a
            // database anybody is connected to.
            pool.close().await;
        }
        let name = self.name.clone();
        drop_at_process_exit(self);
        name
    }

    /// Release this value's handle on the database's pool now and drop the
    /// database when this process exits, with the template
    /// [`ScratchDb::keep_until_exit`] keeps, instead of now. A clone of the
    /// pool held elsewhere keeps its connections until it is dropped; the drop
    /// at exit forces off any still open then.
    ///
    /// For a test file whose tests each take a copy of one template, several
    /// at once. Postgres checkpoints for every `DROP DATABASE`, and the
    /// checkpoint writes out what every other database still alive has
    /// changed, so a test that drops its copy as it ends waits for the copies
    /// the tests beside it have just made. Dropped at exit, after every test,
    /// the copies are dropped whether the tests passed or failed; a process
    /// that was killed leaves them to the next
    /// [`ScratchRun::begin_scratch_run`], as long as they were created with
    /// its label.
    ///
    /// Every copy a process hands over stays on the server until it exits, so
    /// this suits a file with a fixed, modest number of tests (fifty five
    /// copies for `config_import_test`), not one that makes copies in a loop.
    ///
    /// # Panics
    ///
    /// If `atexit` refuses.
    pub fn drop_at_exit(mut self) {
        // Only this handle: a clone held elsewhere closes when it is dropped,
        // and the drop at exit forces off whatever is still connected.
        self.pool.take();
        drop_at_process_exit(self);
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
        let dropping = std::thread::spawn(move || drop_database_blocking(&server_url, &name));
        let _ = blocking(|| dropping.join());
    }
}

/// Run `wait`, which blocks this thread, without stopping the tests beside this
/// one.
///
/// On a worker of a shared runtime the other tasks, and the sockets, are handed
/// to another worker first. Otherwise a neighbour can be stopped halfway through
/// signing in to the server, and `DROP DATABASE` waits for every session that is
/// signing in: each then waits for the other, until the server gives up on the
/// sign in after a minute.
fn blocking<T>(wait: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(runtime) if runtime.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(wait)
        }
        _ => wait(),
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

    /// The one worker waits for what only another task of the runtime can bring.
    #[test]
    fn a_wait_on_a_worker_lets_the_other_tasks_go_on() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let (started, start) = tokio::sync::oneshot::channel();
        runtime.spawn(async move {
            start.await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            send.send("brought").unwrap();
        });
        let waits = runtime.spawn(async move {
            started.send(()).unwrap();
            super::blocking(|| receive.recv_timeout(std::time::Duration::from_secs(10)))
        });
        assert_eq!(runtime.block_on(waits).unwrap(), Ok("brought"));
    }

    /// A name Postgres would cut loses the end of its id, and one cut inside a
    /// character would not be cut at all.
    #[test]
    fn a_run_label_always_leaves_the_name_whole() {
        let run = super::ScratchRun {
            tag: "run0123abcd".into(),
        };
        for (label, expected) in [
            ("short", "run0123abcd_short"),
            ("translation_orphan", "run0123abcd_translatio"),
            ("ninebytesé", "run0123abcd_ninebytes"),
            ("ééééééé", "run0123abcd_ééééé"),
        ] {
            let got = run.scratch_label(label);
            assert_eq!(got, expected);
            let name = format!("trovato_{got}_{}", uuid::Uuid::nil().simple());
            assert!(name.len() <= 63, "{name} is {} bytes", name.len());
        }
    }
}
