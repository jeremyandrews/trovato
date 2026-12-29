#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Upgrades with no downtime (`docs/design/upgrades-and-probes.md`).
//!
//! Every test here drives the real `trovato` binary as a child process, against
//! a scratch database of its own, because what is under test is process
//! behaviour: two migrators racing, a server that waits for its schema instead
//! of exiting, an old binary on a newer schema, and what a pod does between
//! SIGTERM and exit.
//!
//! CI places it on a shard by its measured time (`.config/ci-test-weights.txt`,
//! `scripts/ci-test-shard.sh`), and it is on the slow-test allowlist
//! (`.config/slow-tests.txt`): its waits are the behaviour under test.
//!
//! `previous_release_serves_on_this_schema` is the CI `rollback` job's driver
//! and skips itself unless `TROVATO_PREVIOUS_BIN` names the previous binary.
//!
//! Requires Postgres and Redis; runs in CI.

use std::net::TcpListener as StdListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;
use sqlx::{Connection, PgConnection, PgPool};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use trovato_test_utils::ScratchDb;
use trovato_test_utils::ports::ReservedPort;

/// The binary this branch builds.
fn this_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_trovato"))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// How many kernel migrations this binary embeds.
fn kernel_migration_count() -> i64 {
    std::fs::read_dir(repo_root().join("crates/kernel/migrations"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "sql")
        })
        .count() as i64
}

/// The port a `trovato serve` child bound, read from what it logged.
///
/// The child is started with `PORT=0`, so the operating system picks a free
/// port at the child's own bind and nothing can take it in between: a port
/// picked by the test and released for the child to bind could be taken by
/// another process first (two copies of this target at once), and the child
/// then failed with "Address already in use". Both lines a server logs when it
/// starts answering (the schema check of a `MIGRATE_ON_START=false` server
/// and "Server listening") carry `bound=<address>`. `None` until one is
/// logged; the reader of its output calls this on each line as it arrives and
/// keeps the first port. A port that must stay down is a [`ReservedPort`].
fn bound_port(line: &str) -> Option<u16> {
    // Cheap before the copy; the colour codes split "bound" from its "=".
    if !line.contains("bound") {
        return None;
    }
    let line = strip_ansi(line);
    let at = line.find("bound=")? + "bound=".len();
    let addr = line[at..].split_whitespace().next()?;
    addr.parse::<std::net::SocketAddr>().ok().map(|a| a.port())
}

/// `line` without its terminal colour codes (`ESC [ ... m`).
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// A directory under the system temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("trovato-{label}-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A command for `bin` with a clean environment: only what is set here, so the
/// developer's `.env` and the suite's shared `DATABASE_URL` cannot leak in.
fn command(bin: &Path, database_url: &str, work: &TempDir) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .current_dir(&work.0)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", database_url)
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        // `trovato=info` for the line that names the port a `PORT=0` server
        // bound (`bound_port`); everything else at `warn`.
        .env("RUST_LOG", "warn,trovato=info")
        .env("TEMPLATES_DIR", repo_root().join("templates"))
        .env("STATIC_DIR", repo_root().join("static"))
        .env("UPLOADS_DIR", work.0.join("uploads"))
        .env("THEMES_DIR", work.0.join("themes"))
        // No plugins by default: these tests are about the kernel's process
        // behaviour, and compiling plugin modules would only slow them down.
        .env("PLUGINS_DIR", work.0.join("plugins"))
        .env("COOKIE_SECURE", "never")
        .kill_on_drop(true);
    cmd
}

/// A running `trovato serve`.
struct Server {
    child: Child,
    /// Everything the server has logged so far (its stdout).
    log: std::sync::Arc<parking_lot::Mutex<String>>,
    /// The port it bound, once it has logged it.
    port: std::sync::Arc<std::sync::OnceLock<u16>>,
    _work: TempDir,
}

impl Server {
    async fn start(bin: &Path, database_url: &str, env: &[(&str, &str)]) -> Self {
        let work = TempDir::new("serve");
        let mut cmd = command(bin, database_url, &work);
        cmd.arg("serve")
            .env("PORT", "0")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn trovato serve");
        let log = std::sync::Arc::new(parking_lot::Mutex::new(String::new()));
        let stdout = child.stdout.take().unwrap();
        let sink = log.clone();
        let port = std::sync::Arc::new(std::sync::OnceLock::new());
        let bound = port.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if bound.get().is_none()
                    && let Some(p) = bound_port(&line)
                {
                    let _ = bound.set(p);
                }
                let mut log = sink.lock();
                log.push_str(&line);
                log.push('\n');
            }
        });
        Self {
            child,
            log,
            port,
            _work: work,
        }
    }

    /// The server's base URL, on the port it bound.
    ///
    /// # Panics
    ///
    /// Before the server has logged its port: call it once a probe answered.
    fn base(&self) -> String {
        let port = self
            .port
            .get()
            .expect("the server has logged the port it bound");
        format!("http://127.0.0.1:{port}")
    }

    fn logged(&self, needle: &str) -> bool {
        self.log.lock().contains(needle)
    }

    /// Wait until the server has logged `needle`, or panic after `within`.
    async fn wait_for_log(&self, needle: &str, within: Duration) {
        let deadline = Instant::now() + within;
        while !self.logged(needle) {
            assert!(
                Instant::now() < deadline,
                "no {needle:?} logged within {within:?}:\n{}",
                self.log.lock()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Status of `GET path`, or `None` when nothing answers.
    async fn status(&self, path: &str) -> Option<u16> {
        self.get(path, &[]).await.map(|(s, _)| s)
    }

    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> Option<(u16, String)> {
        // Nothing answers before the server has bound its port.
        let port = *self.port.get()?;
        let mut request = http().get(format!("http://127.0.0.1:{port}{path}"));
        for (k, v) in headers {
            request = request.header(*k, *v);
        }
        let response = request.send().await.ok()?;
        let status = response.status().as_u16();
        Some((status, response.text().await.unwrap_or_default()))
    }

    /// Wait until `path` answers `status`, or panic after `within`.
    async fn wait_for(&mut self, path: &str, status: u16, within: Duration) {
        let deadline = Instant::now() + within;
        loop {
            // Exit first: a port another process took over must not answer for
            // a server that has already died.
            if let Ok(Some(exit)) = self.child.try_wait() {
                panic!("trovato serve exited ({exit}) before {path} answered {status}");
            }
            if self.status(path).await == Some(status) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{path} did not answer {status} within {within:?} (last: {:?})",
                self.status(path).await
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn sigterm(&self) {
        self.signal("-TERM");
    }

    fn signal(&self, signal: &str) {
        let pid = self.child.id().expect("server still running");
        let ok = std::process::Command::new("kill")
            .args([signal, &pid.to_string()])
            .status()
            .unwrap()
            .success();
        assert!(ok, "kill {signal} {pid}");
    }

    /// Wait for the process to exit, or panic after `within`.
    async fn exit_within(&mut self, within: Duration) -> std::process::ExitStatus {
        tokio::time::timeout(within, self.child.wait())
            .await
            .unwrap_or_else(|_| panic!("trovato serve still running after {within:?}"))
            .unwrap()
    }

    async fn stop(mut self) {
        self.sigterm();
        let _ = tokio::time::timeout(Duration::from_secs(60), self.child.wait()).await;
    }
}

fn http() -> reqwest::Client {
    trovato_kernel::tls::install_crypto_provider();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

/// Run `trovato migrate <args>` to completion: (success, stdout, stderr).
async fn migrate(
    bin: &Path,
    database_url: &str,
    args: &[&str],
    plugins: Option<&Path>,
) -> (bool, String, String) {
    let work = TempDir::new("migrate");
    let mut cmd = command(bin, database_url, &work);
    cmd.arg("migrate").args(args);
    if let Some(dir) = plugins {
        cmd.env("PLUGINS_DIR", dir);
    }
    let out = cmd.output().await.expect("run trovato migrate");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() {
        eprintln!(
            "trovato migrate {args:?} failed ({}):\n{stdout}\n{stderr}",
            out.status
        );
    }
    (out.status.success(), stdout, stderr)
}

/// Advisory locks in `database_url`'s database, seen from a connection of
/// the test's own: (held, waited for). A migrator waits by polling
/// `pg_try_advisory_lock`, so a waiter is a backend whose last statement was
/// that try and which holds no advisory lock (or one blocked on a lock).
async fn advisory_locks(database_url: &str) -> (i64, i64) {
    let mut conn = PgConnection::connect(database_url).await.unwrap();
    trovato_test_utils::login_role::act_as_login_role(&mut conn)
        .await
        .unwrap();
    let row: (i64, i64) = sqlx::query_as(
        "WITH here AS (SELECT oid FROM pg_database WHERE datname = current_database()), \
              holders AS (SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted \
                          AND database = (SELECT oid FROM here)) \
         SELECT (SELECT count(*) FROM holders), \
                (SELECT count(*) FROM pg_stat_activity a \
                  WHERE a.datname = current_database() AND a.pid <> pg_backend_pid() \
                    AND a.query = 'SELECT pg_try_advisory_lock($1)' \
                    AND a.pid NOT IN (SELECT pid FROM holders)) \
              + (SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                  AND database = (SELECT oid FROM here))",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    let _ = conn.close().await;
    row
}

/// Poll `advisory_locks` until `want` holds, or panic after `within`.
async fn wait_for_locks(database_url: &str, want: impl Fn((i64, i64)) -> bool, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        let seen = advisory_locks(database_url).await;
        if want(seen) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "advisory locks (held, waiting): {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn applied_versions(pool: &PgPool) -> Option<i64> {
    let exists: Option<String> = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations')::text")
        .fetch_one(pool)
        .await
        .unwrap();
    exists?;
    Some(
        sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
            .fetch_one(pool)
            .await
            .unwrap(),
    )
}

/// The full kernel schema, migrated through the library, so a test about the
/// server does not depend on `trovato migrate`.
async fn migrated(db: &ScratchDb) {
    use trovato_kernel::release::{ROLLBACK_FLOORS, VERSION, record};
    trovato_kernel::db::run_migrations(db.pool())
        .await
        .expect("migrate the scratch database");
    let mut conn = db.pool().acquire().await.unwrap();
    record(&mut conn, VERSION, ROLLBACK_FLOORS).await.unwrap();
}

/// Record a kernel migration this binary does not know, as a newer release's
/// `trovato migrate` would.
async fn add_unknown_migration(pool: &PgPool, description: &str) {
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (29991231000001, $1, true, '\\x00'::bytea, 0)",
    )
    .bind(description)
    .execute(pool)
    .await
    .unwrap();
}

/// The numbers in `Applied <k> kernel and <p> plugin migration(s).`.
fn applied_counts(stdout: &str) -> (i64, i64) {
    let line = stdout
        .lines()
        .find(|l| l.starts_with("Applied "))
        .unwrap_or_else(|| panic!("no summary line in:\n{stdout}"));
    let words: Vec<&str> = line.split_whitespace().collect();
    (words[1].parse().unwrap(), words[4].parse().unwrap())
}

// =============================================================================
// trovato migrate
// =============================================================================

/// Two migrators started together, as two Jobs or a Job and a pod with
/// `MIGRATE_ON_START` left on would be: both succeed, and between them every
/// kernel and plugin migration is applied exactly once.
#[tokio::test(flavor = "multi_thread")]
async fn two_migrators_at_once_both_succeed_and_apply_each_migration_once() {
    let db = ScratchDb::create("bg10_race").await;
    let url = db.url();
    // A database default that would fail a blocking wait for the lock after a
    // second: the migrators poll, so it must not.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER DATABASE \"{}\" SET lock_timeout = '1s'",
        db.name()
    )))
    .execute(db.pool())
    .await
    .unwrap();
    let plugins = repo_root().join("plugins");

    // Hold the lock first, so both are certainly started and waiting on it
    // together rather than one finishing before the other begins.
    let holder = trovato_kernel::migrate::MigrationLock::acquire(db.pool())
        .await
        .unwrap();
    let bin = this_bin();
    let work_a = TempDir::new("race-a");
    let work_b = TempDir::new("race-b");
    let spawn = |work: &TempDir| {
        let mut cmd = command(&bin, &url, work);
        // A lock timeout shorter than the wait: it must apply to the
        // migrations only, never to the wait for the other migrator.
        cmd.args(["migrate", "--lock-timeout", "1"])
            .env("PLUGINS_DIR", &plugins)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.spawn().expect("spawn trovato migrate")
    };
    let mut child_a = spawn(&work_a);
    let mut child_b = spawn(&work_b);
    // Both are waiting on the lock this test holds ...
    wait_for_locks(
        &url,
        |(held, waiting)| held == 1 && waiting == 2,
        Duration::from_secs(60),
    )
    .await;
    // ... and keep waiting past their one-second lock timeout.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        child_a.try_wait().unwrap().is_none(),
        "a waits for the lock"
    );
    assert!(
        child_b.try_wait().unwrap().is_none(),
        "b waits for the lock"
    );
    assert_eq!(
        applied_versions(db.pool()).await,
        None,
        "nothing ran while the lock was held"
    );
    holder.release().await.unwrap();

    let finish = |child: Child| async move {
        let out = tokio::time::timeout(Duration::from_secs(300), child.wait_with_output())
            .await
            .expect("migrate finishes once the lock is free")
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        if !out.status.success() {
            eprintln!("{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
        }
        (out.status.success(), stdout)
    };
    let (a, b) = tokio::join!(finish(child_a), finish(child_b));
    assert!(a.0 && b.0, "both migrators must succeed");

    let (ka, pa) = applied_counts(&a.1);
    let (kb, pb) = applied_counts(&b.1);
    assert_eq!(
        ka + kb,
        kernel_migration_count(),
        "each kernel migration applied by exactly one of the two"
    );
    let plugin_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM plugin_migration")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(plugin_rows > 0, "the in-tree plugins have migrations");
    assert_eq!(pa + pb, plugin_rows, "each plugin migration applied once");
    assert!(
        (ka == 0 && pa == 0) || (kb == 0 && pb == 0),
        "the lock serializes the two runs: one finds nothing to do ({a:?} / {b:?})"
    );

    // Idempotent: a third run applies nothing and succeeds.
    let c = migrate(&this_bin(), &url, &[], Some(&plugins)).await;
    assert!(c.0);
    assert_eq!(applied_counts(&c.1), (0, 0));

    // And `--status` reports nothing pending.
    let status = migrate(&this_bin(), &url, &["--status"], Some(&plugins)).await;
    assert!(status.0);
    assert!(
        status.1.contains("Pending: 0"),
        "status after a full run:\n{}",
        status.1
    );
}

/// A migrator waiting for the lock holds no snapshot, so the holder's
/// `CREATE INDEX CONCURRENTLY` (which waits for every older snapshot) does
/// not deadlock against it.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_migrator_does_not_block_a_concurrent_index_build() {
    let db = ScratchDb::create("bg10_cic").await;
    let url = db.url();
    sqlx::query("CREATE TABLE bg10_cic (x INT)")
        .execute(db.pool())
        .await
        .unwrap();
    let mut holder = trovato_kernel::migrate::MigrationLock::connect(&url)
        .await
        .unwrap();
    let work = TempDir::new("cic");
    let waiter = command(&this_bin(), &url, &work)
        .arg("migrate")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_locks(
        &url,
        |(held, waiting)| held == 1 && waiting == 1,
        Duration::from_secs(60),
    )
    .await;

    tokio::time::timeout(
        Duration::from_secs(30),
        sqlx::query("CREATE INDEX CONCURRENTLY bg10_cic_x ON bg10_cic (x)").execute(holder.conn()),
    )
    .await
    .expect("the index build must not wait on the waiting migrator")
    .expect("the index build must not deadlock");
    holder.release().await.unwrap();

    let out = tokio::time::timeout(Duration::from_secs(300), waiter.wait_with_output())
        .await
        .expect("the waiter runs once the lock is free")
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The concurrent index recipe the rule accepts really runs: a
/// `-- no-transaction` file holding one `CREATE INDEX CONCURRENTLY`, applied by
/// `run_kernel` under a lock timeout shorter than an open transaction the
/// build must wait for (the run clears the timeout instead of letting it
/// cancel the build and leave an INVALID index).
#[tokio::test(flavor = "multi_thread")]
async fn a_no_transaction_concurrent_index_migration_applies() {
    use trovato_kernel::migration_rule::{Source, check};

    let db = ScratchDb::create("bg10_cic_migration").await;
    let url = db.url();
    let dir = TempDir::new("cic-migrations");
    let files = [
        ("1_create_thing.sql", "CREATE TABLE thing (x INT);\n"),
        (
            "2_index_thing.sql",
            "-- no-transaction\nCREATE INDEX CONCURRENTLY idx_thing_x ON thing (x);\n",
        ),
    ];
    for (name, sql) in files {
        assert_eq!(
            check(sql, env!("CARGO_PKG_VERSION"), Source::Kernel),
            Ok(()),
            "{name}"
        );
        std::fs::write(dir.0.join(name), sql).unwrap();
    }
    let migrator = sqlx::migrate::Migrator::new(dir.0.as_path()).await.unwrap();
    let mut lock = trovato_kernel::migrate::MigrationLock::connect(&url)
        .await
        .unwrap();
    lock.set_lock_timeout(Duration::from_secs(1)).await.unwrap();
    assert_eq!(
        trovato_kernel::migrate::run_kernel(&mut lock, &migrator)
            .await
            .unwrap(),
        2
    );
    let restored: String = sqlx::query_scalar("SHOW lock_timeout")
        .fetch_one(lock.conn())
        .await
        .unwrap();
    assert_eq!(restored, "1s", "the timeout is put back for what runs next");
    lock.release().await.unwrap();

    // A later build waits for an older open transaction for longer than the
    // lock timeout and still succeeds.
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 2")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("DROP INDEX idx_thing_x")
        .execute(db.pool())
        .await
        .unwrap();
    let mut old = PgConnection::connect(&url).await.unwrap();
    let mut snapshot = old.begin().await.unwrap();
    // Repeatable read keeps the snapshot for the whole transaction.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *snapshot)
        .await
        .unwrap();
    sqlx::query("SELECT count(*) FROM thing")
        .execute(&mut *snapshot)
        .await
        .unwrap();
    let run = tokio::spawn(async move {
        let mut lock = trovato_kernel::migrate::MigrationLock::connect(&url).await?;
        lock.set_lock_timeout(Duration::from_secs(1)).await?;
        let applied = trovato_kernel::migrate::run_kernel(&mut lock, &migrator).await?;
        lock.release().await?;
        anyhow::Ok(applied)
    });
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !run.is_finished(),
        "the build waits for the older transaction"
    );
    snapshot.commit().await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(30), run)
            .await
            .expect("the build finishes once the transaction ends")
            .unwrap()
            .unwrap(),
        1
    );
    let valid: bool = sqlx::query_scalar(
        "SELECT indisvalid FROM pg_index WHERE indexrelid = 'idx_thing_x'::regclass",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert!(valid, "the index is valid");
}

