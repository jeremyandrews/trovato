#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Common test utilities for integration tests.
//!
//! This module provides test infrastructure that uses the REAL kernel code,
//! not mock implementations. This ensures tests verify actual behavior.
//!
//! A single [`TestApp`] instance is shared across all tests via [`shared_app`]
//! to avoid exhausting virtual memory — each wasmtime pooling allocator
//! reserves ~64 GB of address space.
//!
//! ## Runtime Safety
//!
//! The shared `TestApp` is initialized on a long-lived, multi-threaded Tokio
//! runtime that outlives any individual `#[tokio::test]` runtime. This prevents
//! 500 errors from session-layer Redis connections being dropped when the
//! initializing test's runtime shuts down.

#![allow(dead_code)]

pub mod ai_stub;
pub mod background_flood;
pub mod comments;
pub mod db_probe;
pub mod import_fixture;
pub mod menu_links;
pub mod migrated_db;
pub mod own_site;
pub mod perf;
pub mod plugin_copy;
pub mod plugin_turns;
pub mod search_index;
pub mod semantic;
pub mod shared_type;
pub mod site_lock;
pub mod smtp_sink;
pub mod tags;
pub mod tiles;
pub mod triggers;

pub use site_lock::SiteLock;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use trovato_kernel::{AppState, Config, ConfigStorage};

/// Shared Tokio runtime that outlives all individual test runtimes.
///
/// PgPool and Redis connections need an active I/O driver. By keeping this
/// runtime alive for the entire test binary, the shared `TestApp`'s connections
/// remain valid across all tests.
///
/// All tests run on this runtime via [`run_test`] to prevent cross-runtime
/// connection migration (connections opened on one runtime becoming stale
/// when that runtime shuts down).
pub static SHARED_RT: std::sync::LazyLock<tokio::runtime::Runtime> =
    std::sync::LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("Failed to build shared test runtime")
    });

/// Advisory-lock key guarding the shared conference fixture seeding.
///
/// `ensure_conference_type` / `ensure_conference_items` are check-then-insert,
/// and their "Idempotent — safe to call from any test" promise was false under
/// concurrency: three `gather_semantic_test` tests call the seeder in parallel,
/// two observe `EXISTS = false` in the same window, and both insert. On a virgin
/// database that file alone reliably produced TWO of each conference, which is
/// what made `tutorial_test`'s "exactly 3 hand-created conferences" assertion
/// fail under `cargo test --all` while passing in isolation.
///
/// A Postgres advisory lock rather than a process-local mutex, deliberately:
/// every test binary shares one database, so the mutual exclusion has to be in
/// the database. That also matters more than it used to — CI now runs the test
/// targets in three shards, so what serializes them has to work across
/// processes.
const CONFERENCE_SEED_LOCK: i64 = 0x_C0FF_EE00_0001;

/// Global shared test app — initialized once on the shared runtime, reused
/// by every test.
static SHARED_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Where every app of this test process builds its search index.
///
/// The name is this process's alone. A process id by itself is not: the system
/// hands ids out again, and a process that got a used one found an earlier
/// run's published index there. `/search` then left the search to the browser,
/// so a test that counts searches on the server failed.
static PAGEFIND_DIR: std::sync::LazyLock<std::path::PathBuf> =
    std::sync::LazyLock::new(new_pagefind_dir);

/// A search index directory that no earlier process can have used.
fn new_pagefind_dir() -> std::path::PathBuf {
    std::env::temp_dir()
        .join(format!(
            "trovato-test-pagefind-{}-{}",
            std::process::id(),
            uuid::Uuid::now_v7().simple()
        ))
        .join("pagefind")
}

/// Get a reference to the shared [`TestApp`].
///
/// The app is lazily initialized on first call and reused thereafter.
/// Initialization runs on a dedicated multi-thread Tokio runtime (via
/// `SHARED_RT`) so that async resources survive across tests.
///
/// # Panics
///
/// When the caller does not run on the shared runtime, as the body of
/// [`run_test`] does. Its pool opens connections as they are asked for, and one
/// opened on a `#[tokio::test]` runtime would die with that test, in the pool
/// every later test draws from.
pub async fn shared_app() -> &'static TestApp {
    assert_eq!(
        tokio::runtime::Handle::current().id(),
        SHARED_RT.handle().id(),
        "shared_app() belongs to the shared runtime: use #[test] with common::run_test, \
         not #[tokio::test]"
    );
    SHARED_APP.get_or_init(|| {
        // Use the shared runtime's handle to initialize inside a
        // separate OS thread (avoiding nested block_on).
        let handle = SHARED_RT.handle().clone();
        std::thread::spawn(move || {
            handle.block_on(TestApp::build(|_| {}, false, false, SHARED_POOL_SIZE))
        })
        .join()
        .expect("TestApp init thread panicked")
    })
}

/// A handle to the shared runtime, for test files that need to initialize their
/// own app on it (see `recovery_plugin_flow_test`).
pub fn shared_runtime_handle() -> tokio::runtime::Handle {
    SHARED_RT.handle().clone()
}

/// Run an async test body on [`SHARED_RT`].
///
/// Using a single runtime for all tests prevents the "Tokio context is being
/// shutdown" error that occurs when PgPool connections opened on one
/// `#[tokio::test]` runtime are reused by another after the first shuts down.
///
/// It is also where anything the test registered with [`defer_cleanup`] is
/// awaited, including while a failing assert unwinds — which is the point:
/// teardown written at the bottom of a test body is teardown that is skipped on
/// exactly the run where it mattered.
///
/// `f` need not be `Send`: it is polled on the calling thread alone, and asking
/// made rustc check the whole future of every test for nothing (B575cc).
pub fn run_test<F: std::future::Future<Output = ()>>(f: F) {
    // Every test client reaches for the process default TLS provider; a test that
    // builds one before any app has started would panic with "No provider set".
    trovato_kernel::tls::install_crypto_provider();
    // On the heap: in a debug build each frame between here and the first poll
    // holds a copy of the body, which for a long test took a quarter of a
    // megabyte of the 2 MiB a test's thread has, and a page needs the rest.
    let f = Box::pin(f);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| SHARED_RT.block_on(f)));
    run_deferred_cleanups();
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

// =============================================================================
// Cleanup that runs even when the test fails
// =============================================================================

/// A cleanup the running test registered, awaited once that test ends.
///
/// An `FnOnce` returning a boxed future rather than a stored future: a future
/// built at registration time would have to be polled to do anything, and the
/// whole point is that it is polled later, after the body has either finished
/// or unwound.
type DeferredCleanup =
    Box<dyn FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;

thread_local! {
    /// Cleanups registered by the test running on this thread.
    ///
    /// Thread-local rather than global: [`run_test`] polls the body on the
    /// calling thread, which is libtest's own per-test thread, so two tests
    /// running in parallel never see each other's entries and neither can tear
    /// down rows the other is still using.
    static DEFERRED_CLEANUPS: std::cell::RefCell<Vec<DeferredCleanup>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Register `f` to run when the current test ends, whether it passes or fails.
///
/// For state that outlives a test and that the kernel will not reclaim on its
/// own: a role, an AI usage row, a per-user budget override. Register it
/// immediately after creating the thing, not at the bottom of the body — a
/// cleanup below a failing assert never runs, and the next run of the suite
/// inherits the mess.
///
/// Cleanups run last-registered-first, like nested `Drop`s, so one that depends
/// on another's rows still finds them.
pub fn defer_cleanup<F, Fut>(f: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    DEFERRED_CLEANUPS.with(|pending| pending.borrow_mut().push(Box::new(move || Box::pin(f()))));
}

/// Remove the record of the network's menu `name` when the current test ends.
///
/// A link gives its menu a record, and the record stays when the link goes.
/// Call it before the first link is made, so that it runs after the links' own
/// cleanup; a menu that still has links keeps its record.
pub fn defer_menu_cleanup(db: &PgPool, name: &str) {
    let (db, name) = (db.clone(), name.to_string());
    defer_cleanup(move || async move {
        let _ = sqlx::query(
            "DELETE FROM menu m WHERE m.name = $1 AND m.tenant_id = $2 AND NOT EXISTS \
             (SELECT 1 FROM item l WHERE l.kind = 7 AND l.tenant_id = m.tenant_id \
                            AND l.menu_name = m.name)",
        )
        .bind(name)
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .execute(&db)
        .await;
    });
}

/// Hold `guard` until the running test's cleanups have run, then release it.
///
/// For the file-level locks (`static FRONT_PAGE: Mutex<()>` and the like) that
/// make a test's turn with some site-wide state exclusive. Bound as
/// `let _guard = LOCK.lock().await`, the guard is dropped when the test body
/// returns, which is BEFORE [`run_test`] awaits the cleanups the body
/// registered. So the cleanup that puts the shared state back ran after the
/// lock was released, in the middle of whichever test took it next: one test
/// restoring the stock theme while another asserted on the theme it had just
/// set. The race was always there and `--test-threads=1` hid it; tests inside
/// a target run in parallel now.
///
/// Call it before registering any cleanup that touches the guarded state:
/// cleanups run last-registered-first, so a guard registered first is released
/// last.
pub fn hold_until_cleanup<G: Send + 'static>(guard: G) {
    defer_cleanup(move || async move { drop(guard) });
}

/// The advisory key `name` stands for, as `hashtextextended` gives it.
///
/// # Panics
///
/// When the database cannot be asked.
pub async fn key_of(conn: &mut sqlx::PgConnection, name: &str) -> i64 {
    sqlx::query_scalar("SELECT hashtextextended($1, 0)")
        .bind(name)
        .fetch_one(conn)
        .await
        .expect("the lock's key")
}

/// Take the advisory lock `key` for the session of `conn`, asking until it is
/// free.
///
/// Not `pg_advisory_lock`: a backend that waits in a statement holds a
/// snapshot, and `CREATE INDEX CONCURRENTLY` waits for every older one. The
/// audit log plugin builds an index so, when its tables are first made. A
/// fixture that boots an app with the stock plugins, or makes a plugin's tables,
/// while it holds a lock must be waited for like this, or two copies of one
/// target on a fresh database (the flake gate) wait for each other for ever.
///
/// # Panics
///
/// When the database cannot be asked.
pub async fn wait_for_key(conn: &mut sqlx::PgConnection, key: i64) {
    ask_until_held(conn, "SELECT pg_try_advisory_lock($1)", key).await;
}

/// [`wait_for_key`], for the transaction open on `conn`: its end gives the
/// lock back.
///
/// Not for a lock held while an index is built with `CREATE INDEX
/// CONCURRENTLY`: a build that meets the snapshot of one ask waits for the end
/// of the transaction the ask was in, long after the snapshot is gone (B575cs).
///
/// # Panics
///
/// When the database cannot be asked.
pub async fn wait_for_key_in(conn: &mut sqlx::PgConnection, key: i64) {
    ask_until_held(conn, "SELECT pg_try_advisory_xact_lock($1)", key).await;
}