/// A concurrent index clears the lock timeout for its own file only: an
/// `ALTER` pending after it still gives up on a long read.
#[tokio::test(flavor = "multi_thread")]
async fn a_concurrent_index_leaves_the_lock_timeout_on_the_other_migrations() {
    let db = ScratchDb::create("b551_cic_beside_alter").await;
    let dir = TempDir::new("b551-cic-beside");
    let create = temp_migrator(
        &dir,
        &[(
            "1_tables.sql",
            "CREATE TABLE thing (x INT);\nCREATE TABLE other (x INT);\n",
        )],
    )
    .await;
    let mut lock = trovato_kernel::migrate::MigrationLock::connect(&db.url())
        .await
        .unwrap();
    trovato_kernel::migrate::run_kernel(&mut lock, &create)
        .await
        .unwrap();
    let mut reader = PgConnection::connect(&db.url()).await.unwrap();
    sqlx::query("BEGIN").execute(&mut reader).await.unwrap();
    sqlx::query("SELECT count(*) FROM thing")
        .execute(&mut reader)
        .await
        .unwrap();
    let both = temp_migrator(
        &dir,
        &[
            (
                "2_index.sql",
                "-- no-transaction\nCREATE INDEX CONCURRENTLY idx_other_x ON other (x);\n",
            ),
            ("3_alter.sql", "ALTER TABLE thing ADD COLUMN y INT;\n"),
        ],
    )
    .await;
    lock.set_policy(trovato_kernel::migrate::Policy {
        lock_timeout: Duration::from_secs(1),
        attempts: 1,
        backoff: Duration::from_millis(10),
    })
    .await
    .unwrap();
    let err = tokio::time::timeout(
        Duration::from_secs(30),
        trovato_kernel::migrate::run_kernel(&mut lock, &both),
    )
    .await
    .expect("the ALTER is bounded by the lock timeout")
    .expect_err("the ALTER times out behind the read");
    assert!(format!("{err:#}").contains("lock timeout"), "{err:#}");
    sqlx::query("COMMIT").execute(&mut reader).await.unwrap();
    drop(lock);
}

/// Write `files` to a directory and load them as a migrator.
async fn temp_migrator(dir: &TempDir, files: &[(&str, &str)]) -> sqlx::migrate::Migrator {
    for (name, sql) in files {
        std::fs::write(dir.0.join(name), sql).unwrap();
    }
    sqlx::migrate::Migrator::new(dir.0.as_path()).await.unwrap()
}

/// With a migration of its own pending, a binary still accepts an applied
/// migration it does not know (a hotfix of the previous line on a schema a
/// newer release migrated), unless that one is named incompatible.
#[tokio::test(flavor = "multi_thread")]
async fn a_pending_migration_runs_past_an_unknown_applied_one() {
    let db = ScratchDb::create("bg10_unknown_pending").await;
    let url = db.url();
    let dir = TempDir::new("unknown-pending");
    let first = temp_migrator(&dir, &[("1_a.sql", "CREATE TABLE a (x INT);\n")]).await;
    let mut lock = trovato_kernel::migrate::MigrationLock::connect(&url)
        .await
        .unwrap();
    trovato_kernel::migrate::run_kernel(&mut lock, &first)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (2, 'newer b', true, '\\x00'::bytea, 0)",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let later = temp_migrator(&dir, &[("3_c.sql", "CREATE TABLE c (x INT);\n")]).await;
    assert_eq!(
        trovato_kernel::migrate::run_kernel(&mut lock, &later)
            .await
            .unwrap(),
        1,
        "version 3 applies past the unknown version 2"
    );

    sqlx::query("UPDATE _sqlx_migrations SET description = 'incompatible b' WHERE version = 2")
        .execute(db.pool())
        .await
        .unwrap();
    let more = temp_migrator(&dir, &[("4_d.sql", "CREATE TABLE d (x INT);\n")]).await;
    let err = trovato_kernel::migrate::run_kernel(&mut lock, &more)
        .await
        .expect_err("an incompatible unknown migration is refused");
    assert!(
        format!("{err:#}").contains("marked incompatible"),
        "{err:#}"
    );
    let d: Option<String> = sqlx::query_scalar("SELECT to_regclass('d')::text")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(d, None, "nothing applied");
    lock.release().await.unwrap();
}

/// The lock timeout stops a migration's own DDL from queueing behind a long
/// transaction: the `ALTER TABLE` fails fast, rolls back, and is not recorded.
#[tokio::test(flavor = "multi_thread")]
async fn lock_timeout_stops_an_alter_stuck_behind_a_long_read() {
    let db = ScratchDb::create("bg10_alter_timeout").await;
    let url = db.url();
    let dir = TempDir::new("alter-timeout");
    let create = temp_migrator(&dir, &[("1_thing.sql", "CREATE TABLE thing (x INT);\n")]).await;
    let mut lock = trovato_kernel::migrate::MigrationLock::connect(&url)
        .await
        .unwrap();
    trovato_kernel::migrate::run_kernel(&mut lock, &create)
        .await
        .unwrap();

    // A long read holding the table.
    let mut reader = PgConnection::connect(&url).await.unwrap();
    let mut tx = reader.begin().await.unwrap();
    sqlx::query("SELECT count(*) FROM thing")
        .execute(&mut *tx)
        .await
        .unwrap();

    let alter = temp_migrator(
        &dir,
        &[("2_alter.sql", "ALTER TABLE thing ADD COLUMN y INT;\n")],
    )
    .await;
    lock.set_lock_timeout(Duration::from_secs(1)).await.unwrap();
    let started = Instant::now();
    let err = tokio::time::timeout(
        Duration::from_secs(20),
        trovato_kernel::migrate::run_kernel(&mut lock, &alter),
    )
    .await
    .expect("the ALTER must not wait for the reader")
    .expect_err("the ALTER fails on the lock timeout");
    assert!(format!("{err:#}").contains("lock timeout"), "{err:#}");
    assert!(started.elapsed() < Duration::from_secs(10));
    tx.rollback().await.unwrap();
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE version = 2")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(recorded, 0, "the failed migration is not recorded");
    let column: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns WHERE table_name = 'thing' AND column_name = 'y'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(column, 0, "the ALTER rolled back");
    drop(lock);
}

/// `--dry-run` and `--status` change nothing.
#[tokio::test(flavor = "multi_thread")]
async fn dry_run_and_status_change_nothing() {
    let db = ScratchDb::create("bg10_dry").await;
    let url = db.url();

    let dry = migrate(&this_bin(), &url, &["--dry-run"], None).await;
    assert!(dry.0);
    assert!(
        dry.1.contains(&format!(
            "Would apply {} migration(s)",
            kernel_migration_count()
        )),
        "dry run output:\n{}",
        dry.1
    );
    let status = migrate(&this_bin(), &url, &["--status"], None).await;
    assert!(status.0);
    assert!(
        status
            .1
            .contains(&format!("Pending: {}", kernel_migration_count())),
        "status output:\n{}",
        status.1
    );
    assert_eq!(applied_versions(db.pool()).await.unwrap_or(0), 0);
}

/// A run that fails part way through sqlx's own run still releases the lock,
/// both ours and sqlx's: no advisory lock is left in the database, and the
/// next migrator takes ours at once on a connection of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_migration_run_releases_the_lock() {
    let db = ScratchDb::create("bg10_lockfail").await;
    // The first kernel migration creates `users`; a table of that name makes
    // it fail inside the migrator, after the lock is taken.
    sqlx::query("CREATE TABLE users (x INT)")
        .execute(db.pool())
        .await
        .unwrap();
    let no_locks = |(held, waiting): (i64, i64)| held == 0 && waiting == 0;

    let err = trovato_kernel::db::run_migrations(db.pool())
        .await
        .expect_err("the first migration must fail");
    assert!(format!("{err:#}").contains("users"), "{err:#}");
    wait_for_locks(&db.url(), no_locks, Duration::from_secs(5)).await;

    let (ok, _, stderr) = migrate(&this_bin(), &db.url(), &[], None).await;
    assert!(!ok, "trovato migrate must fail too");
    assert!(stderr.contains("users"), "{stderr}");
    wait_for_locks(&db.url(), no_locks, Duration::from_secs(5)).await;

    let lock = tokio::time::timeout(
        Duration::from_secs(5),
        trovato_kernel::migrate::MigrationLock::connect(&db.url()),
    )
    .await
    .expect("the lock is free after a failed run")
    .unwrap();
    lock.release().await.unwrap();
}

/// `--lock-timeout` bounds how long a migration statement waits for a table
/// lock, on the connection the migrations run on: a long query holding the
/// table makes the run fail quickly and change nothing, while `0` waits.
#[tokio::test(flavor = "multi_thread")]
async fn lock_timeout_applies_to_the_migrations() {
    let db = ScratchDb::create("bg10_lock_timeout").await;
    let url = db.url();
    migrated(&db).await;
    let before = applied_versions(db.pool()).await;

    // A long transaction holding the table every kernel run reads first.
    let mut blocker = PgConnection::connect(&url).await.unwrap();
    let mut tx = blocker.begin().await.unwrap();
    sqlx::query("LOCK TABLE _sqlx_migrations IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await
        .unwrap();

    let started = Instant::now();
    let (ok, _, stderr) = tokio::time::timeout(
        Duration::from_secs(30),
        migrate(
            &this_bin(),
            &url,
            &["--lock-timeout", "1", "--lock-attempts", "1"],
            None,
        ),
    )
    .await
    .expect("--lock-timeout 1 must not wait for the blocker");
    assert!(!ok, "the run must fail on the lock timeout");
    assert!(stderr.contains("lock timeout"), "{stderr}");
    assert!(started.elapsed() < Duration::from_secs(15));

    // `0` waits for the blocker instead, then succeeds, even where the
    // database's own default would give up after a second.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER DATABASE \"{}\" SET lock_timeout = '1s'",
        db.name()
    )))
    .execute(db.pool())
    .await
    .unwrap();
    let work = TempDir::new("lock-timeout-0");
    let mut waiting = command(&this_bin(), &url, &work)
        .args(["migrate", "--lock-timeout", "0", "--lock-attempts", "1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Stuck on the table lock, not merely slow to start ...
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut watch = trovato_test_utils::login_role::activity_watcher(db.pool()).await;
    loop {
        let blocked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&mut watch)
        .await
        .unwrap();
        if blocked > 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the migrator never reached the table lock"
        );
        assert!(waiting.try_wait().unwrap().is_none(), "the migrator exited");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // ... and still there well past the database default of one second.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        waiting.try_wait().unwrap().is_none(),
        "--lock-timeout 0 waits"
    );
    tx.rollback().await.unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(60), waiting.wait())
        .await
        .expect("finishes once the blocker is gone")
        .unwrap();
    assert!(exit.success());
    assert_eq!(applied_versions(db.pool()).await, before);
}

/// `--status` and `--dry-run` take no lock, so they never wait for, or block,
/// a migration in progress.
#[tokio::test(flavor = "multi_thread")]
async fn status_and_dry_run_take_no_lock() {
    let db = ScratchDb::create("bg10_status_nolock").await;
    let url = db.url();
    let holder = trovato_kernel::migrate::MigrationLock::acquire(db.pool())
        .await
        .unwrap();
    for args in [["--status"], ["--dry-run"]] {
        let (ok, _, _) = tokio::time::timeout(
            Duration::from_secs(10),
            migrate(&this_bin(), &url, &args, None),
        )
        .await
        .unwrap_or_else(|_| panic!("{args:?} waited for the migration lock"));
        assert!(ok, "{args:?}");
    }
    assert_eq!(advisory_locks(&url).await, (1, 0), "only the test's lock");
    holder.release().await.unwrap();
}

/// `trovato migrate` needs Postgres only: it runs with Redis unreachable.
#[tokio::test(flavor = "multi_thread")]
async fn migrate_needs_no_redis() {
    let db = ScratchDb::create("bg10_no_redis").await;
    let work = TempDir::new("no-redis");
    // Held until the test ends, so nothing can start listening there.
    let no_redis = ReservedPort::new();
    let out = command(&this_bin(), &db.url(), &work)
        .arg("migrate")
        .env(
            "REDIS_URL",
            format!("redis://127.0.0.1:{}", no_redis.port()),
        )
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        applied_versions(db.pool()).await,
        Some(kernel_migration_count())
    );
}

/// The plugins `trovato migrate` runs are the ones `serve` would load: those
/// enabled in `plugin_status`, plus unrecorded ones it would auto-enable, not
/// those in `DISABLED_PLUGINS` or recorded as disabled. It records no status.
#[tokio::test(flavor = "multi_thread")]
async fn migrate_runs_only_the_plugins_serve_would_load() {
    let db = ScratchDb::create("bg10_which_plugins").await;
    let url = db.url();
    migrated(&db).await;
    let plugins = repo_root().join("plugins");
    let discovered = trovato_kernel::plugin::PluginRuntime::discover_plugins_in(&plugins).await;
    // Two auto-enabled plugins with migrations that nothing depends on, so
    // leaving them out leaves every other plugin's dependencies whole.
    let mut leaves: Vec<&String> = discovered
        .iter()
        .filter(|(name, (info, _))| {
            info.default_enabled
                && !info.migrations.files.is_empty()
                && !discovered
                    .values()
                    .any(|(other, _)| other.dependencies.contains(name))
        })
        .map(|(name, _)| name)
        .collect();
    leaves.sort();
    assert!(
        leaves.len() >= 2,
        "two leaf plugins with migrations: {leaves:?}"
    );
    let (by_env, by_status) = (leaves[0].as_str(), leaves[1].as_str());
    sqlx::query(
        "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
         VALUES ($1, 0, '1.0.0', 0, 0)",
    )
    .bind(by_status)
    .execute(db.pool())
    .await
    .unwrap();

    let work = TempDir::new("which-plugins");
    let out = command(&this_bin(), &url, &work)
        .arg("migrate")
        .env("PLUGINS_DIR", &plugins)
        .env("DISABLED_PLUGINS", by_env)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let rows_for = |name: &str| {
        let name = name.to_string();
        let pool = db.pool().clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM plugin_migration WHERE plugin = $1")
                .bind(name)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(rows_for(by_env).await, 0, "{by_env} is in DISABLED_PLUGINS");
    assert_eq!(
        rows_for(by_status).await,
        0,
        "{by_status} is recorded disabled"
    );
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM plugin_migration")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(total > 0, "the other plugins were migrated");
    let statuses: i64 = sqlx::query_scalar("SELECT count(*) FROM plugin_status")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(statuses, 1, "trovato migrate records no plugin status");
}

/// The server's own boot path (`db::run_migrations`, which `serve` runs with
/// `MIGRATE_ON_START` on) takes the same lock, so it waits for a running
/// `trovato migrate` instead of racing it.
#[tokio::test(flavor = "multi_thread")]
async fn the_boot_path_waits_for_the_migration_lock() {
    let db = ScratchDb::create("bg10_boot_lock").await;
    let holder = trovato_kernel::migrate::MigrationLock::acquire(db.pool())
        .await
        .unwrap();
    let pool = db.pool().clone();
    let boot = tokio::spawn(async move { trovato_kernel::db::run_migrations(&pool).await });
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!boot.is_finished(), "the boot path must wait for the lock");
    assert_eq!(applied_versions(db.pool()).await, None);
    holder.release().await.unwrap();
    tokio::time::timeout(Duration::from_secs(120), boot)
        .await
        .expect("finishes once the lock is free")
        .unwrap()
        .unwrap();
    assert_eq!(
        applied_versions(db.pool()).await,
        Some(kernel_migration_count())
    );
}

/// A dirty (failed) or edited applied migration is a problem this binary
/// cannot fix: `trovato migrate` refuses, `--status` names it, and a
/// `MIGRATE_ON_START=false` server stays not ready instead of serving on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_dirty_or_edited_migration_is_refused_and_keeps_serve_not_ready() {
    for (label, damage, problem) in [
        ("dirty", "SET success = false", "marked failed"),
        (
            "edited",
            "SET checksum = '\\x00'::bytea",
            "edited after it was applied",
        ),
    ] {
        let db = ScratchDb::create(&format!("bg10_{label}")).await;
        let url = db.url();
        migrated(&db).await;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE _sqlx_migrations {damage} \
             WHERE version = (SELECT max(version) FROM _sqlx_migrations)"
        )))
        .execute(db.pool())
        .await
        .unwrap();

        let (ok, _, stderr) = migrate(&this_bin(), &url, &[], None).await;
        assert!(!ok, "{label}: trovato migrate must refuse");
        assert!(stderr.contains(problem), "{label}: {stderr}");
        let (ok, status, _) = migrate(&this_bin(), &url, &["--status"], None).await;
        assert!(ok, "{label}: --status reads the state whatever it says");
        assert!(
            status.contains("Problem: ") && status.contains(problem),
            "{label}: {status}"
        );

        let mut server = Server::start(
            &this_bin(),
            &url,
            &[("MIGRATE_ON_START", "false"), ("RUST_LOG", "info")],
        )
        .await;
        server
            .wait_for("/health/live", 200, Duration::from_secs(60))
            .await;
        server.wait_for_log(problem, Duration::from_secs(30)).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(server.status("/health/ready").await, Some(503), "{label}");
        assert!(!server.logged("Server listening"), "{label}: served anyway");
        server.stop().await;
    }
}

/// A refused run changes nothing, the kernel half included: a plugin problem
/// is found before any kernel migration is applied.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_refusal_applies_no_kernel_migration() {
    let db = ScratchDb::create("bg10_refusal_first").await;
    let plugins = repo_root().join("plugins");
    let discovered = trovato_kernel::plugin::PluginRuntime::discover_plugins_in(&plugins).await;
    let mut eligible: Vec<&String> = discovered
        .iter()
        .filter(|(_, (info, _))| info.default_enabled && !info.migrations.files.is_empty())
        .map(|(name, _)| name)
        .collect();
    eligible.sort();
    let plugin = eligible
        .first()
        .expect("an auto-enabled plugin with migrations");
    // What a newer release would have left: the table, and one of its rows.
    sqlx::raw_sql(sqlx::AssertSqlSafe(
        std::fs::read_to_string(
            repo_root().join("crates/kernel/migrations/20260219000002_create_plugin_migration.sql"),
        )
        .unwrap(),
    ))
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO plugin_migration (plugin, migration, applied_at) \
         VALUES ($1, 'migrations/999_incompatible_drop_legacy.sql', 0)",
    )
    .bind(plugin.as_str())
    .execute(db.pool())
    .await
    .unwrap();

    let (ok, _, stderr) = migrate(&this_bin(), &db.url(), &[], Some(&plugins)).await;
    assert!(!ok, "must refuse");
    assert!(stderr.contains("marked incompatible"), "{stderr}");
    assert_eq!(
        applied_versions(db.pool()).await,
        None,
        "no kernel migration ran"
    );
}

/// A newer plugin migration named incompatible stops `trovato migrate`, shows
/// as a problem in `--status`, and stops `plugin migrate <name>` too.
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_incompatible_plugin_migration_is_refused_everywhere() {
    let db = ScratchDb::create("bg10_plugin_incompat_cli").await;
    let url = db.url();
    let plugins = repo_root().join("plugins");
    let (ok, _, _) = migrate(&this_bin(), &url, &[], Some(&plugins)).await;
    assert!(ok, "the first full migration");
    let plugin: String =
        sqlx::query_scalar("SELECT plugin FROM plugin_migration ORDER BY plugin LIMIT 1")
            .fetch_one(db.pool())
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO plugin_migration (plugin, migration, applied_at) \
         VALUES ($1, 'migrations/999_incompatible_drop_legacy.sql', 0)",
    )
    .bind(&plugin)
    .execute(db.pool())
    .await
    .unwrap();

    let (ok, _, stderr) = migrate(&this_bin(), &url, &[], Some(&plugins)).await;
    assert!(!ok, "trovato migrate must refuse");
    assert!(stderr.contains("marked incompatible"), "{stderr}");

    let (ok, status, _) = migrate(&this_bin(), &url, &["--status"], Some(&plugins)).await;
    assert!(ok, "--status reads the state whatever it says");
    assert!(
        status.contains(&format!("Problem: plugin {plugin}:")),
        "{status}"
    );

    let work = TempDir::new("plugin-migrate");
    let out = command(&this_bin(), &url, &work)
        .args(["plugin", "migrate", &plugin])
        .env("PLUGINS_DIR", &plugins)
        .output()
        .await
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "plugin migrate {plugin} must refuse");
    assert!(stderr.contains("marked incompatible"), "{stderr}");
}