async fn ask_until_held(conn: &mut sqlx::PgConnection, ask: &'static str, key: i64) {
    while !sqlx::query_scalar::<_, bool>(ask)
        .bind(key)
        .fetch_one(&mut *conn)
        .await
        .expect("ask for the advisory lock")
    {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Hold `name` against every other process until the running test's cleanups
/// have run: a PostgreSQL session advisory lock, on a connection of its own.
///
/// A file level `static LOCK: Mutex<()>` with [`hold_until_cleanup`] makes a
/// test's turn exclusive inside one process only. Two processes of the same
/// binary (two local lanes, the flake gate's two copies, two jobs on one
/// database) each take their own mutex and change the shared row at once. A
/// test that must change site wide state (a `site_config` key every test
/// reads, the stock theme) takes this lock instead, or as well, under a name
/// for that state, and every test that changes the state takes the same name.
///
/// Call it before registering any cleanup that touches the guarded state:
/// cleanups run last-registered-first, so the lock is released after them.
/// It waits as [`wait_for_key`] does.
///
/// # Panics
///
/// When the pool gives no connection or the lock statement fails.
pub async fn hold_across_processes(db: &PgPool, name: &str) {
    let mut conn = db
        .acquire()
        .await
        .expect("a connection to hold the advisory lock on")
        .detach();
    let key = key_of(&mut conn, name).await;
    wait_for_key(&mut conn, key).await;
    let name = name.to_owned();
    defer_cleanup(move || async move {
        // Closing the session would release the lock too; unlocking first
        // hands it on without waiting for the server to see the close.
        let _ = sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
            .bind(&name)
            .execute(&mut conn)
            .await;
        let _ = sqlx::Connection::close(conn).await;
    });
}

/// Drain and await every cleanup the finished test registered.
///
/// One at a time, with the borrow released around each `block_on`, so a cleanup
/// is free to register another.
fn run_deferred_cleanups() {
    while let Some(cleanup) = DEFERRED_CLEANUPS.with(|pending| pending.borrow_mut().pop()) {
        SHARED_RT.block_on(cleanup());
    }
}

/// Delete `role_id` when the current test ends.
///
/// Every role a test creates has to go again, because
/// `/admin/people/permissions` renders every permission for every role on one
/// page. Left to accumulate at roughly a hundred a run, the grid outgrew the
/// 4 MB body cap its own tests read it under, and the suite stopped being
/// runnable twice against one database — a page size limit standing in for the
/// real defect, which is that tests did not own their state.
pub fn track_test_role(pool: &PgPool, role_id: Uuid) {
    let pool = pool.clone();
    defer_cleanup(move || async move {
        let _ = trovato_kernel::models::Role::delete(&pool, role_id).await;
    });
}

/// Test application wrapper using the REAL kernel routes and state.
pub struct TestApp {
    router: Router,
    pub db: PgPool,
    pub state: AppState,
}

/// The project root, resolved from this crate's manifest directory.
///
/// Integration tests run with `crates/kernel/` as the working directory, so any
/// path a fixture points the kernel at has to be built from here rather than
/// left relative.
pub fn project_root() -> std::path::PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    std::path::Path::new(&manifest_dir)
        .parent() // crates/
        .and_then(|p| p.parent()) // project root
        .unwrap_or(std::path::Path::new("."))
        .to_path_buf()
}

/// Languages every test app knows about, beyond the `en` the kernel migration
/// seeds as the default.
///
/// A one-language fixture cannot exercise anything multilingual: language
/// prefixes are only stripped for *known* non-default languages, so `/it/x` on a
/// monolingual site is just a 404 and no test could tell a working translation
/// from a broken one. `he` is here for its direction rather than its content —
/// it is the only way to see `text_direction` take a value that is not the
/// default.
const EXTRA_TEST_LANGUAGES: &[(&str, &str, &str)] =
    &[("it", "Italian", "ltr"), ("he", "Hebrew", "rtl")];
/// The `CRON_KEY` every test app gets unless the environment or the test sets
/// another: there is no built-in default key.
pub const TEST_CRON_KEY: &str = "test-cron-key";

/// The database URLs this binary has migrated; see [`ensure_database_migrated`].
/// One entry per database, not one for the binary: a target that builds an app
/// on a scratch database of its own and one on the shared database migrates
/// each, whichever comes first.
static DATABASE_MIGRATED: tokio::sync::Mutex<Vec<String>> =
    tokio::sync::Mutex::const_new(Vec::new());

/// Bring the test database up to date, before anything here reads a table.
///
/// `AppState::new` runs the migrations itself, which looks like enough and is
/// not: the fixtures around it touch the database *first*. This module seeds
/// `language` before building the app, because `AppState` snapshots the known
/// languages at construction, and several test files install a plugin before
/// that again, because `AppState` resolves its enabled plugin set at
/// construction too. On a database that has never been migrated every one of
/// those fails on a table that does not exist yet, and `cargo test` after a
/// bare `createdb` collapsed at the first target that needed the shared app.
///
/// CI hid it by running `sqlx migrate run` before the test job, so the property
/// nobody could check was the one a new contributor hits first.
///
/// Idempotent and cheap to call: it runs once per database per test binary,
/// and `MIGRATOR` takes its own advisory lock, so the binaries sharing a
/// database cannot race each other.
pub async fn ensure_database_migrated(database_url: &str) {
    // Held across the migration, so two tests asking for one database wait
    // for the first instead of reading a half migrated schema.
    let mut migrated = DATABASE_MIGRATED.lock().await;
    if migrated.iter().any(|url| url == database_url) {
        return;
    }
    {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(database_url)
            .await
            .unwrap_or_else(|e| panic!("connect to migrate the test database: {e}"));
        trovato_kernel::db::run_migrations(&pool)
            .await
            .unwrap_or_else(|e| panic!("migrate the test database: {e}"));
        admin_role_without_second_factor(&pool).await;
        if std::env::var("DATABASE_URL").is_ok_and(|shared| shared == database_url) {
            know_the_projects_plugins(&pool).await;
        }
        pool.close().await;
    }
    migrated.push(database_url.to_string());
}

/// Turn off, on the database `pool` reaches, the second factor that the
/// network's `administrator` role requires by default (B676), with an explicit
/// `false` as an administrator would set it.
///
/// Why: hundreds of tests sign in as an administrator ([`TestApp::create_test_admin`])
/// with a password alone, to test something other than signing in, and every
/// one of them would be held on the setup pages. The tests about the default
/// itself (`second_factor_default_test`) make their own database or their own
/// role through the code that makes roles, so they see the real default.
/// The end to end and accessibility suites seed theirs the same way
/// (`tests/admin-a11y/scripts/admin-without-second-factor.sh`). This is never
/// a setting a server reads.
///
/// # Panics
///
/// When the statement fails.
pub async fn admin_role_without_second_factor(pool: &PgPool) {
    sqlx::query(
        "UPDATE roles SET requires_second_factor = FALSE, second_factor_by_default = FALSE \
         WHERE machine_name = 'administrator' AND tenant_id IS NULL",
    )
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("turn off the administrator role's second factor: {e}"));
}

/// Turn off the second factor that the site `tenant`'s owner role requires by
/// default (B676), with an explicit `false`, for the same reason as
/// [`admin_role_without_second_factor`]: the tests that make a site and sign in
/// as its owner test something else. `second_factor_default_test` checks a new
/// site's owner role with the real default.
///
/// # Panics
///
/// When the statement fails.
pub async fn owner_role_without_second_factor(pool: &PgPool, tenant: Uuid) {
    sqlx::query(
        "UPDATE roles SET requires_second_factor = FALSE, second_factor_by_default = FALSE \
         WHERE tenant_id = $1 AND machine_name = 'owner'",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("turn off the site owner role's second factor: {e}"));
}

/// The project's plugins and whether each guards fields, as its manifest says and
/// a server that loads it stores (B663).
fn project_plugins() -> Vec<(String, bool)> {
    let root = project_root().join("plugins");
    let dirs = std::fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("read the project's plugins in {}: {e}", root.display()));
    let mut plugins: Vec<(String, bool)> = dirs
        .filter_map(|dir| {
            let name = dir.ok()?.file_name().into_string().ok()?;
            let manifest = root.join(&name).join(format!("{name}.info.toml"));
            let info = trovato_kernel::plugin::PluginInfo::parse(&manifest).ok()?;
            let tap = trovato_kernel::plugin::field_guards::TAP;
            Some((name, info.taps.implements.iter().any(|t| t == tap)))
        })
        .collect();
    plugins.sort();
    plugins
}

/// Have the shared database know, of each plugin of the project, whether it
/// guards fields from the moment it is enabled.
///
/// The targets sharing it start servers that find none of each other's plugins,
/// or enable one a moment before the server that loads it starts, and an enabled
/// plugin nothing is known of hides every field from everyone but administrators.
/// A plugin the project does not have is a fixture some test enables here under a
/// name of its own: it guards nothing until a server that loads it stores that it
/// does. In a database of a test's own every plugin stays unknown.
async fn know_the_projects_plugins(pool: &sqlx::PgPool) {
    let known: String = project_plugins()
        .iter()
        .map(|(name, guards)| format!("WHEN '{name}' THEN {guards} "))
        .collect();
    let body = format!(
        "BEGIN NEW.guards_fields := COALESCE(NEW.guards_fields, \
         CASE NEW.name {known}ELSE FALSE END); RETURN NEW; END"
    );
    let mut tx = pool.begin().await.expect("begin the plugin trigger");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('test plugin trigger'))")
        .execute(&mut *tx)
        .await
        .expect("take the plugin trigger's lock");
    let set: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_proc WHERE proname = 'test_known_plugins' AND prosrc = $1)",
    )
    .bind(&body)
    .fetch_one(&mut *tx)
    .await
    .expect("read the plugin trigger");
    if !set {
        // Built from the names of the project's own directories.
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE OR REPLACE FUNCTION test_known_plugins() RETURNS trigger \
             LANGUAGE plpgsql AS $known${body}$known$; \
             CREATE OR REPLACE TRIGGER test_known_plugins BEFORE INSERT ON plugin_status \
             FOR EACH ROW EXECUTE FUNCTION test_known_plugins(); \
             UPDATE plugin_status SET guards_fields = CASE name {known}ELSE FALSE END \
             WHERE guards_fields IS NULL"
        )))
        .execute(&mut *tx)
        .await
        .expect("set the plugin trigger");
    }
    tx.commit().await.expect("commit the plugin trigger");
}

/// Insert [`EXTRA_TEST_LANGUAGES`], idempotently, on a short-lived pool.
///
/// Its own connection rather than the app's: this has to run before
/// `AppState::new`, which is what builds the app's pool.
async fn seed_test_languages(database_url: &str) {
    let pool = match sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(database_url)
        .await
    {
        Ok(pool) => pool,
        Err(e) => panic!("connect to seed test languages: {e}"),
    };

    for (id, label, direction) in EXTRA_TEST_LANGUAGES {
        sqlx::query(
            "INSERT INTO language (id, label, weight, is_default, direction) \
             VALUES ($1, $2, 10, false, $3) ON CONFLICT (id) DO NOTHING",
        )
        .bind(id)
        .bind(label)
        .bind(direction)
        .execute(&pool)
        .await
        .unwrap_or_else(|e| panic!("seed language '{id}': {e}"));
    }

    pool.close().await;
}

/// The registration mode (`user_registration`, and the legacy
/// `allow_user_registration` it falls back to): one network-wide setting. A test
/// that writes either, or that restores them after reading, holds this for the
/// whole test, in both copies of its target.
pub static USER_REGISTRATION: SiteLock = SiteLock::new("user_registration");

/// The most a test reads of `/admin/people/permissions`. The grid has a box for
/// every permission of every role in the network, and every content type any
/// target left behind adds its own permissions, so on a database that has run
/// other targets the page is megabytes: a cap sized for the page of a fresh
/// database (4 MiB) made the reader fail on what earlier runs left, and not on
/// anything it asserts.
pub const GRID_BODY_CAP: usize = 64 * 1024 * 1024;

/// Pool size for a `TestApp` built directly by a test file (`TestApp::new`,
/// `with_config`, `for_site`, `with_rate_limits`) rather than through
/// [`shared_app`]. Several of these may initialize at once (one per libtest
/// thread); at 25 connections each, four concurrent apps ask Postgres for its
/// whole default `max_connections` and the rest time out on acquire. An
/// explicit `DATABASE_MAX_CONNECTIONS` always wins over this default.
const DIRECT_POOL_SIZE: u32 = 5;

/// Pool size for the one app [`shared_app`] builds and every other test in the
/// binary reuses; it serves many tests at once ("tests run 100 tests
/// concurrently"), so it keeps the larger pool.
const SHARED_POOL_SIZE: u32 = 25;

/// The Redis databases kept for tests that need one to themselves, which
/// `REDIS_URL` may therefore not name. `zz_operator_cli_test` empties 6 to 9,
/// the scale measurements of `tenant_isolation_test` 11, 14 and 15, and the
/// performance site 13, 14 and 15; `cache_test` deletes its own keys from 12;
/// and 10 is the quiet database (`own_site::QUIET_REDIS_DB`), which servers
/// that must hear no cache generation bump read and nothing writes a
/// generation to. `scripts/test-all.sh` keeps its lanes below them.
const RESERVED_REDIS_DATABASES: std::ops::RangeInclusive<i64> = 6..=15;

/// Refuse a suite whose `REDIS_URL` names a database kept for one test.
///
/// It would run, and lose every session and cache generation in it whenever
/// that test emptied it: a signed in person is then refused as a visitor is,
/// in whichever test is making requests at that moment (B575bk).
///
/// # Panics
///
/// When `redis_url` is no Redis URL, or names such a database.
pub fn refuse_a_reserved_redis_database(redis_url: &str) {
    use redis::IntoConnectionInfo;

    let db = redis_url
        .into_connection_info()
        .expect("REDIS_URL is a Redis URL")
        .redis
        .db;
    let (first, last) = (
        RESERVED_REDIS_DATABASES.start(),
        RESERVED_REDIS_DATABASES.end(),
    );
    assert!(
        !RESERVED_REDIS_DATABASES.contains(&db),
        "REDIS_URL names Redis database {db}, and {first} to {last} are kept for tests that need \
         one to themselves: a test emptying it would end every session of this suite. Name a \
         database outside {first} to {last}, such as 0."
    );
}

impl TestApp {
    /// Create a new test application with full kernel initialization.
    pub async fn new() -> Self {
        Self::with_config(|_| {}).await
    }

    /// Build a test app, adjusting the loaded [`Config`] before the app is made.
    ///
    /// Prefer this over setting an environment variable. `Config` is an owned
    /// value handed to `AppState::new`, so a field override steers this app and
    /// nothing else — where a `set_var` steers every other test thread in the
    /// binary too, and cannot be undone once another thread may have read it.
    pub async fn with_config(customize: impl FnOnce(&mut Config)) -> Self {
        Self::build(customize, false, false, DIRECT_POOL_SIZE).await
    }

    /// Build a test app for a whole site, the performance tests' (`perf`): the
    /// router also serves the gathers' own routes, as `main.rs` does, and
    /// answers the `x-perf-extra-query` header with one more statement, which
    /// is how a test proves the page counts catch an added query.
    pub async fn for_site(customize: impl FnOnce(&mut Config)) -> Self {
        Self::build(customize, false, true, DIRECT_POOL_SIZE).await
    }

    /// Build a test app whose router also runs the two rate-limit layers, in the
    /// places `main.rs` puts them: the per-IP check inside the session layer and
    /// ahead of authentication, the per-user check after it.
    ///
    /// The shared app leaves both out, because every request a test binary makes
    /// without an `X-Forwarded-For` of its own lands in one `127.0.0.1` budget,
    /// and a binary makes far more than a minute's worth. A test about the limits
    /// themselves wants them, and wants them exactly where production has them:
    /// a limiter tested beside the stack rather than in it is how a request came
    /// to be counted twice, once by the middleware and again by its handler, with
    /// nothing in the suite able to see it.
    ///
    /// `AppState` reads its limits once, at construction, so a test that
    /// configures `rate_limit.*` keys writes them before calling this.
    pub async fn with_rate_limits(customize: impl FnOnce(&mut Config)) -> Self {
        Self::build(customize, true, false, DIRECT_POOL_SIZE).await
    }