/// Every path that applies one plugin's migrations (`plugin install <name>`,
/// `plugin migrate <name>`) refuses a newer migration of that plugin named
/// incompatible, as `trovato migrate` does, and applies nothing.
#[tokio::test(flavor = "multi_thread")]
async fn single_plugin_migration_refuses_a_newer_incompatible_migration() {
    let db = ScratchDb::create("bg10_plugin_incompat").await;
    migrated(&db).await;
    let discovered =
        trovato_kernel::plugin::PluginRuntime::discover_plugins_in(&repo_root().join("plugins"))
            .await;
    let (name, (info, dir)) = discovered
        .iter()
        .find(|(_, (info, _))| !info.migrations.files.is_empty())
        .expect("an in-tree plugin with migrations");
    sqlx::query(
        "INSERT INTO plugin_migration (plugin, migration, applied_at) \
         VALUES ($1, '999_incompatible_drop_legacy.sql', 0)",
    )
    .bind(name)
    .execute(db.pool())
    .await
    .unwrap();

    let err = trovato_kernel::plugin::migration::run_plugin_migrations(db.pool(), name, info, dir)
        .await
        .expect_err("an incompatible newer plugin migration must be refused");
    assert!(format!("{err:#}").contains("incompatible"), "{err:#}");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM plugin_migration WHERE plugin = $1")
        .bind(name)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(rows, 1, "nothing applied for {name}");
}

// =============================================================================
// MIGRATE_ON_START=false
// =============================================================================

/// The other subcommands do not migrate either with `MIGRATE_ON_START=false`:
/// on a schema that is behind they refuse, say why, and change nothing.
#[tokio::test(flavor = "multi_thread")]
async fn cli_commands_refuse_a_schema_that_is_behind() {
    let db = ScratchDb::create("bg10_cli_off").await;
    let work = TempDir::new("cli-off");
    let out = command(&this_bin(), &db.url(), &work)
        .args(["user", "roles", "nobody"])
        .env("MIGRATE_ON_START", "false")
        .output()
        .await
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "must refuse: {stderr}");
    assert!(
        stderr.contains("run `trovato migrate` first"),
        "says why: {stderr}"
    );
    assert_eq!(applied_versions(db.pool()).await, None, "schema untouched");
}

/// With `MIGRATE_ON_START=false`, a server on a schema that is behind waits:
/// alive, not ready, schema untouched. It does not exit (no crash loop), and it
/// becomes ready by itself once `trovato migrate` has run.
#[tokio::test(flavor = "multi_thread")]
async fn serve_waits_for_pending_migrations_without_changing_the_schema() {
    let db = ScratchDb::create("bg10_wait").await;
    let url = db.url();

    let mut server = Server::start(&this_bin(), &url, &[("MIGRATE_ON_START", "false")]).await;
    server
        .wait_for("/health/live", 200, Duration::from_secs(60))
        .await;
    assert_eq!(server.status("/health/ready").await, Some(503));
    assert_eq!(server.status("/health").await, Some(503));

    // Long enough for several of the waiting server's checks.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        server.child.try_wait().unwrap().is_none(),
        "serve must wait, not exit"
    );
    assert_eq!(server.status("/health/live").await, Some(200));
    assert_eq!(server.status("/health/ready").await, Some(503));
    assert_eq!(
        applied_versions(db.pool()).await.unwrap_or(0),
        0,
        "serve with MIGRATE_ON_START=false must not migrate"
    );
    let tables: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname = 'public'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(
        tables, 0,
        "serve with MIGRATE_ON_START=false created tables"
    );

    // The migration Job runs; the waiting pod becomes ready on its own, and
    // liveness never drops while it hands its socket to the real server.
    assert!(migrate(&this_bin(), &url, &[], None).await.0);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert_eq!(
            server.status("/health/live").await,
            Some(200),
            "liveness during the hand-over"
        );
        if server.status("/health/ready").await == Some(200) {
            break;
        }
        assert!(Instant::now() < deadline, "not ready within 60s of migrate");
        assert!(server.child.try_wait().unwrap().is_none(), "serve exited");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(server.status("/health/live").await, Some(200));
    assert_eq!(server.status("/health").await, Some(200));
    server.stop().await;
}

/// Pending plugin migrations keep a `MIGRATE_ON_START=false` server not
/// ready, as kernel ones do, and it applies none of them itself.
#[tokio::test(flavor = "multi_thread")]
async fn serve_waits_for_pending_plugin_migrations() {
    let db = ScratchDb::create("bg10_wait_plugins").await;
    let url = db.url();
    migrated(&db).await;
    let plugins = repo_root().join("plugins");
    let plugins_dir = plugins.to_str().unwrap();

    let (ok, status, _) = migrate(&this_bin(), &url, &["--status"], Some(&plugins)).await;
    assert!(ok);
    assert!(
        !status.contains("Pending: 0"),
        "the in-tree plugins have pending migrations:\n{status}"
    );

    let mut server = Server::start(
        &this_bin(),
        &url,
        &[
            ("MIGRATE_ON_START", "false"),
            ("PLUGINS_DIR", plugins_dir),
            ("RUST_LOG", "info"),
        ],
    )
    .await;
    server
        .wait_for("/health/live", 200, Duration::from_secs(60))
        .await;
    // Not ready because of the plugin migrations, not because it is still
    // building: it says so, and never gets as far as the real server.
    server
        .wait_for_log("migration(s) pending", Duration::from_secs(30))
        .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(server.status("/health/ready").await, Some(503));
    assert!(
        !server.logged("Server listening"),
        "built the application with plugin migrations pending"
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM plugin_migration")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0, "serve applied plugin migrations");

    assert!(migrate(&this_bin(), &url, &[], Some(&plugins)).await.0);
    server
        .wait_for("/health/ready", 200, Duration::from_secs(180))
        .await;
    server.stop().await;
}

/// SIGTERM while waiting for the schema is a clean exit, not the default
/// action of a signal nobody handles.
#[tokio::test(flavor = "multi_thread")]
async fn sigterm_while_waiting_for_the_schema_exits_cleanly() {
    let db = ScratchDb::create("bg10_wait_sigterm").await;
    let mut server = Server::start(&this_bin(), &db.url(), &[("MIGRATE_ON_START", "false")]).await;
    server
        .wait_for("/health/live", 200, Duration::from_secs(60))
        .await;
    server.sigterm();
    let exit = server.exit_within(Duration::from_secs(10)).await;
    assert!(exit.success(), "exit after SIGTERM while waiting: {exit}");
}

/// A database that cannot be reached yet does not make a
/// `MIGRATE_ON_START=false` server exit: it waits, alive and not ready.
#[tokio::test(flavor = "multi_thread")]
async fn serve_waits_while_postgres_is_unreachable() {
    // Held until the test ends, so nothing can start listening there.
    let no_postgres = ReservedPort::new();
    let nowhere = format!(
        "postgres://trovato:trovato@127.0.0.1:{}/nowhere",
        no_postgres.port()
    );
    let mut server = Server::start(&this_bin(), &nowhere, &[("MIGRATE_ON_START", "false")]).await;
    server
        .wait_for("/health/live", 200, Duration::from_secs(60))
        .await;
    assert_eq!(server.status("/health/ready").await, Some(503));
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(
        server.child.try_wait().unwrap().is_none(),
        "serve must wait for Postgres, not exit"
    );
    assert_eq!(server.status("/health/live").await, Some(200));
    assert_eq!(server.status("/health/ready").await, Some(503));
    server.stop().await;
}

// =============================================================================
// The previous binary on a newer schema
// =============================================================================

/// A binary built without the newest migration starts and serves on a schema
/// that has it, both with `MIGRATE_ON_START` on (a single server rolled back)
/// and off (the previous image redeployed on Kubernetes).
#[tokio::test(flavor = "multi_thread")]
async fn binary_without_newest_migration_serves_on_newer_schema() {
    let db = ScratchDb::create("bg10_newer").await;
    let url = db.url();
    migrated(&db).await;
    add_unknown_migration(db.pool(), "add item summary column").await;
    add_release(db.pool(), "999.0.0", false).await;

    for mode in ["true", "false"] {
        let mut server = Server::start(&this_bin(), &url, &[("MIGRATE_ON_START", mode)]).await;
        server
            .wait_for("/health/ready", 200, Duration::from_secs(60))
            .await;
        // The site itself answers (the installer, on this fresh database).
        assert!(server.status("/").await.is_some_and(|s| s < 500));
        server.stop().await;
    }

    let still_there: i64 =
        sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE version = 29991231000001")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(still_there, 1, "the newer migration's record is untouched");
}

/// A newer migration whose name marks it incompatible keeps an older binary
/// not ready: a rollback across it fails loudly instead of serving on a schema
/// the old code cannot use.
#[tokio::test(flavor = "multi_thread")]
async fn binary_refuses_a_newer_incompatible_migration() {
    let db = ScratchDb::create("bg10_incompat").await;
    let url = db.url();
    migrated(&db).await;
    add_unknown_migration(db.pool(), "incompatible drop item legacy").await;

    // With `MIGRATE_ON_START` on, as on a single server, it refuses to start,
    // and says why.
    let work = TempDir::new("incompat-serve");
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        command(&this_bin(), &url, &work)
            .arg("serve")
            .env("PORT", "0")
            .env("MIGRATE_ON_START", "true")
            .output(),
    )
    .await
    .expect("serve must exit on a newer incompatible migration")
    .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "serve exit: {}", out.status);
    assert!(stderr.contains("marked incompatible"), "{stderr}");

    // `trovato migrate` refuses it too, with a nonzero exit.
    let (ok, _, stderr) = migrate(&this_bin(), &url, &[], None).await;
    assert!(!ok);
    assert!(stderr.contains("marked incompatible"), "{stderr}");

    // With it off, the server stays not ready, and says why ...
    let mut server = Server::start(
        &this_bin(),
        &url,
        &[("MIGRATE_ON_START", "false"), ("RUST_LOG", "info")],
    )
    .await;
    server
        .wait_for("/health/live", 200, Duration::from_secs(60))
        .await;
    server
        .wait_for_log("marked incompatible", Duration::from_secs(30))
        .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(server.status("/health/ready").await, Some(503));
    assert!(!server.logged("Server listening"));

    // ... and the incompatible record is what holds it: without it, the
    // same server becomes ready by itself.
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 29991231000001")
        .execute(db.pool())
        .await
        .unwrap();
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;
    server.stop().await;
}

// =============================================================================
// The upgrade rule and the rollback floor
// =============================================================================

/// Record a completed run of `version`, as its own `trovato migrate` would.
async fn add_release(pool: &PgPool, version: &str, rollback_floor: bool) {
    sqlx::query(
        "INSERT INTO trovato_release (version, applied_at, rollback_floor) VALUES ($1, 0, $2)",
    )
    .bind(version)
    .bind(rollback_floor)
    .execute(pool)
    .await
    .unwrap();
}

async fn recorded_releases(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT version FROM trovato_release ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// What a first run of this release records: the floors before it, then itself.
fn first_run_records() -> Vec<String> {
    use trovato_kernel::release::{ROLLBACK_FLOORS, VERSION};
    let floors = ROLLBACK_FLOORS.iter().filter(|floor| **floor != VERSION);
    floors.chain([&VERSION]).map(|r| r.to_string()).collect()
}

/// `trovato serve` with `MIGRATE_ON_START` on, which must exit by itself:
/// whether it succeeded, and its standard error.
async fn serve_exits(url: &str) -> (bool, String) {
    let work = TempDir::new("serve-exits");
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        command(&this_bin(), url, &work)
            .args(["serve"])
            .env("PORT", "0")
            .output(),
    )
    .await
    .expect("serve must exit")
    .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out.status.success(), stderr)
}

/// A schema several releases behind is migrated only with the servers stopped.
/// Every way in refuses it otherwise, before anything is applied.
#[tokio::test(flavor = "multi_thread")]
async fn a_skipped_release_is_refused_and_nothing_is_applied() {
    const OLD: &str = "0.1.0";
    let db = ScratchDb::create("b552_skip").await;
    let url = db.url();
    // One migration is pending, so a run that is not refused shows.
    let all: Vec<_> = trovato_kernel::db::migrator().iter().cloned().collect();
    let pending = all
        .iter()
        .rfind(|m| !m.sql.as_str().contains("trovato_release"))
        .unwrap()
        .version;
    let applied: Vec<_> = all
        .iter()
        .filter(|m| m.version != pending)
        .cloned()
        .collect();
    let before = applied.len() as i64;
    let mut lock = trovato_kernel::migrate::MigrationLock::acquire(db.pool())
        .await
        .unwrap();
    trovato_kernel::migrate::run_kernel(
        &mut lock,
        &sqlx::migrate::Migrator::with_migrations(applied),
    )
    .await
    .unwrap();
    lock.release().await.unwrap();
    add_release(db.pool(), OLD, false).await;

    for args in [&["--check"][..], &[]] {
        let (ok, _, stderr) = migrate(&this_bin(), &url, args, None).await;
        assert!(!ok, "migrate {args:?} must refuse");
        assert!(stderr.contains(OLD), "{stderr}");
    }
    let (ok, stderr) = serve_exits(&url).await;
    assert!(!ok, "serve must refuse");
    assert!(stderr.contains(OLD), "{stderr}");
    assert_eq!(applied_versions(db.pool()).await, Some(before));
    assert_eq!(recorded_releases(db.pool()).await, [OLD]);

    // The flag stays within a major version.
    let same_major = trovato_kernel::release::VERSION.starts_with("0.");
    let (ok, _, _) = migrate(&this_bin(), &url, &["--check", "--servers-stopped"], None).await;
    assert_eq!(ok, same_major, "migrate --check --servers-stopped");
    assert_eq!(applied_versions(db.pool()).await, Some(before));
    let (ok, _, _) = migrate(&this_bin(), &url, &["--servers-stopped"], None).await;
    assert_eq!(ok, same_major, "migrate --servers-stopped");
    if same_major {
        assert_eq!(applied_versions(db.pool()).await, Some(before + 1));
        let mut releases = first_run_records();
        releases.insert(0, OLD.to_string());
        assert_eq!(recorded_releases(db.pool()).await, releases);
    }
}