    async fn build(
        customize: impl FnOnce(&mut Config),
        rate_limited: bool,
        site: bool,
        default_max_connections: u32,
    ) -> Self {
        trovato_kernel::tls::install_crypto_provider();
        // `dotenvy::dotenv` calls `set_var` for every line it applies, so it goes
        // through the workspace env lock like any other mutation. It is also the
        // last environment *mutation* left in this fixture: everything below is a
        // field override, because `Config` now owns every value the kernel used
        // to re-read from the environment at the point of use.
        trovato_test_utils::env::load_dotenv();

        let project_root = project_root();

        // Create config from environment
        let mut config = Config::from_env().expect("Failed to load config");
        // The page cache is on by default (B644); a test app keeps it off unless
        // the test turns it on (`c.runtime.page_cache.ttl_secs`) or the
        // environment asks for it, so a page another test reads twice is
        // rendered twice, as every test was written for.
        if std::env::var_os("PAGE_CACHE_TTL").is_none() {
            config.runtime.page_cache.ttl_secs = 0;
        }
        // Before `customize`: this is the database the suite shares, where a
        // test with a Redis database of its own names that one in `customize`.
        refuse_a_reserved_redis_database(&config.redis_url);

        // Tests run from `crates/kernel/`, so the defaults (`./templates`,
        // `./static`) resolve to nothing. These used to be `set_env_default`
        // writes, because the theme engine and the static-file handler read the
        // variables themselves; they are `Config` fields now, so pointing them at
        // the real directories steers this app and touches nothing global.
        //
        // Each still defers to the environment when it says something, so a
        // deployment-shaped run can override them exactly as before.
        if std::env::var_os("TEMPLATES_DIR").is_none() {
            config.templates_dirs = vec![project_root.join("templates")];
        }
        if std::env::var_os("STATIC_DIR").is_none() {
            config.runtime.static_dirs = vec![project_root.join("static")];
        }
        // Cron builds a real search index now (no `pagefind` binary needed),
        // so a test that runs cron would otherwise write one into the
        // repository's `static/pagefind`. One directory per test process, in
        // the system temporary directory.
        if std::env::var_os("PAGEFIND_OUTPUT_DIR").is_none() {
            config.runtime.pagefind_output_dir = PAGEFIND_DIR.clone();
        }

        // Trust the mocked loopback peer (see MockConnectInfo below) so the
        // per-test X-Forwarded-For isolation `login` relies on passes the RATE-1
        // trusted-proxy gate.
        if std::env::var_os("TRUSTED_PROXIES").is_none() {
            config.trusted_proxies = vec![std::net::IpAddr::from([127, 0, 0, 1])].into();
        }

        // `shared_app` passes its own larger default (`SHARED_POOL_SIZE`); a
        // directly-built app gets the smaller `DIRECT_POOL_SIZE` so several of
        // them at once don't exhaust the server's `max_connections`. An explicit
        // `DATABASE_MAX_CONNECTIONS` always wins over either default.
        if std::env::var_os("DATABASE_MAX_CONNECTIONS").is_none() {
            config.database_max_connections = default_max_connections;
        }

        // HTTP cron has no default key (B376), so a test that posts to
        // `/cron/{key}` gets an explicit one, whatever `CRON_KEY` the environment
        // holds. `with_config` can still change it.
        config.runtime.cron_key = Some(TEST_CRON_KEY.to_string());

        customize(&mut config);

        // Migrate before seeding, not after: `AppState::new` below runs the
        // migrations, and the seed on the next line writes to a table one of
        // them creates.
        ensure_database_migrated(&config.database_url).await;

        // Seed the extra languages before the app reads them. `AppState` snapshots
        // `known_languages` and `default_language` once at construction, so a
        // language inserted afterwards is invisible to negotiation for the life of
        // the app — it has to be in the table first.
        seed_test_languages(&config.database_url).await;

        // Initialize the REAL AppState (database, redis, plugins, templates, etc.)
        // `AppState` snapshots `language_prefix_default` as it is built, so the
        // build is a shared turn with the tests that change it: an app built
        // while the other copy had it on would answer under `/en/` for good.
        static PREFIX_DEFAULT: SiteLock = SiteLock::new("language_prefix_default");
        let state = PREFIX_DEFAULT
            .hold_shared_while(AppState::new(&config))
            .await
            .expect("Failed to initialize AppState");

        let db = state.db().clone();

        // Create session layer
        let session_layer = trovato_kernel::session::create_session_layer(
            &config.redis_url,
            tower_sessions::cookie::SameSite::Strict,
            config.runtime.cookie_secure,
        )
        .await
        .expect("Failed to create session layer");

        // Build the REAL router with all kernel routes (must match main.rs).
        //
        // Path alias resolution uses a fallback handler, not middleware, because
        // in Axum 0.8 Router::layer() middleware runs AFTER route matching — URI
        // rewrites in middleware cannot change which route is matched. The
        // fallback receives all unmatched requests, resolves any URL alias, and
        // re-dispatches to the inner router with the rewritten URI.
        let inner_router: Router<trovato_kernel::state::AppState> = Router::new()
            .merge(trovato_kernel::routes::front::router())
            .merge(trovato_kernel::routes::install::router())
            .merge(trovato_kernel::routes::auth::router())
            .merge(trovato_kernel::routes::user_delete::router())
            .merge(trovato_kernel::routes::admin::router())
            .merge(trovato_kernel::routes::password_reset::router())
            .merge(trovato_kernel::routes::mail_webhook::router())
            .merge(trovato_kernel::routes::webauthn::router())
            .merge(trovato_kernel::routes::two_factor::router())
            .merge(trovato_kernel::routes::sessions::router())
            .merge(trovato_kernel::routes::recovery::router())
            .merge(trovato_kernel::routes::health::router())
            .merge(trovato_kernel::routes::item::router())
            .merge(trovato_kernel::routes::media_library::router())
            .merge(trovato_kernel::routes::gather::router())
            .merge(trovato_kernel::routes::gather_admin::router())
            .merge(trovato_kernel::routes::plugin_admin::router())
            .merge(trovato_kernel::routes::search::router())
            .merge(trovato_kernel::routes::cron::router())
            .merge(trovato_kernel::routes::file::router(state.files().upload_body_limit()))
            .merge(trovato_kernel::routes::metrics::router())
            .merge(trovato_kernel::routes::api_token::router())
            .merge(trovato_kernel::routes::mcp::router(&state))
            .merge(trovato_kernel::routes::assistant::router())
            .merge(trovato_kernel::routes::api_v1::router(&state))
            .merge(trovato_kernel::routes::tile_admin::router())
            .merge(trovato_kernel::routes::static_files::router())
            .merge(trovato_kernel::routes::sitemap::router())
            .merge(trovato_kernel::routes::tenant_domain::router())
            // Plugin-gated routes — runtime middleware returns 404 when disabled
            .merge(trovato_kernel::routes::gated_plugin_routes(&state));

        // The live routes (feeds, plugin API and owned vocabulary routes, and
        // the gathers' own routes for a whole site), rebuilt when the gathers
        // change, as in `main.rs`.
        let live_routes = trovato_kernel::routes::live::LiveRoutes::install(
            &state,
            inner_router.clone().with_state(state.clone()),
            site,
        )
        .expect("the live routes do not overlap");

        let probe_state = state.clone();
        let router = inner_router
            .fallback(move |request: axum::extract::Request| {
                trovato_kernel::routes::live::dispatch(live_routes.clone(), request)
            })
            // Middleware layers (must match main.rs ordering):
            // MockConnectInfo → resolve_client_ip → TraceLayer → session →
            // bearer_auth → api_token → negotiate_language → routes
            // The performance site's probe (`for_site` only): one more
            // statement inside the request when the test asks for it.
            .layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let state = probe_state.clone();
                    async move {
                        if site && req.headers().contains_key("x-perf-extra-query") {
                            let _ = sqlx::query("SELECT 1").execute(state.db()).await;
                        }
                        next.run(req).await
                    }
                },
            ))
            // The audit actor, innermost as in `main.rs` (only the probe is inside it).
            .layer(axum::middleware::from_fn(
                trovato_kernel::middleware::scope_audit_actor,
            ))
            // FR-7b: maintain the per-user session index. Inside the session
            // layer so it can read the session the handler just wrote.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::track_session,
            ))
            // The required-action gate (B351), inside language negotiation
            // and both authentication layers as in `main.rs`.
            .layer(axum::middleware::from_fn(
                trovato_kernel::middleware::enforce_required_actions,
            ))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::negotiate_language,
            ))
            // The page cache lookup, as in `main.rs`.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::page_cache_lookup,
            ))
            // Maintenance mode, outside language negotiation as in `main.rs`.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::check_maintenance,
            ));
        // The per-user check, inside both authentication layers as in `main.rs`,
        // so it sees the user a token request authenticated as.
        let router = if rate_limited {
            router.layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::check_authenticated_rate_limit,
            ))
        } else {
            router
        };
        let router = router
            // `Authorization: Bearer <api-token>` authentication, as in
            // production. Absent here until K1, which made the difference
            // observable: `routes::plugin_api` exempts a *bearer*-authenticated
            // write from CSRF (G-CSRF-NO-BEARER-BYPASS) and that posture cannot
            // be tested through a harness that never runs the middleware.
            // Inside the session layer, whose session it replaces for the rest
            // of a token request with an ephemeral one; a request with no
            // Authorization header passes straight through.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::authenticate_api_token,
            ))
            // The OAuth JWT bearer middleware, outer to the API token one
            // exactly as in `main.rs`, so it sees every `Authorization: Bearer`
            // header first. Without it the harness could not see that this
            // middleware once answered 401 to every API token before the token
            // middleware was reached, which is how a production-only outage
            // passed every test here.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::authenticate_bearer_token,
            ));
        // The per-IP check, outer to authentication and inner to the session
        // layer, as in `main.rs`.
        let router = if rate_limited {
            router.layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::check_rate_limit,
            ))
        } else {
            router
        };
        let router = router
            // The error-page layer, inside the session layer as in `main.rs`.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::render_error_pages,
            ))
            // The request's theme scope, as in `main.rs`.
            .layer(axum::middleware::from_fn(
                trovato_kernel::middleware::scope_theme,
            ))
            .layer(session_layer)
            // Tenant resolution, outside the session layer as in `main.rs`.
            // A no-op for every test in `Default` mode; the host-mode tests
            // build their own app with `TenantResolution::Host`.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::resolve_tenant,
            ))
            // Edge caching headers (B303), outside the session layer and
            // inside the security headers layer below, as in `main.rs`.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::set_cache_headers,
            ))
            // Resolve the trusted-proxy-gated client IP (RATE-1) so handlers see
            // the `ClientIp` extension exactly as in production.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::resolve_client_ip,
            ))
            // Security response headers, outside the session layer as in
            // production. Without it no test could see the CSP a browser
            // enforces, which is how an inline script the policy blocks shipped
            // on the login page. It only adds headers.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::inject_security_headers,
            ))
            // Request timing, outermost as in production, so a test can see the
            // `Server-Timing` header the middleware is there to add.
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                trovato_kernel::middleware::track_request_timing,
            ))
            .layer(trovato_kernel::telemetry::trace_layer())
            // Supply a loopback peer (outermost, runs first) so
            // `resolve_client_ip` has a trusted socket address — mirroring
            // `into_make_service_with_connect_info` in production. Inserted
            // explicitly (rather than via MockConnectInfo) so the request
            // extension is unambiguously present before resolve runs.
            .layer(axum::middleware::from_fn(
                |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                    req.extensions_mut().insert(axum::extract::ConnectInfo(
                        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                    ));
                    next.run(req).await
                },
            ))
            .with_state(state.clone());

        // The pool opens a connection when a test asks for one, up to its
        // maximum. This used to open all of them here, one after another, which
        // was the largest part of an app start on CI (587 ms of 1.35 s, B686) for
        // programs that mostly use two or three. It did so because a connection
        // belongs to the runtime it is opened on and dies with it, so none may
        // be opened on a `#[tokio::test]` runtime: `shared_app` refuses to be
        // used from one instead. A test that needs warm connections acquires
        // them itself.

        // Note: We don't do global cleanup here because it interferes with parallel tests.
        // Each test should use unique identifiers and clean up its own data if needed.

        // The front page dispatch wraps the whole app, as in `main.rs`.
        let router = trovato_kernel::routes::front::with_front_page(state.clone(), router);

        Self { router, db, state }
    }

    /// Get the config storage for direct access.
    pub fn config_storage(&self) -> &std::sync::Arc<dyn ConfigStorage> {
        self.state.config_storage()
    }

    /// Get the stage service for direct access.
    pub fn stage(&self) -> &std::sync::Arc<trovato_kernel::stage::StageService> {
        self.state.stage()
    }

    /// Clean up a specific test content type by machine name.
    ///
    /// The registry entry goes with the row: `AppState` fills the registry from
    /// the database at construction and `/admin/structure/types` lists the
    /// registry, so deleting only the row would leave this app advertising a
    /// type that no longer exists.
    pub async fn cleanup_content_type(&self, machine_name: &str) {
        delete_main_sites_type(&self.db, machine_name).await;
        self.state.content_types().invalidate(machine_name);
    }

    /// Delete the content type `machine_name` when the current test ends.
    ///
    /// For the tests that create a type through the admin UI: they name it
    /// uniquely so they cannot collide, which also means every run leaves
    /// another one behind, and `/admin/structure/types` and
    /// `/admin/content/add` both list every type there is.
    pub fn cleanup_content_type_on_exit(&self, machine_name: &str) {
        let pool = self.db.clone();
        let registry = std::sync::Arc::clone(self.state.content_types());
        let machine_name = machine_name.to_string();
        defer_cleanup(move || async move {
            delete_main_sites_type(&pool, &machine_name).await;
            registry.invalidate(&machine_name);
        });
    }

    /// Put the content type `machine_name` back the way it is now when the
    /// current test ends, row and registry entry alike.
    ///
    /// For a test that modifies a type the whole suite shares. `page` is the one
    /// that matters: a test that adds a field there and does not take it away
    /// again leaves it for every later test and every later run. It used to
    /// leave another copy of the same field each time, because the admin form
    /// appended without checking for a name the type already had, and four runs
    /// in `page` had three `search_test_field` entries and the translation form
    /// stopped rendering any of the type's fields at all. The registry refuses
    /// the duplicate now, so the second add fails rather than accumulating; the
    /// field still has to go away again, which is what this does.
    pub async fn restore_content_type_on_exit(&self, machine_name: &str) {
        use trovato_kernel::models::ItemType;
        use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;

        let read = "read the type before changing it";
        let shared = ItemType::find_shared(&self.db, machine_name)
            .await
            .expect(read);
        let own = ItemType::find_own(&self.db, DEFAULT_TENANT_ID, machine_name)
            .await
            .expect(read);
        if shared.is_none() && own.is_none() {
            // No such type yet: removing it again is the right restoration.
            self.cleanup_content_type_on_exit(machine_name);
            return;
        }

        let registry = std::sync::Arc::clone(self.state.content_types());
        let pool = self.db.clone();
        let machine_name = machine_name.to_string();
        defer_cleanup(move || async move {
            // The main site's copy, made by its first change, goes again, unless
            // it had one; and the shared row is as it was, whatever wrote it.
            if let Some(row) = shared.map(|row| row.item_type) {
                let _ = sqlx::query(
                    "UPDATE item_type SET label = $2, description = $3, settings = $4 \
                     WHERE type = $1",
                )
                .bind(&machine_name)
                .bind(row.label)
                .bind(row.description)
                .bind(row.settings)
                .execute(&pool)
                .await;
            }
            let _ = match own {
                Some(row) => {
                    sqlx::query(
                        "UPDATE site_item_type SET label = $3, description = $4, settings = $5 \
                         WHERE type = $1 AND tenant_id = $2",
                    )
                    .bind(&machine_name)
                    .bind(DEFAULT_TENANT_ID)
                    .bind(row.label)
                    .bind(row.description)
                    .bind(row.settings)
                    .execute(&pool)
                    .await
                }
                None => {
                    sqlx::query("DELETE FROM site_item_type WHERE type = $1 AND tenant_id = $2")
                        .bind(&machine_name)
                        .bind(DEFAULT_TENANT_ID)
                        .execute(&pool)
                        .await
                }
            };
            let _ = registry.reload_from_db().await;
        });
    }

    /// Serve this app's router over real HTTP on a free loopback port.
    ///
    /// For the tests whose subject is the wire itself (the MCP endpoint, driven
    /// by a real client). The server stops when the returned [`Served`] is
    /// dropped.
    pub async fn serve(&self) -> Served {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback port");
        let address = listener.local_addr().expect("the bound address");
        let router = self.router.clone();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Served {
            base_url: format!("http://{address}"),
            task,
        }
    }

    /// Send a request to the test application.
    pub async fn request(&self, request: Request<Body>) -> Response {
        self.router
            .clone()
            .oneshot(request)
            .await
            .expect("Failed to send request")
    }

    /// Send a request with cookies from a previous response.
    pub async fn request_with_cookies(
        &self,
        mut request: Request<Body>,
        cookies: &str,
    ) -> Response {
        if !cookies.is_empty() {
            request.headers_mut().insert(
                header::COOKIE,
                cookies.parse().expect("Invalid cookie header"),
            );
        }
        self.request(request).await
    }

    /// Login via JSON API and return session cookies.
    ///
    /// Each login uses a per-username `X-Forwarded-For` header so that
    /// parallel tests don't share the same rate-limit bucket.
    ///
    /// # Panics
    ///
    /// Panics if the login response is not 200 OK (e.g. rate-limited or
    /// invalid credentials).
    pub async fn login(&self, username: &str, password: &str) -> String {
        // Clear lockout state so the user can log in.
        self.state.lockout().clear_all(username).await.ok();

        // Derive a unique fake IP from the username so each test gets its own
        // rate-limit bucket and parallel tests can't starve each other.
        let fake_ip = test_ip_for(username);
        self.state
            .rate_limiter()
            .reset("login", &fake_ip)
            .await
            .ok();

        let response = self
            .request(
                Request::post("/user/login/json")
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &fake_ip)
                    .body(Body::from(
                        serde_json::json!({
                            "username": username,
                            "password": password
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await;

        assert_eq!(
            response.status(),
            axum::http::StatusCode::OK,
            "Login failed for user '{username}' (status {})",
            response.status()
        );

        extract_cookies(&response)
    }

    /// Create a test user and return session cookies after logging in.
    pub async fn create_and_login_user(
        &self,
        username: &str,
        password: &str,
        email: &str,
    ) -> String {
        self.create_test_user(username, password, email).await;
        self.login(username, password).await
    }

    /// Create a test admin user and return session cookies after logging in.
    pub async fn create_and_login_admin(
        &self,
        username: &str,
        password: &str,
        email: &str,
    ) -> String {
        self.create_test_admin(username, password, email).await;
        self.login(username, password).await
    }

    /// Create a test admin user directly in the database.
    pub async fn create_test_admin(&self, username: &str, password: &str, email: &str) {
        self.create_test_user_inner(username, password, email, true)
            .await;
    }

    /// Create a test user directly in the database.
    pub async fn create_test_user(&self, username: &str, password: &str, email: &str) {
        self.create_test_user_inner(username, password, email, false)
            .await;
    }

    /// Put the account `name` on the site served on `host`, when `host` is a
    /// site's own: an account belongs to one tenant and signs in on its host
    /// only, so a test that signs an account in on a site's host first makes
    /// it that site's. A network host, an unknown host and a single site
    /// leave the account where it is. Call it before the account is
    /// referenced by anything (membership, authored rows).
    pub async fn put_account_on_host(&self, name: &str, host: &str) {
        let Some(tenant) = self.state.tenant_domains().lookup(host) else {
            return;
        };
        if tenant.id == trovato_kernel::models::tenant::DEFAULT_TENANT_ID {
            return;
        }
        // A site that holds an account of that name already (the copy a second
        // site made for a shared owner) gets the password of the one that has
        // it, and nothing moves.
        sqlx::query(
            "UPDATE users u SET pass = other.pass FROM \
               (SELECT pass FROM users WHERE LOWER(name) = LOWER($1) AND pass <> '' LIMIT 1) other \
             WHERE LOWER(u.name) = LOWER($1) AND u.tenant_id = $2 AND u.pass = ''",
        )
        .bind(name)
        .bind(tenant.id)
        .execute(&self.db)
        .await
        .expect("Failed to give the site's account a password");
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM users WHERE LOWER(name) = LOWER($1) AND tenant_id = $2)",
        )
        .bind(name)
        .bind(tenant.id)
        .fetch_one(&self.db)
        .await
        .expect("Failed to look up the site's account");
        if exists {
            return;
        }
        // A network account moves to the site, keeping its id.
        let moved = sqlx::query(
            "UPDATE users SET tenant_id = $2 WHERE LOWER(name) = LOWER($1) AND tenant_id = $3",
        )
        .bind(name)
        .bind(tenant.id)
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .execute(&self.db)
        .await
        .expect("Failed to put the test account on the site")
        .rows_affected();
        if moved > 0 {
            return;
        }
        // One of another site's: the person signs in here too, as a second
        // account of this site with the same name and password.
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
             SELECT gen_random_uuid(), name, pass, '', 1, $2 FROM users \
             WHERE LOWER(name) = LOWER($1) AND tenant_id <> $2 AND pass <> '' LIMIT 1 \
             ON CONFLICT DO NOTHING",
        )
        .bind(name)
        .bind(tenant.id)
        .execute(&self.db)
        .await
        .expect("Failed to copy the test account onto the site");
    }

    /// Make the network account `user_id` an account of the site `tenant`: the
    /// account a test then makes a member of that site or signs in on its
    /// host. Only a network account moves; one already on a site stays.
    pub async fn put_account_on_tenant(&self, user_id: Uuid, tenant: Uuid) {
        if tenant == trovato_kernel::models::tenant::DEFAULT_TENANT_ID {
            return;
        }
        sqlx::query("UPDATE users SET tenant_id = $2 WHERE id = $1 AND tenant_id = $3")
            .bind(user_id)
            .bind(tenant)
            .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
            .execute(&self.db)
            .await
            .expect("Failed to put the test account on the site");
        sqlx::query("DELETE FROM user_tenant WHERE user_id = $1 AND tenant_id <> $2")
            .bind(user_id)
            .bind(tenant)
            .execute(&self.db)
            .await
            .expect("Failed to end the test account's other memberships");
    }

    /// An account of `tenant` standing for `source`, for rows a test writes on
    /// a site: content names an author of its own tenant, so a test that wrote
    /// a site's item as a network account has the site hold a copy of it (same
    /// name, no address, no password), made once and found again by its
    /// derived id. `source` itself when it already belongs to `tenant`, and
    /// for the anonymous account. The copy goes with the site's rows
    /// (`DELETE FROM users WHERE tenant_id = ...`).
    pub async fn account_on(&self, tenant: Uuid, source: Uuid) -> Uuid {
        if source.is_nil() {
            return source;
        }
        let home: Option<Uuid> = sqlx::query_scalar("SELECT tenant_id FROM users WHERE id = $1")
            .bind(source)
            .fetch_optional(&self.db)
            .await
            .expect("Failed to look up the test account");
        if home.is_none_or(|home| home == tenant) {
            return source;
        }
        let id = trovato_kernel::services::tenant_service::site_account_id(tenant, source);
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
             SELECT $1, name, '', '', 1, $2 FROM users WHERE id = $3 ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(tenant)
        .bind(source)
        .execute(&self.db)
        .await
        .expect("Failed to copy the test account onto the site");
        // The site may hold an account of that name already (one a test signed
        // in on its host): that one stands for `source` there.
        sqlx::query_scalar(
            "SELECT u.id FROM users u JOIN users s ON LOWER(s.name) = LOWER(u.name) \
             WHERE s.id = $2 AND u.tenant_id = $1",
        )
        .bind(tenant)
        .bind(source)
        .fetch_one(&self.db)
        .await
        .expect("Failed to find the test account on the site")
    }

    /// Ensure a plugin is installed in the DB and enabled in-memory.
    ///
    /// Tests that hit plugin-gated routes must call this to make the routes
    /// accessible, since CI starts with a clean database (no plugins installed).
    pub async fn ensure_plugin_enabled(&self, plugin_name: &str) {
        trovato_kernel::plugin::status::install_plugin(&self.db, plugin_name, "1.0.0")
            .await
            .expect("Failed to install plugin in test DB");
        self.state.set_plugin_enabled(plugin_name, true);
    }

    /// Ensure the `conference` item type exists with the 12-field tutorial schema.
    ///
    /// The tutorial walks users through creating this type via the admin UI.
    /// This method seeds the same structure programmatically. Idempotent — safe
    /// to call from any test.
    pub async fn ensure_conference_type(&self) {
        use trovato_sdk::types::{FieldDefinition, FieldType};

        // Serialize the whole check-then-insert against every other seeder, in
        // any thread or process, sharing this database. See
        // `CONFERENCE_SEED_LOCK` for why a plain EXISTS check is not enough.
        let mut tx = self.db.begin().await.expect("begin conference type seed");
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(CONFERENCE_SEED_LOCK)
            .execute(&mut *tx)
            .await
            .expect("take conference seed lock");

        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM item_type WHERE type = 'conference')")
                .fetch_one(&mut *tx)
                .await
                .unwrap();

        if exists {
            tx.commit().await.expect("commit conference type seed");
            // Another process on this database (the flake gate's other lane)
            // may have seeded the row after this app loaded its types: that
            // process cached it, this app has not, and its pages would list
            // no conference type.
            if !self.state.content_types().exists("conference") {
                self.state
                    .content_types()
                    .reload_from_db()
                    .await
                    .expect("load the conference type another process seeded");
            }
            return;
        }

        // The conference type keeps its File fields, which work for all of 1.x.
        #[allow(deprecated)]
        let fields = vec![
            FieldDefinition::new("field_url", FieldType::Text { max_length: None })
                .label("Website URL"),
            FieldDefinition::new("field_start_date", FieldType::Date)
                .label("Start Date")
                .required(),
            FieldDefinition::new("field_end_date", FieldType::Date)
                .label("End Date")
                .required(),
            FieldDefinition::new("field_city", FieldType::Text { max_length: None }).label("City"),
            FieldDefinition::new("field_country", FieldType::Text { max_length: None })
                .label("Country"),
            FieldDefinition::new("field_online", FieldType::Boolean).label("Online"),
            FieldDefinition::new("field_cfp_url", FieldType::Text { max_length: None })
                .label("CFP URL"),
            FieldDefinition::new("field_cfp_end_date", FieldType::Date).label("CFP End Date"),
            FieldDefinition::new("field_description", FieldType::Blocks).label("Description"),
            FieldDefinition::new("field_language", FieldType::Text { max_length: None })
                .label("Language"),
            FieldDefinition::new("field_source_id", FieldType::Text { max_length: None })
                .label("Source ID"),
            FieldDefinition::new("field_editor_notes", FieldType::TextLong).label("Editor Notes"),
            FieldDefinition::new("field_logo", FieldType::File).label("Logo"),
            FieldDefinition::new("field_venue_photo", FieldType::File).label("Venue Photo"),
        ];

        let settings = serde_json::json!({
            "fields": serde_json::to_value(&fields).unwrap(),
            "title_label": "Conference Name",
        });

        sqlx::query(
            r#"INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings)
               VALUES ('conference', 'Conference', 'A tech conference or meetup event', true,
                       'Conference Name', 'core', $1)
               ON CONFLICT (type) DO NOTHING"#,
        )
        .bind(&settings)
        .execute(&mut *tx)
        .await
        .expect("failed to seed conference item type");

        tx.commit().await.expect("commit conference type seed");

        // Register in the content type cache so API endpoints see it
        self.state
            .content_types()
            .replace(
                "conference",
                "Conference",
                Some("A tech conference or meetup event"),
                settings,
            )
            .await
            .ok(); // Overwrites the row and the cache entry alike
    }

    /// Seed the 3 tutorial conferences (RustConf 2026, EuroRust 2026,
    /// WasmCon Online 2026). Ensures the conference type exists first.
    /// Idempotent — safe to call from any test.
    pub async fn ensure_conference_items(&self) {
        self.ensure_conference_type().await;

        let now = chrono::Utc::now().timestamp();
        let nil_author = Uuid::nil();
        let live_stage = trovato_kernel::models::stage::LIVE_STAGE_ID;

        // One lock for the whole batch, so a concurrent seeder either sees all
        // three conferences or none — never a half-seeded set.
        let mut tx = self.db.begin().await.expect("begin conference item seed");
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(CONFERENCE_SEED_LOCK)
            .execute(&mut *tx)
            .await
            .expect("take conference seed lock");

        let conferences = [
            (
                "RustConf 2026",
                serde_json::json!({
                    "field_url": "https://rustconf.com",
                    "field_start_date": "2026-09-09",
                    "field_end_date": "2026-09-11",
                    "field_city": "Portland",
                    "field_country": "United States",
                    "field_cfp_url": "https://rustconf.com/cfp",
                    "field_cfp_end_date": "2026-06-15",
                    "field_description": "The official Rust conference, featuring talks on the latest Rust developments.",
                    "field_language": "en"
                }),
            ),
            (
                "EuroRust 2026",
                serde_json::json!({
                    "field_url": "https://eurorust.eu",
                    "field_start_date": "2026-10-15",
                    "field_end_date": "2026-10-16",
                    "field_city": "Paris",
                    "field_country": "France",
                    "field_description": "Europe's premier Rust conference, bringing together Rustaceans from across the continent.",
                    "field_language": "en"
                }),
            ),
            (
                "WasmCon Online 2026",
                serde_json::json!({
                    "field_url": "https://wasmcon.dev",
                    "field_start_date": "2026-07-22",
                    "field_end_date": "2026-07-23",
                    "field_online": true,
                    "field_description": "A virtual conference dedicated to WebAssembly, covering toolchains, runtimes, and the component model.",
                    "field_language": "en"
                }),
            ),
        ];

        for (title, fields) in &conferences {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM item WHERE type = 'conference' AND title = $1)",
            )
            .bind(title)
            .fetch_one(&mut *tx)
            .await
            .unwrap();

            if exists {
                continue;
            }

            let item_id = Uuid::now_v7();
            let rev_id = Uuid::now_v7();

            sqlx::query(
                r#"INSERT INTO item (id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id)
                   VALUES ($1, 'conference', $2, $3, 1, $4, $4, 0, 0, $5, $6)"#,
            )
            .bind(item_id)
            .bind(title)
            .bind(nil_author)
            .bind(now)
            .bind(fields)
            .bind(live_stage)
            .execute(&mut *tx)
            .await
            .expect("failed to seed conference item");

            sqlx::query(
                r#"INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log)
                   VALUES ($1, $2, $3, $4, 1, $5, $6, 'Tutorial seed')"#,
            )
            .bind(rev_id)
            .bind(item_id)
            .bind(nil_author)
            .bind(title)
            .bind(fields)
            .bind(now)
            .execute(&mut *tx)
            .await
            .expect("failed to seed conference revision");

            sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2")
                .bind(rev_id)
                .bind(item_id)
                .execute(&mut *tx)
                .await
                .expect("failed to link revision to item");
        }

        tx.commit().await.expect("commit conference item seed");
    }

    async fn create_test_user_inner(
        &self,
        username: &str,
        password: &str,
        email: &str,
        is_admin: bool,
    ) {
        use argon2::{
            Argon2,
            password_hash::{PasswordHasher, SaltString, rand_core::OsRng},
        };

        // Use minimal Argon2 params for test speed — production uses RFC 9106
        // params (m=65536, t=3, p=4) but that's too slow for 50+ test users.
        let password = password.to_owned();
        let password_hash = tokio::task::spawn_blocking(move || {
            let salt = SaltString::generate(&mut OsRng);
            let params = argon2::Params::new(
                4 * 1024, // 4 MiB (minimum viable, 16x less than production)
                1,        // 1 iteration
                1,        // 1 lane
                None,
            )
            .expect("test Argon2 params are valid");
            let argon2 = Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
            argon2
                .hash_password(password.as_bytes(), &salt)
                .expect("Failed to hash password")
                .to_string()
        })
        .await
        .expect("Argon2 hashing task panicked");

        let id = Uuid::now_v7();

        // An administrator is an account holding a role with the every
        // permission setting, nothing else: the network's `administrator` role
        // the migration creates. One statement writes the account and its
        // administrator role together, so another process removing an account
        // of the same name cannot land between the two.
        //
        // The conflict target is the name, so a second process inserting the
        // same account at the same moment can still hit the unique index on the
        // mail address (checked only after the name), or lose the account to
        // that process's cleanup before its role row lands. Either error means
        // the other statement has finished, so the same statement run again
        // takes the name conflict path or inserts afresh.
        let mut attempt = 0;
        loop {
            attempt += 1;
            let written = sqlx::query(
                r#"
            WITH account AS (
                INSERT INTO users (id, name, pass, mail, status)
                VALUES ($1, $2, $3, $4, 1)
                ON CONFLICT (tenant_id, (LOWER(name))) DO UPDATE SET pass = $3
                RETURNING id
            ),
            granted AS (
                INSERT INTO user_roles (user_id, role_id)
                SELECT account.id, roles.id FROM account, roles
                WHERE $5 AND roles.name = 'administrator' AND roles.is_admin
                  AND roles.tenant_id IS NULL
                ON CONFLICT DO NOTHING
            ),
            revoked AS (
                DELETE FROM user_roles
                WHERE NOT $5 AND user_id IN (SELECT id FROM account)
                  AND role_id IN (SELECT id FROM roles WHERE is_admin)
            )
            SELECT 1
            "#,
            )
            .bind(id)
            .bind(username)
            .bind(&password_hash)
            .bind(email)
            .bind(is_admin)
            .execute(&self.db)
            .await;
            match written {
                Ok(_) => break,
                Err(sqlx::Error::Database(e))
                    if attempt < 5 && matches!(e.code().as_deref(), Some("23505" | "23503")) => {}
                Err(e) => panic!("Failed to create test user: {e:?}"),
            }
        }
    }
}

/// Extract Set-Cookie headers from a response for use in subsequent requests.
pub fn extract_cookies(response: &Response) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|cookie| {
            // Extract just the cookie name=value, ignoring attributes
            cookie.split(';').next()
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Derive a deterministic fake IP from a username, or from any other key.
///
/// Each test user gets a unique IP in the 10.x.x.x range so that parallel tests
/// never share a rate-limit bucket. `TestApp::login` uses it for the `login`
/// bucket; a test that makes several requests of its own should use it for those
/// too, or they all land in the shared `127.0.0.1` bucket, which is 100 requests
/// a minute for the whole suite.
pub fn test_ip_for(username: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    username.hash(&mut hasher);
    let h = hasher.finish();
    format!(
        "10.{}.{}.{}",
        (h >> 16) as u8,
        (h >> 8) as u8,
        (h as u8).max(1) // avoid .0 which could be confused with a network address
    )
}

/// Serializes the plugin migration below across tests, binaries and shards.
pub const TRANSLATION_MIGRATION_LOCK: i64 = 0x_7A11_0000_0001;

/// Give `item` a translation into `language`, in place of one it has: the item
/// beside its original that the kernel stores one as, made by the function of
/// the database that moved the stored ones. No tap is fired and nothing cached
/// is dropped, as with any row a test writes itself.
pub async fn translate(
    db: &sqlx::PgPool,
    item: uuid::Uuid,
    language: &str,
    title: &str,
    fields: serde_json::Value,
) -> uuid::Uuid {
    let mut tx = db.begin().await.expect("begin a translation");
    sqlx::query("DELETE FROM item WHERE host_id = $1 AND kind = 8 AND language = $2")
        .bind(item)
        .bind(language)
        .execute(&mut *tx)
        .await
        .expect("remove the translation before");
    let made: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT translation_into_item($1, $2, $3, $4, t.now, t.now, false, t.now) \
         FROM (SELECT extract(epoch FROM now())::bigint AS now) t",
    )
    .bind(item)
    .bind(language)
    .bind(title)
    .bind(fields)
    .fetch_one(&mut *tx)
    .await
    .expect("translate an item");
    tx.commit().await.expect("commit a translation");
    made.expect("the item to translate")
}