/// The schema belongs to a release once that release's migrations are all
/// applied, whichever way they were, and not before.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_is_recorded_only_once_it_is_complete() {
    let db = ScratchDb::create("b552_record").await;
    let url = db.url();
    let plugins = TempDir::new("b552-plugins");
    plugin_with_migration(&plugins, "b552_broken", "SELECT no_such_column;");
    let (ok, _, _) = migrate(&this_bin(), &url, &[], Some(&plugins.0)).await;
    assert!(!ok, "the plugin's migration fails");
    assert_eq!(recorded_releases(db.pool()).await, Vec::<String>::new());

    let mut server = Server::start(&this_bin(), &url, &[]).await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;
    server.stop().await;
    let mut releases = first_run_records();
    assert_eq!(recorded_releases(db.pool()).await, releases, "by serve");

    assert!(migrate(&this_bin(), &url, &[], None).await.0);
    releases.push(trovato_kernel::release::VERSION.to_string());
    assert_eq!(recorded_releases(db.pool()).await, releases, "by migrate");
}

/// A release without migrations is still a step: a server that does not migrate
/// waits until `trovato migrate` has recorded it, and with it its floor.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_waits_for_its_release_with_nothing_pending() {
    let db = ScratchDb::create("b552_wait").await;
    let url = db.url();
    migrated(&db).await;
    sqlx::query("UPDATE trovato_release SET version = $1")
        .bind(trovato_kernel::release::PREVIOUS_RELEASE)
        .execute(db.pool())
        .await
        .unwrap();

    let mut server = Server::start(&this_bin(), &url, &[("MIGRATE_ON_START", "false")]).await;
    server
        .wait_for_log(
            "0 migration(s) pending, schema of release",
            Duration::from_secs(60),
        )
        .await;
    assert_eq!(server.status("/health/ready").await, Some(503));
    assert!(migrate(&this_bin(), &url, &[], None).await.0);
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;
    server.stop().await;
}

/// Skipping over a security release leaves its floor behind, once.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_records_the_floors_it_skipped_over() {
    let db = ScratchDb::create("b552_floors").await;
    let table = trovato_kernel::db::migrator()
        .iter()
        .find(|m| m.sql.as_str().contains("CREATE TABLE trovato_release"))
        .unwrap();
    sqlx::raw_sql(table.sql.clone())
        .execute(db.pool())
        .await
        .unwrap();
    let mut conn = db.pool().acquire().await.unwrap();
    for (version, floors) in [("1.2.0", &["1.1.0"][..]), ("1.3.0", &["1.1.0", "1.3.0"])] {
        trovato_kernel::release::record(&mut conn, version, floors)
            .await
            .unwrap();
    }
    let rows: Vec<(String, bool)> =
        sqlx::query_as("SELECT version, rollback_floor FROM trovato_release ORDER BY id")
            .fetch_all(db.pool())
            .await
            .unwrap();
    let expected = [("1.1.0", true), ("1.2.0", false), ("1.3.0", true)];
    assert_eq!(rows, expected.map(|(v, floor)| (v.to_string(), floor)));
}

/// A binary older than a security release does not serve on its schema; that
/// release itself does.
#[tokio::test(flavor = "multi_thread")]
async fn a_binary_below_the_rollback_floor_is_not_ready() {
    let db = ScratchDb::create("b552_floor").await;
    let url = db.url();
    migrated(&db).await;
    add_release(db.pool(), trovato_kernel::release::VERSION, true).await;
    add_release(db.pool(), "999.0.0", true).await;
    // A later release that is no floor does not lift it.
    add_release(db.pool(), "999.1.0", false).await;

    let (ok, stderr) = serve_exits(&url).await;
    assert!(!ok, "serve must refuse");
    assert!(stderr.contains("999.0.0"), "{stderr}");

    let mut server = Server::start(&this_bin(), &url, &[("MIGRATE_ON_START", "false")]).await;
    server
        .wait_for("/health/live", 200, Duration::from_secs(60))
        .await;
    server
        .wait_for_log("999.0.0", Duration::from_secs(30))
        .await;
    assert_eq!(server.status("/health/ready").await, Some(503));
    // Another look at the schema, which says nothing new.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let errors = strip_ansi(&server.log.lock())
        .lines()
        .filter(|l| l.contains("ERROR") && l.contains("999.0.0"))
        .count();
    assert_eq!(errors, 1, "{}", server.log.lock());

    sqlx::query("DELETE FROM trovato_release WHERE version = '999.0.0'")
        .execute(db.pool())
        .await
        .unwrap();
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;
    server.stop().await;
}

// =============================================================================
// Probes
// =============================================================================

/// A TCP proxy in front of Postgres that the test can cut, which is how a test
/// "stops Postgres" without touching the server every other test is using.
struct PgProxy {
    port: u16,
    accept: tokio::task::JoinHandle<()>,
    conns: std::sync::Arc<parking_lot::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl PgProxy {
    async fn start(upstream: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let conns = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let tracked = conns.clone();
        let accept = tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                let upstream = upstream.clone();
                tracked.lock().push(tokio::spawn(async move {
                    if let Ok(mut outbound) = TcpStream::connect(upstream).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                }));
            }
        });
        Self {
            port,
            accept,
            conns,
        }
    }

    /// Postgres "goes away": no new connections, existing ones cut.
    fn cut(&self) {
        self.accept.abort();
        for conn in self.conns.lock().drain(..) {
            conn.abort();
        }
    }
}

/// `postgres://u:p@host:port/db` → (`host:port`, the URL through `proxy_port`).
fn through_proxy(url: &str, proxy_port: u16) -> (String, String) {
    let (scheme, rest) = url.split_once("://").unwrap();
    let (auth, tail) = rest.split_once('@').unwrap();
    let (host_port, path) = tail.split_once('/').unwrap();
    (
        host_port.to_string(),
        format!("{scheme}://{auth}@127.0.0.1:{proxy_port}/{path}"),
    )
}

/// Liveness never looks at a dependency, so a database blip takes a pod out of
/// rotation (readiness) without Kubernetes restarting it (liveness).
#[tokio::test(flavor = "multi_thread")]
async fn liveness_survives_postgres_going_away_and_readiness_does_not() {
    let db = ScratchDb::create("bg10_pgdown").await;
    migrated(&db).await;

    let (upstream, _) = through_proxy(&db.url(), 0);
    let proxy = PgProxy::start(upstream).await;
    let (_, proxied) = through_proxy(&db.url(), proxy.port);

    let mut server = Server::start(&this_bin(), &proxied, &[]).await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;
    assert_eq!(server.status("/health/live").await, Some(200));

    proxy.cut();

    server
        .wait_for("/health/ready", 503, Duration::from_secs(15))
        .await;
    assert_eq!(server.status("/health").await, Some(503));
    for _ in 0..10 {
        assert_eq!(server.status("/health/live").await, Some(200));
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    server.stop().await;
}

/// A server records the store it keeps files in, so that a command run with
/// other storage settings leaves the site's files alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_records_the_file_store_it_uses() {
    let db = ScratchDb::create("file_store").await;
    migrated(&db).await;
    let mut server = Server::start(&this_bin(), &db.url(), &[]).await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;
    let store: serde_json::Value =
        sqlx::query_scalar("SELECT value FROM site_config WHERE key = 'file_store'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(store, "local");
    server.stop().await;
}

/// The anonymous answer is the status word. Pool statistics and the services
/// report go only to a loopback caller with no forwarding header (an operator
/// on the box) or to a caller with the configured token.
#[tokio::test(flavor = "multi_thread")]
async fn anonymous_health_reveals_no_pool_statistics() {
    let db = ScratchDb::create("bg10_leak").await;
    migrated(&db).await;
    let token = "health-token-for-the-zero-downtime-test";
    let mut server = Server::start(&this_bin(), &db.url(), &[("HEALTH_TOKEN", token)]).await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;

    // A visitor through a reverse proxy on the same host: loopback peer, but a
    // forwarding header, so not an operator.
    for header in [
        ("x-forwarded-for", "203.0.113.7"),
        ("forwarded", "for=203.0.113.7"),
        ("x-real-ip", "203.0.113.7"),
    ] {
        for path in ["/health", "/health/ready", "/health/live"] {
            let (status, body) = server.get(path, &[header]).await.unwrap();
            assert_eq!(status, 200, "{path} with {header:?}");
            let json: Value = serde_json::from_str(&body).unwrap();
            let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
            assert_eq!(
                keys,
                vec!["status"],
                "{path} with {header:?} leaked: {body}"
            );
        }
    }
    // A wrong token is anonymous too.
    let (_, body) = server
        .get(
            "/health",
            &[
                ("x-forwarded-for", "203.0.113.7"),
                ("authorization", "Bearer not-the-token"),
            ],
        )
        .await
        .unwrap();
    let json: Value = serde_json::from_str(&body).unwrap();
    let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
    assert_eq!(keys, vec!["status"], "wrong token got details: {body}");

    // The token holder sees the details from anywhere.
    let bearer = format!("Bearer {token}");
    let (_, body) = server
        .get(
            "/health",
            &[
                ("x-forwarded-for", "203.0.113.7"),
                ("authorization", &bearer),
            ],
        )
        .await
        .unwrap();
    let json: Value = serde_json::from_str(&body).unwrap();
    assert!(json["pool"]["size"].is_number(), "token holder: {body}");
    assert!(json["services"].is_object(), "token holder: {body}");

    // So does an operator on the box.
    let (_, body) = server.get("/health", &[]).await.unwrap();
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["postgres"], true, "loopback operator: {body}");
    assert!(json["pool"].is_object(), "loopback operator: {body}");

    // No probe sets a cookie.
    for path in ["/health", "/health/ready", "/health/live"] {
        let response = http()
            .get(format!("{}{path}", server.base()))
            .send()
            .await
            .unwrap();
        assert!(
            response.headers().get("set-cookie").is_none(),
            "{path} set a cookie"
        );
    }
    server.stop().await;
}

/// The probes have no rate-limit bucket: far more probes than the visitor
/// `page` bucket allows in a minute all answer.
#[tokio::test(flavor = "multi_thread")]
async fn probes_are_not_rate_limited() {
    let db = ScratchDb::create("bg10_probe_rl").await;
    migrated(&db).await;
    let mut server = Server::start(
        &this_bin(),
        &db.url(),
        &[
            ("TROVATO_RATE_LIMIT_PAGE", "5"),
            ("TROVATO_RATE_LIMIT_FORMS", "2"),
        ],
    )
    .await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;
    for path in ["/health", "/health/ready", "/health/live"] {
        for _ in 0..20 {
            assert_eq!(server.status(path).await, Some(200), "{path}");
        }
    }

    // The control: the same caller's page views do hit the limit, so the
    // probes above passed because they are exempt, not because nothing limits.
    let mut limited = false;
    for _ in 0..10 {
        if server.status("/").await == Some(429) {
            limited = true;
            break;
        }
    }
    assert!(limited, "page views past the limit of 5 must get 429");

    // And the probes still answer once the caller is limited.
    for path in ["/health", "/health/ready", "/health/live"] {
        assert_eq!(server.status(path).await, Some(200), "{path} after 429");
    }

    // Only reads are exempt: a POST to a probe path is limited like any other.
    let mut post_limited = false;
    for _ in 0..10 {
        let status = http()
            .post(format!("{}/health", server.base()))
            .send()
            .await
            .ok()
            .map(|r| r.status().as_u16());
        assert_ne!(status, Some(200), "POST /health is not a probe");
        if status == Some(429) {
            post_limited = true;
            break;
        }
    }
    assert!(
        post_limited,
        "POST /health past the forms limit of 2 must get 429"
    );
    server.stop().await;
}

// =============================================================================
// Shutdown
// =============================================================================