/// Remove every translation of `item`, with its versions.
pub async fn remove_translations(db: &sqlx::PgPool, item: uuid::Uuid) {
    let _ = sqlx::query("DELETE FROM item WHERE host_id = $1 AND kind = 8")
        .bind(item)
        .execute(db)
        .await;
}

/// Apply `trovato_content_translation`'s own migrations, which do nothing where
/// the kernel has `item_translation`.
///
/// Shared by every test that touches `item_translation`.
///
/// The shared app discovers no plugins (its plugin directory is relative to the
/// test's working directory), so the table exists only if some earlier test in
/// the same database booted with the real plugins directory. Depending on that
/// is depending on shard order, so the fixture runs the migration itself. It is
/// idempotent: applied files are recorded in `plugin_migration` and skipped.
///
/// Driven on its own thread against the shared runtime, the way `shared_app`
/// builds the app: the migration runner's future does not meet `run_test`'s
/// `Send` bound.
pub fn ensure_translation_table(app: &TestApp) {
    ensure_plugin_tables(app, "trovato_content_translation");
}

/// Apply one plugin's own migrations, as [`ensure_translation_table`] does for
/// the translation plugin: `trovato_search`'s `pagefind_index_status`, say.
pub fn ensure_plugin_tables(app: &TestApp, plugin: &'static str) {
    let dir = project_root().join("plugins").join(plugin);
    let info = trovato_kernel::plugin::PluginInfo::parse(&dir.join(format!("{plugin}.info.toml")))
        .expect("parse the plugin manifest");
    let db = app.db.clone();
    let handle = shared_runtime_handle();

    // One at a time in this process: every caller that waits below has a
    // connection beyond the pool's, so a process opens one and not one a test.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    std::thread::spawn(move || {
        handle.block_on(async move {
            // The migration runs on a connection of its own meanwhile, and any
            // concurrent caller waits here. Detached, so that a panic below
            // closes the session and with it gives the lock back.
            let mut guard = db
                .acquire()
                .await
                .expect("a connection for the migration lock")
                .detach();
            wait_for_key(&mut guard, TRANSLATION_MIGRATION_LOCK).await;
            let result =
                trovato_kernel::plugin::migration::run_plugin_migrations(&db, plugin, &info, &dir)
                    .await;
            sqlx::query("SELECT pg_advisory_unlock($1)")
                .bind(TRANSLATION_MIGRATION_LOCK)
                .execute(&mut guard)
                .await
                .expect("release the migration lock");
            let _ = sqlx::Connection::close(guard).await;
            result.expect("run the plugin migrations");
        });
    })
    .join()
    .expect("plugin migration thread panicked");
}

// =============================================================================
// Users, roles and stages
//
// These four were private copies in several test files each (`user_holding` and
// `grant_via_role` in three, `create_test_stage` in two). The read-path access
// work needed them in more files again, so they live here once rather than
// becoming a fourth and third copy.
// =============================================================================

/// `fields` with the conference type's required dates added when it lacks
/// them: the type marks `field_start_date` and `field_end_date` required, and
/// every write judges that. For a test that writes conferences and is not
/// about required fields.
pub fn with_conference_dates(mut fields: serde_json::Value) -> serde_json::Value {
    if let Some(map) = fields.as_object_mut() {
        map.entry("field_start_date")
            .or_insert_with(|| serde_json::json!("2026-05-01"));
        map.entry("field_end_date")
            .or_insert_with(|| serde_json::json!("2026-05-02"));
    }
    fields
}

/// A unique username, so parallel test binaries never share a user, a
/// rate-limit bucket, or a password.
pub fn username(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::now_v7().simple())
}

/// A name no other test, and no other copy of this test, will ever use: for
/// any row a test creates and owns (a config key, a type, a path alias), so
/// two tests, or two processes running the same test, never write one row.
/// Pair it with [`defer_cleanup`] to remove the row when the test ends.
/// `prefix` plus 33 characters.
pub fn owned_name(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::now_v7().simple())
}

/// The id of an already-created test user.
pub async fn user_id_of(app: &TestApp, name: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(name)
        .fetch_one(&app.db)
        .await
        .expect("test user should exist")
}

/// Create a role named `name`, and delete it again when the test ends.
///
/// The one way a test should make a role. Several files grew their own copy of
/// this insert, each with its own name prefix and none of them removing what it
/// made; routing them all through here is what keeps the role table from
/// growing by a hundred rows a run. See [`track_test_role`] for why that
/// matters.
///
/// Upserts on the name, like the hand-written copies it replaces, so a fixture
/// that derives a role name from a user it already created is idempotent.
pub async fn create_test_role(app: &TestApp, name: &str) -> Uuid {
    let role_id: Uuid = sqlx::query_scalar(
        "INSERT INTO roles (id, name) VALUES ($1, $2) \
         ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(name)
    .fetch_one(&app.db)
    .await
    .unwrap_or_else(|e| panic!("create test role '{name}': {e}"));
    track_test_role(&app.db, role_id);
    role_id
}

/// Grant `permissions` to `user_id` through a role, the way a real site does.
pub async fn grant_via_role(app: &TestApp, user_id: Uuid, permissions: &[&str]) {
    use trovato_kernel::models::Role;

    let role = Role::create(&app.db, &format!("testrole-{}", Uuid::now_v7().simple()))
        .await
        .expect("create role");
    track_test_role(&app.db, role.id);
    for permission in permissions {
        Role::add_permission(&app.db, role.id, permission)
            .await
            .expect("add permission to role");
    }
    Role::assign_to_user(&app.db, user_id, role.id)
        .await
        .expect("assign role to user");
    app.state.permissions().invalidate_user(user_id);
}

/// Make a scoped subscriber (`.with_subscriber(..)` on one request) see every
/// event that request emits, while other tests run requests at the same time.
///
/// Call it before creating the scoped subscriber.
///
/// tracing-core caches each callsite's interest the first time the callsite
/// fires. When exactly one dispatcher is alive, it asks the default subscriber
/// *of the thread the callsite fired on*, not the live one. A binary with no
/// global subscriber and one scoped capture is in that state. A concurrent
/// test's request on another thread then fixes `never` on `sqlx::query`, the
/// response trace or a warning, and the capture misses them for the rest of
/// the run. It sees no statements and no warnings, and only when the tests
/// run in parallel.
///
/// A global no-op subscriber is never dropped. With it there are always two
/// dispatchers while a capture is alive, and every interest is asked of all
/// of them. It enables nothing, so the binary logs nothing it did not
/// before.
pub fn scoped_subscribers_see_every_callsite() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = tracing::subscriber::set_global_default(tracing::subscriber::NoSubscriber::new());
    });
}

/// Install `subscriber` as the binary's global subscriber, while other tests
/// run statements on other threads, without a callsite being cached as
/// `never` on the way.
///
/// `set_global_default` registers the new dispatcher (`Dispatch::new`), which
/// raises tracing's maximum level, before it stores it as the global one.
/// While it is the only dispatcher, tracing-core asks a callsite that first
/// fires in that gap of the thread's default (`get_default`), which is still
/// no subscriber, so a concurrent test's statement fixes `never` on
/// `sqlx::query` and the subscriber sees no statement for the rest of the
/// run. A dispatcher that enables nothing (its level hint is `OFF`, so the
/// level stays where it was), registered first and never dropped, makes the
/// new one the second: tracing-core then asks every registered dispatcher,
/// the new one among them, from before the level rises.
///
/// # Errors
///
/// Another global subscriber is already installed.
pub fn set_global_subscriber<S>(
    subscriber: S,
) -> Result<(), tracing::subscriber::SetGlobalDefaultError>
where
    S: tracing::Subscriber + Send + Sync + 'static,
{
    use tracing_subscriber::layer::SubscriberExt;
    static FIRST: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
    FIRST.get_or_init(|| {
        tracing::Dispatch::new(
            tracing_subscriber::registry().with(tracing_subscriber::filter::LevelFilter::OFF),
        )
    });
    tracing::subscriber::set_global_default(subscriber)
}

/// Wait until the cache generations bumped by this test's writes so far have
/// been seen and cleared.
///
/// A write bumps its kind from a background task and every server's watcher
/// clears that kind on its next 250 ms poll, this one included. A test that
/// warms a cache and then measures the next request has to let those clears
/// land first, or one can arrive between the two.
pub async fn settle_cache_generations() {
    tokio::time::sleep(std::time::Duration::from_millis(750)).await;
}

/// Delete the default tenant's site theme (themes part (o1)). A save of its
/// theme keys records a revision, and that tenant is never deleted, so a
/// test that deletes those keys afterwards deletes this too. Call it after
/// deleting the keys. It takes the lock a recording takes, so a rebuild in
/// another process records before it or finds nothing to record after it.
///
/// # Panics
///
/// Panics if the delete fails.
pub async fn delete_default_site_theme(db: &sqlx::PgPool) {
    let mut tx = db.begin().await.expect("begin");
    for sql in [
        "SELECT pg_advisory_xact_lock(hashtextextended('site_theme:' || $1::text, 0))",
        "DELETE FROM site_theme_live WHERE tenant_id = $1",
        "DELETE FROM site_theme_revision WHERE tenant_id = $1",
    ] {
        sqlx::query(sql)
            .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
            .execute(&mut *tx)
            .await
            .expect("delete the default site theme");
    }
    tx.commit().await.expect("commit");
}

/// Create a non-superuser holding exactly `permissions`, and log them in.
///
/// Returns the user's id and their session cookies.
pub async fn user_holding(app: &TestApp, prefix: &str, permissions: &[&str]) -> (Uuid, String) {
    let name = username(prefix);
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = user_id_of(app, &name).await;
    if !permissions.is_empty() {
        grant_via_role(app, id, permissions).await;
    }
    let cookies = app.login(&name, "test-password-123").await;
    (id, cookies)
}

/// Create an account named for `prefix` and this call alone, an administrator
/// when `admin`, sign it in, and remove it when the test ends.
///
/// For the account a test signs in as: a fixed name is created by both copies
/// of the test at once when two processes share the database, and the second
/// insert fails on the mail index, or one copy's cleanup removes the other's
/// account. Returns the name and the session cookies.
pub async fn owned_login(app: &TestApp, prefix: &str, admin: bool) -> (String, String) {
    let name = username(prefix);
    let mail = format!("{name}@test.local");
    let password = "correct-horse-battery-staple";
    let cookies = if admin {
        app.create_and_login_admin(&name, password, &mail).await
    } else {
        app.create_and_login_user(&name, password, &mail).await
    };
    remove_account_on_exit(app, &name);
    (name, cookies)
}

/// Remove the account `name`, and with it its credentials, when the current test
/// ends. For a name made with [`username`], which no later run uses again.
pub fn remove_account_on_exit(app: &TestApp, name: &str) {
    let (db, name) = (app.db.clone(), name.to_string());
    defer_cleanup(move || async move {
        let _ = remove_account(&db, &name).await;
    });
}

/// Remove the account `name`, which may be an administrator's: under the lock
/// of the guard that keeps the last one, or a deletion under way in another test
/// sees the last administrator go between its two counts and is refused.
pub async fn remove_account(db: &PgPool, name: &str) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    trovato_kernel::models::role::AdminGuard::begin(&mut tx)
        .await
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    sqlx::query("DELETE FROM users WHERE name = $1")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Create a stage with a unique label and machine name.
///
/// `visibility: None` takes the column default, which is **internal** — the
/// property the autocomplete and MCP list tests rely on.
pub async fn create_test_stage(app: &TestApp, prefix: &str) -> Uuid {
    use trovato_kernel::models::stage::{CreateStage, Stage};

    // The random tail of a v7 id: its first eight digits are the clock, the
    // same for every stage made in the same minute.
    let id = Uuid::now_v7().simple().to_string();
    let suffix = &id[24..];
    let stage = Stage::create(
        &app.db,
        CreateStage {
            label: format!("{prefix} {suffix}"),
            machine_name: format!("{prefix}_{suffix}"),
            description: None,
            visibility: None,
            is_default: None,
            weight: None,
        },
    )
    .await
    .expect("failed to create test stage");
    stage.id
}

// =============================================================================
// An ItemService with the field-access reference plugin loaded
// =============================================================================

/// Build an [`ItemService`] whose dispatcher has `trovato_field_access_ref`
/// loaded, over `pool`.
///
/// Its default rules deny `ssn` on type `person` to a viewer without
/// `view pii`, which is how a test asks for a real field-access **denial**: the
/// shared `TestApp` loads no field-access plugin, so every governed field there
/// fails open.
///
/// `pool` is the caller's: `field_access_plugin_test` passes a lazy,
/// never-connected pool (the plugin's `variables_get` then falls back to its
/// baked-in rules, so that file needs no infrastructure), while the AI chat and
/// Pagefind tests pass the live test pool because the kernel code under test
/// reads items out of it.
///
/// Panics with a build hint if the fixture `.wasm` is missing — CI builds it
/// before the test job; locally `cargo build -p trovato_field_access_ref
/// --target wasm32-wasip1 --release && cp …` is the same step.
pub fn item_service_with_ref_plugin(pool: PgPool) -> trovato_kernel::content::ItemService {
    use std::sync::Arc;
    use std::time::Duration;
    use trovato_kernel::content::ItemService;
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{RequestServices, TapDispatcher, TapRegistry};

    // The HTTP client below takes the process default TLS provider, and these
    // tests start no app that installs it.
    trovato_kernel::tls::install_crypto_provider();
    // One runtime for the whole test process. A runtime's timer thread keeps its
    // engine for as long as the process lives, and an engine reserves about
    // 4 TB of address space, so some thirty of them are all that fit.
    static RUNTIME: std::sync::OnceLock<Arc<PluginRuntime>> = std::sync::OnceLock::new();
    let runtime = Arc::clone(RUNTIME.get_or_init(|| {
        let name = "trovato_field_access_ref";
        let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
        runtime
            .load_plugin(&project_root().join("plugins").join(name))
            .unwrap_or_else(|e| {
                panic!(
                    "failed to load fixture '{name}': {e:#}\n\
                     build it first: cargo build -p {name} --target wasm32-wasip1 --release \
                     && cp target/wasm32-wasip1/release/{name}.wasm plugins/{name}/"
                )
            });
        Arc::new(runtime)
    }));
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));

    let services =
        RequestServices::for_background(pool.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(Arc::clone(&runtime));

    ItemService::new(
        pool,
        dispatcher,
        services,
        Duration::from_secs(60),
        Default::default(),
    )
}

impl TestApp {
    /// Send the mail queued for `recipients` now, through this app's transport
    /// (BG18). Mail is queued in `mail_outbox` and sent by workers; a test app
    /// runs none, because the outbox is shared by every test using the
    /// database and a worker would send their messages through this app's
    /// sink. Draining by recipient touches this test's messages only.
    ///
    /// Panics when the app has no mail configured.
    pub async fn deliver_mail_to(
        &self,
        recipients: &[&str],
    ) -> trovato_kernel::services::mail_worker::DrainStats {
        use trovato_kernel::services::mail_worker::{DrainScope, Lane, MailWorker};
        let email = self.state.email().expect("this app has mail configured");
        let scope = DrainScope::Recipients(recipients.iter().map(|r| r.to_string()).collect());
        let stats = MailWorker::new(email, Lane::Any, scope)
            .drain()
            .await
            .expect("drain the outbox");
        // Held means the site's hourly limit was reached, which on a
        // long-lived local database can follow many suite runs in one hour.
        // Say so here rather than as a confusing sink assertion later.
        assert_eq!(
            stats.held, 0,
            "test mail was held by a sending limit (a long-lived database? recreate it): {stats:?}"
        );
        stats
    }
}

/// A visitor on the account recovery page (`/user/recover`), posting its steps
/// as the page does: the CSRF token the page was served with in
/// `X-CSRF-Token`, and after each answer the next token that answer carries.
pub struct RecoveryVisit {
    /// The visitor's cookies, updated from every answer that sets one.
    pub cookies: String,
    token: String,
    ip: String,
}

impl RecoveryVisit {
    /// Open the recovery page from `ip`.
    pub async fn open(app: &TestApp, ip: &str) -> Self {
        let response = app
            .request(
                Request::get("/user/recover")
                    .header("x-forwarded-for", ip)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "GET /user/recover");
        let cookies = extract_cookies(&response);
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&bytes);
        let marker = "name=\"csrf-token\" content=\"";
        let start = html.find(marker).expect("the recovery page holds a token") + marker.len();
        let end = start + html[start..].find('"').unwrap();
        Self {
            cookies,
            token: html[start..end].to_string(),
            ip: ip.to_string(),
        }
    }

    /// POST one step of the flow with a JSON body.
    pub async fn post(&mut self, app: &TestApp, path: &str, body: String) -> Response {
        let response = app
            .request_with_cookies(
                Request::post(path)
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &self.ip)
                    .header("x-csrf-token", &self.token)
                    .body(Body::from(body))
                    .unwrap(),
                &self.cookies,
            )
            .await;
        let cookies = extract_cookies(&response);
        if !cookies.is_empty() {
            self.cookies = cookies;
        }
        if let Some(next) = response
            .headers()
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok())
        {
            self.token = next.to_string();
        }
        response
    }
}

// =============================================================================
// Forms built through the forms pipeline
// =============================================================================