/// After SIGTERM the pod reports not ready at once, keeps serving for the drain
/// period, and a request already in flight still gets its answer.
#[tokio::test(flavor = "multi_thread")]
async fn sigterm_turns_readiness_off_and_finishes_in_flight_requests() {
    let db = ScratchDb::create("bg10_drain").await;
    migrated(&db).await;
    let mut server = Server::start(
        &this_bin(),
        &db.url(),
        &[
            ("SHUTDOWN_DRAIN_SECS", "8"),
            ("SHUTDOWN_TIMEOUT_SECS", "20"),
        ],
    )
    .await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;

    // A slow request: headers sent, body still to come, so its handler is
    // waiting on the client when the signal arrives.
    let addr = server.base().trim_start_matches("http://").to_string();
    let mut slow = TcpStream::connect(&addr).await.unwrap();
    let body = "username=x";
    slow.write_all(
        format!(
            "POST /install/admin HTTP/1.1\r\nHost: {addr}\r\n\
             Content-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Still unanswered: the server is waiting for the body.
    let mut early = [0u8; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(300), slow.read(&mut early))
            .await
            .is_err(),
        "the slow request was answered before its body"
    );

    let signalled = Instant::now();
    server.sigterm();

    // Not ready within the drain, while still answering.
    server
        .wait_for("/health/ready", 503, Duration::from_secs(2))
        .await;
    assert!(signalled.elapsed() < Duration::from_secs(3));
    assert_eq!(server.status("/health/live").await, Some(200));

    // Still serving new requests late in the drain (it lasts 8 seconds).
    tokio::time::sleep(Duration::from_secs(5).saturating_sub(signalled.elapsed())).await;
    assert_eq!(
        server.status("/health/live").await,
        Some(200),
        "during drain"
    );
    assert!(signalled.elapsed() < Duration::from_secs(8));

    // Finish the slow request after the drain has ended.
    tokio::time::sleep(Duration::from_secs(10).saturating_sub(signalled.elapsed())).await;
    slow.write_all(body.as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(10), slow.read_to_string(&mut response))
        .await
        .expect("the in-flight request must be answered")
        .unwrap();
    let code: u16 = response
        .strip_prefix("HTTP/1.1 ")
        .and_then(|rest| rest.get(..3))
        .and_then(|c| c.parse().ok())
        .unwrap_or_else(|| panic!("in-flight request got: {response:?}"));
    assert!(
        code < 500,
        "in-flight request answered {code}: {response:?}"
    );

    let exit = tokio::time::timeout(Duration::from_secs(30), server.child.wait())
        .await
        .expect("the server exits after the drain")
        .unwrap();
    assert!(exit.success(), "clean exit after SIGTERM, got {exit}");
}

/// SIGINT (Ctrl-C at a terminal) never drains, whatever the drain setting:
/// a developer's server stops at once.
#[tokio::test(flavor = "multi_thread")]
async fn sigint_does_not_drain() {
    let db = ScratchDb::create("bg10_sigint").await;
    migrated(&db).await;
    let mut server = Server::start(&this_bin(), &db.url(), &[("SHUTDOWN_DRAIN_SECS", "10")]).await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;
    server.signal("-INT");
    let exit = server.exit_within(Duration::from_secs(5)).await;
    assert!(exit.success(), "exit after SIGINT: {exit}");
}

/// With a drain configured, an in-flight request that never finishes is cut
/// off at `SHUTDOWN_TIMEOUT_SECS`, so the pod exits inside its grace period
/// instead of waiting for SIGKILL.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_never_finishes_is_cut_off_after_the_drain() {
    let db = ScratchDb::create("bg10_cutoff").await;
    migrated(&db).await;
    let mut server = Server::start(
        &this_bin(),
        &db.url(),
        &[("SHUTDOWN_DRAIN_SECS", "1"), ("SHUTDOWN_TIMEOUT_SECS", "3")],
    )
    .await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;

    // Headers only; the body never comes.
    let addr = server.base().trim_start_matches("http://").to_string();
    let mut stuck = TcpStream::connect(&addr).await.unwrap();
    stuck
        .write_all(
            format!(
                "POST /install/admin HTTP/1.1\r\nHost: {addr}\r\n\
                 Content-Type: application/x-www-form-urlencoded\r\n\
                 Content-Length: 100\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let signalled = Instant::now();
    server.sigterm();
    // 1 (drain) + 3 (timeout) + 0.5 + up to 1 (pool close), with slack.
    let exit = server.exit_within(Duration::from_secs(15)).await;
    assert!(exit.success(), "exit after the cut-off: {exit}");
    assert!(
        server.logged("In-flight requests did not finish within SHUTDOWN_TIMEOUT_SECS"),
        "the deadline cut the request off:\n{}",
        server.log.lock()
    );
    assert!(
        signalled.elapsed() >= Duration::from_secs(4),
        "the drain and the timeout both ran: {:?}",
        signalled.elapsed()
    );
    drop(stuck);
}

/// Without a drain (a single server, the default) shutdown waits for an
/// in-flight request as long as it takes, as it always has:
/// `SHUTDOWN_TIMEOUT_SECS` does not cut it off.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_drain_in_flight_requests_are_not_cut_off() {
    let db = ScratchDb::create("bg10_nodrain").await;
    migrated(&db).await;
    let mut server = Server::start(
        &this_bin(),
        &db.url(),
        &[("SHUTDOWN_DRAIN_SECS", "0"), ("SHUTDOWN_TIMEOUT_SECS", "2")],
    )
    .await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;

    let addr = server.base().trim_start_matches("http://").to_string();
    let mut slow = TcpStream::connect(&addr).await.unwrap();
    let body = "username=x";
    slow.write_all(
        format!(
            "POST /install/admin HTTP/1.1\r\nHost: {addr}\r\n\
             Content-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    server.sigterm();

    // Well past the timeout, the request is still open and the server up.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        server.child.try_wait().unwrap().is_none(),
        "the server cut off an in-flight request without a drain"
    );
    slow.write_all(body.as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(10), slow.read_to_string(&mut response))
        .await
        .expect("the in-flight request is answered")
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 "), "{response:?}");
    assert!(!response.starts_with("HTTP/1.1 5"), "{response:?}");
    let exit = server.exit_within(Duration::from_secs(15)).await;
    assert!(exit.success(), "{exit}");
}

/// The waiting server hands its socket over within a bound even when a
/// client holds a half-sent request on it, so that client cannot keep the
/// pod from ever becoming ready.
#[tokio::test(flavor = "multi_thread")]
async fn a_half_sent_request_does_not_hold_up_the_hand_over() {
    let db = ScratchDb::create("bg10_handover").await;
    let url = db.url();
    let mut server = Server::start(&this_bin(), &url, &[("MIGRATE_ON_START", "false")]).await;
    server
        .wait_for("/health/live", 200, Duration::from_secs(60))
        .await;
    let addr = server.base().trim_start_matches("http://").to_string();
    let mut stuck = TcpStream::connect(&addr).await.unwrap();
    // No blank line: the request is never finished.
    stuck
        .write_all(format!("GET /health/live HTTP/1.1\r\nHost: {addr}\r\n").as_bytes())
        .await
        .unwrap();

    assert!(migrate(&this_bin(), &url, &[], None).await.0);
    server
        .wait_for("/health/ready", 200, Duration::from_secs(60))
        .await;
    drop(stuck);
    server.stop().await;
}

/// Send `request` on `stream` and read until the server closes it; `None`
/// when the server closed or reset it without answering, or took 10 s.
async fn exchange(stream: &mut TcpStream, request: &str) -> Option<String> {
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut response = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut response))
        .await
        .ok()?;
    if read.is_err() && response.is_empty() {
        return None;
    }
    (!response.is_empty()).then(|| String::from_utf8_lossy(&response).into_owned())
}

/// A probe on a connection the waiting server has already accepted, but has
/// read nothing from yet, is answered after the hand-over starts instead of
/// being closed unanswered, and the next connection goes to the full server.
///
/// In process, no database: the order is forced, not timed. The backlog is
/// accepted in order, so once a second connection has its answer the first
/// one has been accepted too.
#[tokio::test(flavor = "multi_thread")]
async fn a_probe_accepted_before_the_hand_over_is_answered() {
    let std_listener = StdListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();
    let waiting = trovato_kernel::routes::health::WaitingServer::start(std_listener).unwrap();

    let mut silent = TcpStream::connect(addr).await.unwrap();
    let mut answered = TcpStream::connect(addr).await.unwrap();
    let probe = format!("GET /health/live HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    let first = exchange(&mut answered, &probe).await;
    assert!(
        first
            .as_deref()
            .is_some_and(|r| r.starts_with("HTTP/1.1 200")),
        "{first:?}"
    );

    // The silent connection is accepted and has sent nothing: hand over now,
    // and only then send its request.
    waiting.stop_accepting();
    let handed_over = tokio::spawn(waiting.hand_over());
    let response = exchange(&mut silent, &probe).await;
    assert!(
        response
            .as_deref()
            .is_some_and(|r| r.starts_with("HTTP/1.1 200")),
        "an accepted probe went unanswered across the hand-over: {response:?}"
    );

    // The full server gets the socket, and what arrives next.
    let listener = within(handed_over).await.unwrap().unwrap();
    let app = axum::Router::new().route("/health/live", axum::routing::get(|| async { "full" }));
    let full = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut next = TcpStream::connect(addr).await.unwrap();
    let response = exchange(&mut next, &probe).await;
    assert!(
        response.as_deref().is_some_and(|r| r.ends_with("full")),
        "{response:?}"
    );
    full.abort();
}

/// `future`, or a failure after 10 s: a stalled hand-over fails the test
/// rather than hanging it.
async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("stalled for 10 s")
}

/// Read from `stream` until `needle` has arrived.
async fn read_until(stream: &mut TcpStream, needle: &str) {
    let mut seen = Vec::new();
    let mut chunk = [0u8; 1024];
    while !String::from_utf8_lossy(&seen).contains(needle) {
        let n = within(stream.read(&mut chunk)).await.unwrap();
        assert!(n > 0, "closed before {needle:?}: {seen:?}");
        seen.extend_from_slice(&chunk[..n]);
    }
}

/// A probe server on a port of its own, and its address.
fn waiting_server() -> (trovato_kernel::routes::health::WaitingServer, String) {
    let std_listener = StdListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap().to_string();
    let waiting = trovato_kernel::routes::health::WaitingServer::start(std_listener).unwrap();
    (waiting, addr)
}

/// A connection that has had one probe answered and is kept alive.
async fn kept_alive(addr: &str) -> TcpStream {
    let mut stream = within(TcpStream::connect(addr)).await.unwrap();
    let probe = format!("GET /health/live HTTP/1.1\r\nHost: {addr}\r\n\r\n");
    stream.write_all(probe.as_bytes()).await.unwrap();
    read_until(&mut stream, "alive").await;
    stream
}

/// Whether the server has closed `stream` (within 10 s).
async fn closed(stream: &mut TcpStream) -> bool {
    let mut rest = Vec::new();
    matches!(
        tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut rest)).await,
        Ok(Ok(0) | Err(_))
    )
}

/// The hand-over does not wait on the probe server's own connections: one
/// idle between requests on a kept-alive connection is closed at once, one
/// that never sends a request is closed at the bound, and meanwhile the full
/// server already answers what arrives.
#[tokio::test(flavor = "multi_thread")]
async fn the_hand_over_closes_idle_and_silent_probe_connections() {
    let (waiting, addr) = waiting_server();
    let mut idle = kept_alive(&addr).await;
    // Accepted: the connection behind it in the backlog has been answered.
    let mut silent = within(TcpStream::connect(&addr)).await.unwrap();
    drop(kept_alive(&addr).await);

    let started = Instant::now();
    let listener = within(waiting.hand_over()).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the waiting server's connections held the hand-over for {:?}",
        started.elapsed()
    );
    assert!(closed(&mut idle).await, "the idle connection stayed open");

    // The full server answers while the silent connection is still open.
    let app = axum::Router::new().route("/health/live", axum::routing::get(|| async { "full" }));
    let full = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut next = within(TcpStream::connect(&addr)).await.unwrap();
    let probe = format!("GET /health/live HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    let response = exchange(&mut next, &probe).await;
    assert!(
        response.as_deref().is_some_and(|r| r.ends_with("full")),
        "{response:?}"
    );
    let mut nothing = [0u8; 1];
    assert!(
        matches!(silent.try_read(&mut nothing), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "the silent connection was closed before the full server answered: {:?}",
        silent.try_read(&mut nothing)
    );

    assert!(
        closed(&mut silent).await,
        "the silent connection stayed open"
    );
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "the silent connection was closed before the bound: {:?}",
        started.elapsed()
    );
    full.abort();
}