/// The `<form>` whose id is `form_id` on `html`, or `None`.
pub fn form_in<'a>(html: &'a str, form_id: &str) -> Option<&'a str> {
    let at = html.find(&format!(r#"<form id="{form_id}""#))?;
    let end = html[at..].find("</form>")? + at;
    Some(&html[at..end])
}

/// The value of the input named `name` on `html`, entities for `&` and `/`
/// read back, or `None`.
pub fn input_value_in(html: &str, name: &str) -> Option<String> {
    let at = html.find(&format!(r#"name="{name}""#))?;
    let start = html[..at].rfind('<')?;
    let end = at + html[at..].find('>')?;
    let tag = &html[start..end];
    let vat = tag.find(r#"value=""#)? + 7;
    let vend = tag[vat..].find('"')? + vat;
    Some(tag[vat..vend].replace("&#x2F;", "/").replace("&amp;", "&"))
}

/// The build id of the form `form_id` on `html`: what a browser posts back
/// as `_form_build_id` with the form's fields, since a pipeline form is
/// refused as expired without it.
///
/// # Panics
///
/// Panics when the page has no such form.
pub fn form_build_id(html: &str, form_id: &str) -> String {
    let form = form_in(html, form_id).unwrap_or_else(|| panic!("no form {form_id} on the page"));
    input_value_in(form, "_form_build_id").expect("the form carries a build id")
}

/// `_token=…&_form_build_id=…` for the form `form_id` on `html`, urlencoded,
/// to start a submission body with.
///
/// # Panics
///
/// Panics when the page has no such form.
pub fn form_fields(html: &str, form_id: &str) -> String {
    let form = form_in(html, form_id).unwrap_or_else(|| panic!("no form {form_id} on the page"));
    let token = input_value_in(form, "_token").expect("the form carries a CSRF token");
    format!(
        "_token={}&_form_build_id={}",
        urlencoding::encode(&token),
        urlencoding::encode(&form_build_id(html, form_id))
    )
}

/// The paths of the item chunks a sitemap index lists, in order: `/sitemap.xml`
/// is an index since B501, and a test that looks for an item reads each chunk.
pub fn sitemap_chunk_paths(index: &str) -> Vec<String> {
    index
        .split("<loc>")
        .skip(1)
        .filter_map(|part| part.split("</loc>").next())
        .filter_map(|loc| loc.find("/sitemap-items-").map(|at| loc[at..].to_string()))
        .collect()
}

/// The sitemap of the site the caller runs in (the default site outside a
/// `tenant_scope::scope`) as its anonymous visitor reads it: the index, then
/// every item chunk it names, joined. Built by the handlers the routes call
/// (`index_xml` and `chunk_xml`), at a chunk size reserved for this call.
///
/// Where the chunks start is cached per site, stage and chunk size, and a
/// site with nothing to list keeps its empty list for a minute. Read at the
/// production size on the default site, which every test shares, the list a
/// request left there before the caller's items existed hides them (B575bq).
/// A chunk size above any the routes use, reserved in `REDIS_URL` (where the
/// shared app caches) so no concurrent caller in any process holds it too,
/// gives this call a list of its own, walked when it first asks, after its
/// items exist. The list and the reservation are removed when the test ends.
///
/// # Panics
///
/// Panics if Redis cannot be reached, or if the index or a chunk it names is
/// not served.
pub async fn sitemap_at_own_chunk_size(app: &TestApp) -> String {
    use trovato_kernel::routes::sitemap::SITEMAP_CHUNK;
    let redis_url = trovato_test_utils::env::redis_url();
    let mut conn = redis::Client::open(redis_url.as_str())
        .expect("redis url")
        .get_multiplexed_async_connection()
        .await
        .expect("redis connection");
    // At most twice a chunk the routes serve, so a chunk holds no more than
    // two of theirs would.
    let size = loop {
        let random = usize::try_from(Uuid::now_v7().as_u128() % SITEMAP_CHUNK as u128)
            .expect("below SITEMAP_CHUNK");
        let size = SITEMAP_CHUNK + 1 + random;
        let reserved: Option<String> = redis::cmd("SET")
            .arg(own_chunk_size_reservation(size))
            .arg(1)
            .arg("NX")
            .arg("EX")
            .arg(3600)
            .query_async(&mut conn)
            .await
            .expect("reserve a chunk size");
        if reserved.is_some() {
            break size;
        }
    };
    // Registered once the size is this call's: the reservation goes last,
    // after the lists cached at its size.
    defer_cleanup(move || async move {
        forget_cached_keys(&redis_url, &format!("*sitemap:items:{size}:*")).await;
        forget_cached_keys(&redis_url, &own_chunk_size_reservation(size)).await;
    });
    sitemap_at_chunk_size(app, size).await
}

/// The Redis key that reserves chunk size `size` for one
/// [`sitemap_at_own_chunk_size`] call.
fn own_chunk_size_reservation(size: usize) -> String {
    format!("test:sitemap-own-chunk-size:{size}")
}

/// The sitemap of the site the caller runs in, as [`sitemap_at_own_chunk_size`]
/// reads it, at chunk size `size`: for a caller whose site is its own, so no
/// other test's request has cached its list.
///
/// # Panics
///
/// Panics if the index or a chunk it names is not served, or if the index
/// names a chunk by any address but the one the route serves,
/// `/sitemap-items-<n>.xml` with `n` from 1 and no leading zero or sign.
pub async fn sitemap_at_chunk_size(app: &TestApp, size: usize) -> String {
    use trovato_kernel::routes::sitemap::{chunk_xml, index_xml};
    let index = index_xml(&app.state, size).await;
    assert_eq!(
        index.status(),
        StatusCode::OK,
        "the sitemap index is served"
    );
    let index = response_text(index).await;
    let mut all = String::new();
    for path in sitemap_chunk_paths(&index) {
        let n: usize = path
            .strip_prefix("/sitemap-items-")
            .and_then(|file| file.strip_suffix(".xml"))
            .and_then(|n| n.parse().ok())
            .filter(|n| *n >= 1)
            .unwrap_or_else(|| panic!("{path} names no chunk"));
        assert_eq!(
            path,
            format!("/sitemap-items-{n}.xml"),
            "the index names chunk {n} at the address the route serves"
        );
        let chunk = chunk_xml(&app.state, n, size).await;
        assert_eq!(chunk.status(), StatusCode::OK, "{path} is served");
        all.push_str(&response_text(chunk).await);
    }
    all
}

/// The body of `response` as text, refused past 64 MiB.
async fn response_text(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .expect("read the body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Delete the keys matching `pattern` in the Redis database at `redis_url`:
/// for a cleanup, so `pattern` names keys only the calling test wrote, such
/// as `t:{tenant}:*` for a site of its own. Walks the keys with `SCAN`, which
/// never holds Redis for a whole pass. Best effort, like the rest of a
/// cleanup.
pub async fn forget_cached_keys(redis_url: &str, pattern: &str) {
    let Ok(client) = redis::Client::open(redis_url) else {
        return;
    };
    let Ok(mut conn) = client.get_multiplexed_async_connection().await else {
        return;
    };
    let mut cursor: u64 = 0;
    loop {
        let Ok((next, keys)): Result<(u64, Vec<String>), _> = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(pattern)
            .arg("COUNT")
            .arg(1000)
            .query_async(&mut conn)
            .await
        else {
            return;
        };
        if !keys.is_empty() {
            let _: Result<(), _> = redis::cmd("DEL").arg(&keys).query_async(&mut conn).await;
        }
        if next == 0 {
            return;
        }
        cursor = next;
    }
}

/// A full-scope API token for `user` that may apply its own writes (`apply`),
/// removed again when the test ends with the user's tool audit rows, proposals
/// and the token. For a test that calls a tool as a person would, over the JSON
/// API.
pub async fn tool_token(app: &TestApp, user: Uuid) -> String {
    use trovato_kernel::auth_scope::TokenGrant;
    use trovato_kernel::models::api_token::ApiToken;
    let (row, raw) = ApiToken::create(&app.db, user, "tool test", &TokenGrant::full().apply(true))
        .await
        .expect("mint a tool token");
    let pool = app.db.clone();
    let id = row.id;
    defer_cleanup(move || async move {
        let _ = ApiToken::delete(&pool, id, user).await;
        let _ = sqlx::query("DELETE FROM tool_invocation WHERE user_id = $1")
            .bind(user)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM tool_proposal WHERE user_id = $1 OR decided_by = $1")
            .bind(user)
            .execute(&pool)
            .await;
    });
    raw
}

/// Call tool `name` with `input` on the JSON API as the holder of `raw` (see
/// [`tool_token`]): the status and the JSON body.
pub async fn call_tool(
    app: &TestApp,
    raw: &str,
    name: &str,
    input: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/tools/{name}"))
        .header(header::AUTHORIZATION, format!("Bearer {raw}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            "x-forwarded-for",
            format!(
                "10.80.{}.{}",
                Uuid::new_v4().as_u128() % 250,
                Uuid::new_v4().as_u128() % 250
            ),
        )
        .body(Body::from(input.to_string()))
        .expect("a tool request");
    let response = app.request(request).await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8_000_000)
        .await
        .expect("a tool response body");
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// Call tool `name` as a new member holding only `access content`, with the
/// input given as a query string (`a=1&b=two`, a value that parses as a
/// non-negative integer is a number): for the fixtures whose tools are the
/// host call probes a request used to reach through a URL.
pub async fn call_tool_as_member(
    app: &TestApp,
    name: &str,
    query: &str,
) -> (StatusCode, serde_json::Value) {
    let mut input = serde_json::Map::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let decode = |s: &str| {
            urlencoding::decode(&s.replace('+', " "))
                .map(|d| d.into_owned())
                .unwrap_or_default()
        };
        let (key, value) = (decode(key), decode(value));
        let value = match value.parse::<u64>() {
            Ok(n) if key == "body_len" => serde_json::json!(n),
            _ => serde_json::json!(value),
        };
        input.insert(key, value);
    }
    let (user, _) = user_holding(app, "tool_member", &["access content"]).await;
    let raw = tool_token(app, user).await;
    call_tool(app, &raw, name, serde_json::Value::Object(input)).await
}

/// A [`TestApp`] served over real HTTP ([`TestApp::serve`]). Stops on drop.
pub struct Served {
    /// `http://127.0.0.1:<port>`, no trailing slash.
    pub base_url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ======================================================================}

// Taking turns on the invitation sweep
// =============================================================================

/// Holds the database wide lock that serializes tests which lapse invitations
/// and then watch a sweep delete them. Dropping it closes the connection that
/// holds the session lock, which releases it.
pub struct SweepTurn {
    _conn: sqlx::PgConnection,
}

/// Wait for this test's turn at the invitation sweep.
///
/// The sweep covers every site's lapsed invitations, and the flake gate runs
/// two processes against one database: without a turn, the other process's
/// cron run deletes this test's invitations and emits their events where this
/// process cannot see them. The lock lives on a detached connection so a
/// failing test cannot leave it on a pooled one.
pub async fn sweep_turn(db: &PgPool) -> SweepTurn {
    let mut conn = db.acquire().await.expect("a connection").detach();
    sqlx::query("SELECT pg_advisory_lock(5990001)")
        .execute(&mut conn)
        .await
        .expect("the sweep lock");
    SweepTurn { _conn: conn }
}

/// The advisory lock suites take around enabling a fixture plugin for a boot.
const BOOT_PLUGIN_LOCK: i64 = 0x0040_0000_0001;

/// Build a test app with `plugins` enabled for its boot, then put their
/// status back as it was.
///
/// `AppState` loads only the plugins the database lists as enabled when it is
/// built, so a plugin enabled afterwards (`ensure_plugin_enabled`) is on but
/// is not in the plugin runtime. Boots take one advisory lock, so no two
/// see each other's change.
pub async fn boot_with_plugins_enabled(
    plugins: &[&str],
    customize: impl FnOnce(&mut Config),
) -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    ensure_database_migrated(&url).await;
    let pool = sqlx::PgPool::connect(&url)
        .await
        .expect("connect to enable plugins for the boot");
    let mut lock = pool.acquire().await.expect("acquire the boot lock");
    wait_for_key(&mut lock, BOOT_PLUGIN_LOCK).await;
    let mut before = Vec::new();
    for name in plugins {
        let status: Option<i16> =
            sqlx::query_scalar("SELECT status FROM plugin_status WHERE name = $1")
                .bind(name)
                .fetch_optional(&pool)
                .await
                .expect("read plugin status");
        before.push((*name, status));
        trovato_kernel::plugin::status::install_plugin(&pool, name, "1.0.0")
            .await
            .expect("enable the plugin for the boot");
    }
    let app = TestApp::with_config(customize).await;
    for (name, status) in before {
        match status {
            Some(status) => {
                sqlx::query("UPDATE plugin_status SET status = $1 WHERE name = $2")
                    .bind(status)
                    .bind(name)
                    .execute(&pool)
                    .await
            }
            None => {
                sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                    .bind(name)
                    .execute(&pool)
                    .await
            }
        }
        .expect("put the plugin status back");
    }
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(BOOT_PLUGIN_LOCK)
        .execute(&mut *lock)
        .await
        .expect("release the boot lock");
    app
}

/// Have `config`'s database sessions run without JIT, for an app whose tests
/// read hundreds of gather pages. When the statistics a neighbour left say
/// `item` is large, PostgreSQL compiles each of those queries for about 200 ms
/// to do under 5 ms of work, and a test of 13 s takes over a minute.
pub fn without_jit(config: &mut Config) {
    let sep = if config.database_url.contains('?') {
        '&'
    } else {
        '?'
    };
    config
        .database_url
        .push_str(&format!("{sep}options=-c%20jit%3Doff"));
}

/// An app where a plugin votes on item access, so a gather's page is read by
/// the access scan: with none it is one count and one page query (B507), as it
/// is here for an anonymous visitor who holds `access content` and to whom
/// nothing opens a draft (B636a). A test of the scan reads as someone else. The
/// fixture, the only plugin loaded, votes on types of its own. One app for the
/// binary.
pub async fn scanning_app() -> &'static TestApp {
    static APP: tokio::sync::OnceCell<TestApp> = tokio::sync::OnceCell::const_new();
    APP.get_or_init(|| {
        Box::pin(async {
            let dir = plugin_copy::copy_with_manifest("test_item_grant", str::to_string);
            let plugins = dir.clone();
            let app = boot_with_plugins_enabled(&["test_item_grant"], move |config| {
                config.plugins_dirs = vec![plugins];
                without_jit(config);
            })
            .await;
            std::fs::remove_dir_all(&dir).ok();
            assert!(
                app.state.tap_registry().has_tap("tap_item_access"),
                "build the plugins first: ./scripts/ci-build-plugins.sh"
            );
            app
        })
    })
    .await
}

/// The principal of background work as a running site loads it: the `system`
/// account holding the `system` role's grants.
pub async fn system_context(pool: &PgPool) -> trovato_kernel::tap::UserContext {
    trovato_kernel::services::system_account::context(pool)
        .await
        .expect("load the system account")
}

/// The network's `deleted user` account: the author of content kept from a
/// deleted account.
pub async fn deleted_user_id(pool: &PgPool) -> Uuid {
    let mut conn = pool.acquire().await.expect("a connection");
    trovato_kernel::models::user::User::service_account_id(
        &mut conn,
        trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
        trovato_kernel::models::user::ServiceKind::Deleted,
    )
    .await
    .expect("the deleted user account")
}

/// Make the item type `name`, which a test wrote on the main site, one the
/// kernel ships: every site reads it, where one the main site writes is a
/// template that no other site reads.
///
/// # Panics
///
/// When the statement fails.
pub async fn ship_type(pool: &sqlx::PgPool, name: &str) {
    sqlx::query("UPDATE item_type SET template = FALSE WHERE type = $1")
        .bind(name)
        .execute(pool)
        .await
        .expect("ship an item type");
}

/// Delete the type `name` a test made, whichever kind of row it is, with its
/// grants: [`ItemType::delete`](trovato_kernel::models::ItemType::delete)
/// deletes what the main site wrote and refuses what the code ships, which a
/// test's type counts as after `replace`, an upsert or [`ship_type`]. Whether
/// there was one.
///
/// # Errors
///
/// When the type has items, or a statement fails.
pub async fn remove_type(pool: &sqlx::PgPool, name: &str) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    // The locks of `ItemType::delete`, in its order.
    for sql in [
        "SELECT pg_advisory_xact_lock_shared(96, 1)",
        "SELECT 1 FROM item_type WHERE type = $1 FOR UPDATE",
    ] {
        let query = sqlx::query(sql);
        let query = if sql.contains("$1") {
            query.bind(name)
        } else {
            query
        };
        query.execute(&mut *tx).await?;
    }
    let mut gone = 0;
    for sql in [
        "DELETE FROM site_item_type WHERE type = $1 \
         AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'",
        "DELETE FROM item_type WHERE type = $1",
    ] {
        gone += sqlx::query(sql)
            .bind(name)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    trovato_kernel::models::Role::revoke_type_permissions(&mut *tx, name, None).await?;
    tx.commit().await?;
    Ok(gone > 0)
}

/// Take back, when the current test ends, the search vector jobs that wait for the
/// type `name`. Each change of a search weight queues one and no request does it:
/// left behind, the next cron run of any later test queues every item of the type
/// for the static index again, under a reason of its own.
pub fn forget_vector_jobs_on_exit(pool: &sqlx::PgPool, name: &str) {
    use trovato_kernel::services::catalogue_split::{VECTORS_PLUGIN, VECTORS_QUEUE};
    let (pool, name) = (pool.clone(), name.to_string());
    defer_cleanup(move || async move {
        let _ = sqlx::query(
            "DELETE FROM plugin_queue WHERE plugin_name = $1 AND queue_name = $2 \
             AND status = 'ready' AND payload->>'type' = $3",
        )
        .bind(VECTORS_PLUGIN)
        .bind(VECTORS_QUEUE)
        .bind(&name)
        .execute(&pool)
        .await;
    });
}

/// Delete the main site's type `machine_name`: its own, and the shared row a test
/// made for it.
async fn delete_main_sites_type(pool: &sqlx::PgPool, machine_name: &str) {
    for sql in [
        "DELETE FROM site_item_type WHERE type = $1 \
         AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'",
        "DELETE FROM item_type WHERE type = $1",
    ] {
        let _ = sqlx::query(sql).bind(machine_name).execute(pool).await;
    }
}

#[cfg(test)]
mod pagefind_dir_tests {
    /// A process id that is handed out a second time never finds the first
    /// process's index.
    #[test]
    fn an_index_directory_is_never_an_earlier_runs() {
        assert_ne!(super::new_pagefind_dir(), super::new_pagefind_dir());
    }
}