/// A waiting server dropped without a hand-over (the build after the schema
/// wait failed) closes its connections and releases the port.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_waiting_server_releases_its_port() {
    let (waiting, addr) = waiting_server();
    let mut accepted = kept_alive(&addr).await;
    drop(waiting);
    assert!(
        closed(&mut accepted).await,
        "an accepted connection stayed open"
    );
    within(async {
        while TcpStream::connect(&addr).await.is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// SIGTERM while a `MIGRATE_ON_START=false` server builds its application
/// (after the schema is ready, before it serves) is not lost: the signal is
/// listened for once, from the start, and the server drains and exits.
#[tokio::test(flavor = "multi_thread")]
async fn sigterm_while_building_after_the_wait_is_not_lost() {
    let db = ScratchDb::create("bg10_build_sigterm").await;
    let url = db.url();
    let plugins = repo_root().join("plugins");
    assert!(migrate(&this_bin(), &url, &[], Some(&plugins)).await.0);

    let mut server = Server::start(
        &this_bin(),
        &url,
        &[
            ("MIGRATE_ON_START", "false"),
            ("PLUGINS_DIR", plugins.to_str().unwrap()),
            ("SHUTDOWN_DRAIN_SECS", "2"),
            ("RUST_LOG", "info"),
        ],
    )
    .await;
    server
        .wait_for("/health/live", 200, Duration::from_secs(60))
        .await;
    // Loading the in-tree plugins takes a while, so the signal normally lands
    // during the build; whether it did is printed, and the outcome must be the
    // same either way.
    let during_build = !server.logged("Server listening");
    println!("SIGTERM during the application build: {during_build}");
    server.sigterm();
    let exit = server.exit_within(Duration::from_secs(120)).await;
    assert!(
        exit.success(),
        "exit after SIGTERM during the build: {exit}"
    );
    if during_build && server.logged("Server listening") {
        assert!(
            server.logged("Draining"),
            "served after the signal without draining:\n{}",
            server.log.lock()
        );
    }
}

// =============================================================================
// The CI rollback job
// =============================================================================

/// The previous binary (`TROVATO_PREVIOUS_BIN`) serves on the schema this
/// branch's `trovato migrate` produced: ready, an anonymous page, a login.
///
/// Skips unless `TROVATO_PREVIOUS_BIN` is set; the CI `rollback` job sets it.
/// `TROVATO_PREVIOUS_ROOT` points at the previous checkout's templates and
/// static files (default: this tree's).
#[tokio::test(flavor = "multi_thread")]
async fn previous_release_serves_on_this_schema() {
    let Some(previous) = std::env::var_os("TROVATO_PREVIOUS_BIN").map(PathBuf::from) else {
        eprintln!("TROVATO_PREVIOUS_BIN not set; skipping the rollback smoke test");
        return;
    };
    let previous_root = std::env::var_os("TROVATO_PREVIOUS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(repo_root);

    let db = ScratchDb::create("bg10_rollback").await;
    let url = db.url();

    // This branch migrates and installs the site.
    let (ok, out, _) = migrate(&this_bin(), &url, &[], None).await;
    assert!(ok, "this branch's migrate");
    println!("this branch's trovato migrate: {}", out.trim());
    // Whether the old code works on this schema is the question here, also for a
    // security release, whose rollback floor would keep it from starting.
    sqlx::query("UPDATE trovato_release SET rollback_floor = false")
        .execute(db.pool())
        .await
        .unwrap();
    let mut current = Server::start(&this_bin(), &url, &[("MIGRATE_ON_START", "false")]).await;
    current
        .wait_for("/health/ready", 200, Duration::from_secs(120))
        .await;
    let admin = "rollbackadmin";
    let password = "rollback-admin-password";
    install(&current.base(), admin, password).await;
    current.stop().await;

    // The previous binary on that schema.
    let templates = previous_root.join("templates");
    let statics = previous_root.join("static");

    // A branch that adds a kernel migration named `_incompatible_` which the
    // previous release does not have cannot keep that release serving: that
    // is what the name declares (`docs/design/upgrades-and-probes.md`,
    // "Incompatible migrations"). The rollback proof for such a branch is
    // that the previous binary refuses to start, and says why, rather than
    // serving on a schema it cannot write.
    let incompatible = new_incompatible_migrations(&previous_root);
    if !incompatible.is_empty() {
        println!(
            "this branch adds incompatible kernel migration(s) the previous release lacks: {}",
            incompatible.join(", ")
        );
        let work = TempDir::new("rollback-incompat");
        let out = tokio::time::timeout(
            Duration::from_secs(120),
            command(&previous, &url, &work)
                .arg("serve")
                .env("PORT", "0")
                .env("MIGRATE_ON_START", "true")
                .env("TEMPLATES_DIR", &templates)
                .env("STATIC_DIR", &statics)
                .output(),
        )
        .await
        .expect("the previous binary must exit on a newer incompatible migration")
        .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !out.status.success(),
            "previous binary exit: {}",
            out.status
        );
        assert!(
            stderr.contains("marked incompatible") || stdout.contains("marked incompatible"),
            "the previous binary must say the schema is marked incompatible:\n{stderr}\n{stdout}"
        );
        println!("previous binary: refused the newer incompatible schema");
        return;
    }

    let mut old = Server::start(
        &previous,
        &url,
        &[
            ("TEMPLATES_DIR", templates.to_str().unwrap()),
            ("STATIC_DIR", statics.to_str().unwrap()),
        ],
    )
    .await;
    // A binary from before the probes existed has only `/health`.
    old.wait_for("/health", 200, Duration::from_secs(120)).await;
    let ready = old.status("/health/ready").await;
    assert!(
        ready == Some(200) || ready == Some(404),
        "previous binary readiness: {ready:?}"
    );
    println!("previous binary: /health 200, /health/ready {ready:?}");

    let front = old.get("/", &[]).await.unwrap();
    assert_eq!(front.0, 200, "anonymous front page on the previous binary");
    println!("previous binary: anonymous GET / -> {}", front.0);

    let login = http()
        .post(format!("{}/user/login/json", old.base()))
        .json(&serde_json::json!({"username": admin, "password": password}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status().as_u16(), 200, "login on the previous binary");
    println!("previous binary: POST /user/login/json -> 200");
    old.stop().await;
}

/// A site of an older release (`TROVATO_PREVIOUS_BIN`), stopped and then
/// upgraded in one step past the releases between, still serves its content.
///
/// Skips unless `TROVATO_PREVIOUS_BIN` is set; CI's daily `upgrade` job sets it
/// to the first release of the current major version.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_site_skips_releases_and_keeps_its_content() {
    let Some(old) = std::env::var_os("TROVATO_PREVIOUS_BIN").map(PathBuf::from) else {
        eprintln!("TROVATO_PREVIOUS_BIN not set; skipping the upgrade test");
        return;
    };
    let old_root = PathBuf::from(std::env::var_os("TROVATO_PREVIOUS_ROOT").unwrap());
    let db = ScratchDb::create("b552_upgrade").await;
    let url = db.url();

    let old_plugins = old_root.join("plugins");
    assert!(migrate(&old, &url, &[], Some(&old_plugins)).await.0);
    let templates = old_root.join("templates");
    let statics = old_root.join("static");
    let old_env = [
        ("TEMPLATES_DIR", templates.to_str().unwrap()),
        ("STATIC_DIR", statics.to_str().unwrap()),
    ];
    let mut server = Server::start(&old, &url, &old_env).await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(120))
        .await;
    install(&server.base(), "upgradeadmin", "upgrade-admin-password").await;
    server.stop().await;

    let work = TempDir::new("upgrade-import");
    let author = uuid::Uuid::now_v7();
    let page = uuid::Uuid::now_v7();
    let records = [
        serde_json::json!({"type": "user", "id": author, "name": "upgradeauthor",
            "mail": "author@upgrade.test", "created": "2019-03-04T09:00:00Z"}),
        serde_json::json!({"type": "item", "id": page, "item_type": "page", "title": "Kept page",
            "author_id": author, "status": 1,
            "created": "2019-03-04T09:00:00Z", "changed": "2019-03-04T09:00:00Z",
            "fields": {"body": {"value": "<p>Kept words.</p>", "format": "filtered_html"}}}),
    ];
    let file = work.0.join("content.jsonl");
    std::fs::write(&file, records.map(|r| r.to_string()).join("\n")).unwrap();
    let imported = command(&old, &url, &work)
        .args(["import", "--in-process"])
        .arg(&file)
        .output()
        .await
        .unwrap();
    assert!(imported.status.success(), "{imported:?}");

    let path = format!("/item/{page}");
    serves_page(&old, &url, &old_env, &path).await;

    let new_plugins = repo_root().join("plugins");
    let flag = ["--servers-stopped"];
    assert!(
        migrate(&this_bin(), &url, &flag, Some(&new_plugins))
            .await
            .0
    );
    serves_page(&this_bin(), &url, &[], &path).await;
    println!("upgraded, and the page is served");
}

/// `bin` serves the item at `path`, with its words.
async fn serves_page(bin: &Path, url: &str, env: &[(&str, &str)], path: &str) {
    let mut server = Server::start(bin, url, env).await;
    server
        .wait_for("/health/ready", 200, Duration::from_secs(120))
        .await;
    let (status, body) = server.get(path, &[]).await.unwrap();
    assert_eq!(status, 200, "{path}");
    assert!(
        body.contains("Kept page") && body.contains("Kept words."),
        "{body}"
    );
    server.stop().await;
}

/// The kernel migrations in this tree named `_incompatible_` that the
/// previous checkout at `previous_root` does not have, by file name.
fn new_incompatible_migrations(previous_root: &Path) -> Vec<String> {
    let names = |root: &Path| -> Vec<String> {
        std::fs::read_dir(root.join("crates/kernel/migrations"))
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let previous = names(previous_root);
    let mut added: Vec<String> = names(&repo_root())
        .into_iter()
        .filter(|name| trovato_kernel::migration_rule::is_incompatible_name(name))
        .filter(|name| !previous.contains(name))
        .collect();
    added.sort();
    added
}

/// Run the web installer: an administrator, then the site name, each form
/// fetched first for its CSRF token, its build id and the session cookie that
/// holds the token.
async fn install(base: &str, admin: &str, password: &str) {
    let client = http();
    let mut cookies = String::new();
    let (mut body, jar) = installer_form(&client, base, "/install/admin", &cookies).await;
    cookies = jar;
    for (name, value) in [
        ("username", admin),
        ("email", "admin@rollback.test"),
        ("password", password),
        ("password_confirm", password),
    ] {
        body.push((name.to_string(), value.to_string()));
    }
    let response = client
        .post(format!("{base}/install/admin"))
        .header("cookie", &cookies)
        .form(&body)
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_redirection(),
        "install admin: {}",
        response.status()
    );
    let (mut body, _) = installer_form(&client, base, "/install/site", &cookies).await;
    body.push(("site_name".to_string(), "Rollback".to_string()));
    let response = client
        .post(format!("{base}/install/site"))
        .header("cookie", &cookies)
        .form(&body)
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_redirection(),
        "install site: {}",
        response.status()
    );
}

/// GET an installer form: its hidden `_token` and `_form_build_id`, as the
/// pairs a browser posts back (those it has), and the cookies to send with
/// it, `cookies` updated by any the answer set. The session cookie is
/// `Secure`, so a reqwest cookie store would not send it back over plain
/// HTTP; it is carried by hand.
async fn installer_form(
    client: &reqwest::Client,
    base: &str,
    path: &str,
    cookies: &str,
) -> (Vec<(String, String)>, String) {
    let response = client
        .get(format!("{base}{path}"))
        .header("cookie", cookies)
        .send()
        .await
        .unwrap();
    let set: Vec<String> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .map(str::to_string)
        .collect();
    let jar = if set.is_empty() {
        cookies.to_string()
    } else {
        set.join("; ")
    };
    let html = response.text().await.unwrap();
    let hidden = ["_token", "_form_build_id"]
        .into_iter()
        .filter_map(|name| {
            let marker = format!("name=\"{name}\" value=\"");
            let value = html
                .find(&marker)
                .map(|at| &html[at + marker.len()..])
                .and_then(|rest| rest.split('"').next())?;
            Some((name.to_string(), value.to_string()))
        })
        .collect();
    (hidden, jar)
}

// =============================================================================
// Lock timeout retries
// =============================================================================

/// A plugin `name` in `dir` whose one migration is `sql`, for `trovato migrate`.
fn plugin_with_migration(dir: &TempDir, name: &str, sql: &str) {
    let plugin = dir.0.join(name);
    std::fs::create_dir_all(plugin.join("migrations")).unwrap();
    std::fs::write(
        plugin.join(format!("{name}.info.toml")),
        format!(
            "name = \"{name}\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n\
             api_version = \"0.107\"\ndefault_enabled = true\ndependencies = []\n\
             [taps]\nimplements = []\nweight = 0\n\
             [migrations]\nfiles = [\"migrations/001_alter.sql\"]\n"
        ),
    )
    .unwrap();
    std::fs::write(plugin.join("migrations/001_alter.sql"), sql).unwrap();
}

/// A database with the kernel schema and a table `thing`, a long transaction
/// reading it, and a `trovato migrate` child whose plugin migration alters it.
async fn migrate_behind_a_reader(
    label: &str,
    migrate_args: &[&str],
) -> (ScratchDb, PgConnection, Child, TempDir, TempDir) {
    let db = ScratchDb::create(label).await;
    migrated(&db).await;
    sqlx::query("CREATE TABLE thing (x INT)")
        .execute(db.pool())
        .await
        .unwrap();
    let plugins = TempDir::new("retry-plugins");
    plugin_with_migration(
        &plugins,
        "retry_probe",
        "ALTER TABLE thing ADD COLUMN y INT;\n",
    );
    let mut reader = PgConnection::connect(&db.url()).await.unwrap();
    sqlx::query("BEGIN").execute(&mut reader).await.unwrap();
    sqlx::query("SELECT count(*) FROM thing")
        .execute(&mut reader)
        .await
        .unwrap();
    let work = TempDir::new("retry-work");
    let child = command(&this_bin(), &db.url(), &work)
        .arg("migrate")
        .args(migrate_args)
        .env("PLUGINS_DIR", &plugins.0)
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    (db, reader, child, plugins, work)
}

/// The slowest read of `thing` in `window`, taken on a connection of its own
/// every 20 ms, while a migration waits for a table lock. The window opens
/// once the `ALTER` is first seen waiting, however slowly the child started.
/// Postgres times each read's lock wait, so a stalled machine does not count:
/// a read queued more than 1.5 s behind the migration fails on `lock_timeout`.
async fn slowest_read(url: &str, window: Duration) -> Duration {
    let mut conn = PgConnection::connect(url).await.unwrap();
    trovato_test_utils::login_role::act_as_login_role(&mut conn)
        .await
        .unwrap();
    sqlx::query("SET lock_timeout = '1500ms'")
        .execute(&mut conn)
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock' \
               AND query LIKE 'ALTER TABLE thing%'",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the ALTER never waited");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let end = Instant::now() + window;
    let mut worst = Duration::ZERO;
    while Instant::now() < end {
        let started = Instant::now();
        sqlx::query("SELECT count(*) FROM thing")
            .fetch_one(&mut conn)
            .await
            .expect("no read waits 1.5 s behind the migration");
        worst = worst.max(started.elapsed());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    worst
}

/// An `ALTER TABLE` stuck behind a long read retries on each lock timeout
/// and runs when the read ends, and no read of the table waits long behind it.
#[tokio::test(flavor = "multi_thread")]
async fn a_migration_behind_a_long_read_retries_and_stalls_no_reader() {
    let (db, mut reader, child, _plugins, _work) = migrate_behind_a_reader("b551_retry", &[]).await;
    let worst = slowest_read(&db.url(), Duration::from_secs(5)).await;
    eprintln!("worst read wait behind the migration: {worst:?}");

    sqlx::query("COMMIT").execute(&mut reader).await.unwrap();
    let out = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
        .await
        .expect("the migration finishes once the read ends")
        .unwrap();
    let log =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{log}");
    for attempt in ["attempt=1", "attempt=2"] {
        assert!(
            log.lines()
                .any(|l| l.contains("INFO") && l.contains(attempt) && l.contains("lock_timeout")),
            "no INFO line for {attempt}:\n{log}"
        );
    }
    let column: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns \
         WHERE table_name = 'thing' AND column_name = 'y'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(column, 1, "the ALTER ran once the read ended");
}

/// A migration that never gets its lock gives up after its attempts, exits
/// nonzero naming what blocks it, records nothing, and leaves the table usable.
#[tokio::test(flavor = "multi_thread")]
async fn a_migration_out_of_attempts_fails_and_leaves_the_table_usable() {
    let (db, mut reader, child, _plugins, _work) = migrate_behind_a_reader(
        "b551_exhausted",
        &[
            "--lock-timeout",
            "1",
            "--lock-attempts",
            "2",
            "--retry-backoff-ms",
            "10",
        ],
    )
    .await;
    let out = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
        .await
        .expect("two attempts end well inside a minute")
        .unwrap();
    let log =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{log}");
    assert!(
        log.contains("thing") && log.contains("SELECT count(*) FROM thing"),
        "{log}"
    );

    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM plugin_migration WHERE plugin = 'retry_probe'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(recorded, 0, "the failed file is not recorded");
    sqlx::query("COMMIT").execute(&mut reader).await.unwrap();
    sqlx::query("INSERT INTO thing (x) VALUES (1)")
        .execute(db.pool())
        .await
        .expect("the table is usable");
}

/// A connection inside a transaction that has run `read`, so it holds the
/// lock the read took until it commits.
async fn reading(url: &str, read: &'static str) -> PgConnection {
    let mut conn = PgConnection::connect(url).await.unwrap();
    sqlx::query("BEGIN").execute(&mut conn).await.unwrap();
    sqlx::query(read).execute(&mut conn).await.unwrap();
    conn
}

/// The backend process of `conn`.
async fn backend_pid(conn: &mut PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .unwrap()
}

/// Wait until a statement starting with `statement` waits for a lock.
async fn wait_until_blocked(url: &str, statement: &str) {
    let mut conn = PgConnection::connect(url).await.unwrap();
    trovato_test_utils::login_role::act_as_login_role(&mut conn)
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock' \
               AND starts_with(query, $1)",
        )
        .bind(statement)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        assert!(Instant::now() < deadline, "{statement} never waited");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The table and the counters [`blocked_once`] uses.
const BLOCKED_ONCE_SETUP: &str = "CREATE TABLE held (x INT);\n\
     CREATE SEQUENCE tries_a;\nCREATE SEQUENCE tries_b;\n";

/// A migration that waits for the table `held` on its first try only. It
/// counts its tries in the sequence `tries`, which a rollback leaves alone, so
/// no test has to catch a try while it runs.
fn blocked_once(tries: &str) -> String {
    format!(
        "DO $$ BEGIN IF nextval('{tries}') = 1 THEN LOCK TABLE held; END IF; END $$;\n\
         CREATE TABLE {tries}_done (x INT);\n"
    )
}

/// How often the two [`blocked_once`] migrations ran.
async fn tries(db: &ScratchDb) -> (i64, i64) {
    sqlx::query_as("SELECT a.last_value, b.last_value FROM tries_a a, tries_b b")
        .fetch_one(db.pool())
        .await
        .unwrap()
}

/// A [`trovato_kernel::migrate::Policy`] of a one second lock timeout.
fn one_second(attempts: u32) -> trovato_kernel::migrate::Policy {
    trovato_kernel::migrate::Policy {
        lock_timeout: Duration::from_secs(1),
        attempts,
        backoff: Duration::from_millis(10),
    }
}

/// Each kernel migration gets attempts of its own: with two attempts, a second
/// file blocked once after a first one was blocked once still runs, and both
/// are counted.
#[tokio::test(flavor = "multi_thread")]
async fn each_kernel_migration_gets_its_own_attempts() {
    let db = ScratchDb::create("b551_kernel_attempts").await;
    let dir = TempDir::new("b551-kernel-attempts");
    let create = temp_migrator(&dir, &[("1_tables.sql", BLOCKED_ONCE_SETUP)]).await;
    let mut lock = trovato_kernel::migrate::MigrationLock::connect(&db.url())
        .await
        .unwrap();
    trovato_kernel::migrate::run_kernel(&mut lock, &create)
        .await
        .unwrap();
    let _reader = reading(&db.url(), "SELECT count(*) FROM held").await;
    let both = temp_migrator(
        &dir,
        &[
            ("2_a.sql", &blocked_once("tries_a")),
            ("3_b.sql", &blocked_once("tries_b")),
        ],
    )
    .await;
    lock.set_policy(one_second(2)).await.unwrap();
    let applied = trovato_kernel::migrate::run_kernel(&mut lock, &both)
        .await
        .expect("both migrations run");
    drop(lock);
    assert_eq!(applied, 2, "both migrations are counted");
    assert_eq!(tries(&db).await, (2, 2), "each file was tried twice");
}

/// The error of `sql`, run as one kernel migration with a single attempt.
async fn lock_timeout_error(url: &str, sql: &str) -> String {
    let dir = TempDir::new("b551-diagnosis");
    let migrator = temp_migrator(&dir, &[("1_probe.sql", sql)]).await;
    let mut lock = trovato_kernel::migrate::MigrationLock::connect(url)
        .await
        .unwrap();
    lock.set_policy(one_second(1)).await.unwrap();
    let err = trovato_kernel::migrate::run_kernel(&mut lock, &migrator)
        .await
        .expect_err("the lock never comes");
    format!("{err:#}")
}

/// A migration that got one lock and then ran out of time on a row names the
/// transaction that wrote the row, not the one it waited for before.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_timeout_names_the_last_wait_not_an_earlier_one() {
    let db = ScratchDb::create("b551_last_wait").await;
    sqlx::raw_sql(
        "CREATE TABLE thing (x INT); CREATE TABLE other (x INT); INSERT INTO other VALUES (1);",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let mut reader = reading(&db.url(), "SELECT count(*) FROM thing").await;
    let mut writer = reading(&db.url(), "UPDATE other SET x = x").await;
    let (reader_pid, writer_pid) = (
        backend_pid(&mut reader).await,
        backend_pid(&mut writer).await,
    );
    let url = db.url();
    // The first wait has no limit, so the reader may end as late as it likes.
    let run = tokio::spawn(async move {
        lock_timeout_error(
            &url,
            "SET LOCAL lock_timeout = 0;\nLOCK TABLE thing;\n\
             SET LOCAL lock_timeout = '1s';\nUPDATE other SET x = 2;\n",
        )
        .await
    });
    wait_until_blocked(&db.url(), "SET LOCAL lock_timeout = 0;").await;
    // Long enough for the first wait to be noticed; ending early only makes
    // the test easier to pass.
    tokio::time::sleep(Duration::from_secs(1)).await;
    sqlx::query("COMMIT").execute(&mut reader).await.unwrap();
    let err = run.await.unwrap();
    assert!(
        err.contains(&format!("table other, held by backend {writer_pid}:")),
        "{err}"
    );
    assert!(!err.contains(&format!("backend {reader_pid}")), "{err}");
}

/// The transaction named is the one holding the table, not an older one that
/// waits for the table ahead of the migration.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_timeout_names_the_holder_not_an_older_waiter() {
    let db = ScratchDb::create("b551_older_waiter").await;
    sqlx::query("CREATE TABLE thing (x INT)")
        .execute(db.pool())
        .await
        .unwrap();
    let mut waiter = reading(&db.url(), "SELECT 1").await;
    let waiter_pid = backend_pid(&mut waiter).await;
    let mut reader = reading(&db.url(), "SELECT count(*) FROM thing").await;
    let reader_pid = backend_pid(&mut reader).await;
    let waiting = tokio::spawn(async move {
        sqlx::query("LOCK TABLE thing")
            .execute(&mut waiter)
            .await
            .map(|_| ())
    });
    wait_until_blocked(&db.url(), "LOCK TABLE thing").await;
    let err = lock_timeout_error(&db.url(), "ALTER TABLE thing ADD COLUMN y INT;\n").await;
    assert!(
        err.contains(&format!("table thing, held by backend {reader_pid}:")),
        "{err}"
    );
    assert!(!err.contains(&format!("backend {waiter_pid}")), "{err}");
    sqlx::query("COMMIT").execute(&mut reader).await.unwrap();
    waiting.await.unwrap().expect("the waiter gets its lock");
}

/// A no-transaction migration runs without a lock timeout, so no second
/// connection watches it, however long it takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_no_transaction_migration_is_not_watched() {
    let db = ScratchDb::create("b551_unwatched").await;
    let dir = TempDir::new("b551-unwatched");
    let migrator = temp_migrator(
        &dir,
        &[("1_slow.sql", "-- no-transaction\nSELECT pg_sleep(2);\n")],
    )
    .await;
    let url = format!("{}?application_name=b551_unwatched", db.url());
    let mut lock = trovato_kernel::migrate::MigrationLock::connect(&url)
        .await
        .unwrap();
    lock.set_policy(one_second(1)).await.unwrap();
    let run = tokio::spawn(async move {
        trovato_kernel::migrate::run_kernel(&mut lock, &migrator)
            .await
            .map(|applied| (applied, lock))
    });
    let mut most = 0;
    let mut watch = trovato_test_utils::login_role::activity_watcher(db.pool()).await;
    while !run.is_finished() {
        let connections: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND application_name = 'b551_unwatched'",
        )
        .fetch_one(&mut watch)
        .await
        .unwrap();
        most = most.max(connections);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (applied, _lock) = run.await.unwrap().expect("the migration runs");
    assert_eq!(applied, 1);
    assert_eq!(most, 1, "only the migration's own connection is open");
}

/// A kernel migration out of attempts is not recorded in `_sqlx_migrations`,
/// and its error names the table it waited for and the transaction holding
/// it, not an older transaction reading another table.
#[tokio::test(flavor = "multi_thread")]
async fn a_kernel_migration_out_of_attempts_names_its_blocker_and_is_not_recorded() {
    let db = ScratchDb::create("b551_kernel_exhausted").await;
    let dir = TempDir::new("b551-kernel");
    let create = temp_migrator(
        &dir,
        &[(
            "1_tables.sql",
            "CREATE TABLE thing (x INT);\nCREATE TABLE other (x INT);\n",
        )],
    )
    .await;
    let mut lock = trovato_kernel::migrate::MigrationLock::connect(&db.url())
        .await
        .unwrap();
    trovato_kernel::migrate::run_kernel(&mut lock, &create)
        .await
        .unwrap();
    let mut older = reading(&db.url(), "SELECT count(*) FROM other").await;
    let mut reader = reading(&db.url(), "SELECT count(*) FROM thing").await;
    let alter = temp_migrator(
        &dir,
        &[("2_alter.sql", "ALTER TABLE thing ADD COLUMN y INT;\n")],
    )
    .await;
    lock.set_policy(trovato_kernel::migrate::Policy {
        lock_timeout: Duration::from_secs(1),
        attempts: 2,
        backoff: Duration::from_millis(10),
    })
    .await
    .unwrap();
    let err = trovato_kernel::migrate::run_kernel(&mut lock, &alter)
        .await
        .expect_err("out of attempts");
    let err = format!("{err:#}");
    assert!(
        err.contains("table thing") && err.contains("SELECT count(*) FROM thing"),
        "{err}"
    );
    assert!(!err.contains("other"), "{err}");
    for conn in [&mut reader, &mut older] {
        sqlx::query("COMMIT").execute(conn).await.unwrap();
    }
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE version = 2")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(recorded, 0);
    drop(lock);
}

/// Each plugin gets attempts of its own: with two attempts, a second plugin
/// blocked once after a first one was blocked once still runs, and both
/// plugins' migrations are counted.
#[tokio::test(flavor = "multi_thread")]
async fn each_plugin_gets_its_own_attempts() {
    let db = ScratchDb::create("b551_plugin_attempts").await;
    migrated(&db).await;
    sqlx::raw_sql(BLOCKED_ONCE_SETUP)
        .execute(db.pool())
        .await
        .unwrap();
    let plugins = TempDir::new("b551-plugin-attempts");
    plugin_with_migration(&plugins, "a_probe", &blocked_once("tries_a"));
    plugin_with_migration(&plugins, "b_probe", &blocked_once("tries_b"));
    let _reader = reading(&db.url(), "SELECT count(*) FROM held").await;
    let work = TempDir::new("b551-plugin-attempts-work");
    let child = command(&this_bin(), &db.url(), &work)
        .args(["migrate", "--lock-timeout", "1", "--lock-attempts", "2"])
        .args(["--retry-backoff-ms", "10"])
        .env("PLUGINS_DIR", &plugins.0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let out = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
        .await
        .expect("the migration finishes")
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("and 2 plugin migration(s)"), "{stdout}");
    assert_eq!(tries(&db).await, (2, 2), "each plugin was tried twice");
}
