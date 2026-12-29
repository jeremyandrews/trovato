//! Schema migrations as their own step (`docs/design/upgrades-and-probes.md`).
//!
//! Three things live here:
//!
//! - [`MigrationLock`]: one Postgres advisory lock that every migrator takes,
//!   on a connection of its own, so kernel and plugin migrations from any
//!   number of processes run one process at a time, and a failed run cannot
//!   leave the lock behind in a pool;
//! - [`Report`]: what is applied, pending, and unknown (applied by a newer
//!   release), read without changing anything;
//! - [`run`]: apply what is pending, under the lock.
//!
//! An applied migration this binary does not know is accepted unless its name
//! marks it incompatible ([`crate::migration_rule::is_incompatible_name`]). That
//! is what lets the previous release run on the schema the next one migrated.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rand::Rng;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, PgPool, Row};
use tracing::info;

use crate::migration_rule::{is_incompatible_description, is_incompatible_name};
use crate::plugin::{PluginInfo, PluginPath};
use crate::release;

/// The advisory lock key every Trovato migrator takes ("trovatoM").
///
/// Separate from the key sqlx's migrator derives from the database name,
/// which covers only the kernel half; sqlx still takes that one inside
/// `run_direct`, on this lock's connection.
pub const MIGRATE_LOCK_KEY: i64 = 0x7472_6f76_6174_6f4d;

/// How often a waiting migrator tries the lock again.
const LOCK_POLL: Duration = Duration::from_millis(250);

/// Plugins by name, with their manifest and directory.
pub type PluginSet = HashMap<String, (PluginInfo, PathBuf)>;

/// The longest a retry waits, however many attempts came before it.
const BACKOFF_CAP: Duration = Duration::from_secs(5);

/// How a migration waits for a table lock, and tries again when it times out.
///
/// A statement that cannot get its lock within `lock_timeout` fails and its
/// transaction rolls back; the run then waits a random time up to the backoff
/// (doubling each attempt, capped at five seconds) and tries again in a
/// fresh transaction, up to `attempts` tries in all. While it waits for a lock,
/// a statement queues every later query on its table, so the timeout bounds how
/// long a query waits behind a migration that has not got its lock yet. Once it
/// has the lock, the table waits for the rest of its transaction, so the work a
/// migration does under an exclusive lock must be short.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// Longest one statement waits for a table lock; zero waits without limit.
    pub lock_timeout: Duration,
    /// Tries before the run fails.
    pub attempts: u32,
    /// Ceiling of the first wait between tries.
    pub backoff: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            lock_timeout: Duration::from_secs(1),
            attempts: 20,
            backoff: Duration::from_millis(100),
        }
    }
}

/// The migration lock, held on a dedicated connection.
///
/// Dropping it without [`release`](Self::release) closes the connection, and
/// Postgres releases a session lock when its session ends, so an error on any
/// path still frees the lock for the next migrator.
pub struct MigrationLock {
    conn: PgConnection,
    /// What [`set_lock_timeout`](Self::set_lock_timeout) asked for; `None`
    /// keeps the session default.
    lock_timeout: Option<Duration>,
    /// What one statement of a plugin's migration may take
    /// (`PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS`). Kept here because every way
    /// to run a plugin's migrations takes this lock, so none runs without it.
    plugin_statement_timeout: Duration,
    /// Tries a run makes before a lock timeout fails it.
    attempts: u32,
    /// First ceiling of the wait between tries.
    backoff: Duration,
    /// How a [`Watch`] reaches the database beside `conn`.
    options: PgConnectOptions,
    /// The backend of `conn`.
    pid: i32,
}

impl MigrationLock {
    /// Take the lock, waiting for any other migrator to finish.
    ///
    /// The connection is detached from `pool`, so it is closed rather than
    /// returned when this value goes away.
    pub async fn acquire(pool: &PgPool) -> Result<Self> {
        let conn = pool
            .acquire()
            .await
            .context("failed to get a connection for the migration lock")?
            .detach();
        Self::lock(conn, (*pool.connect_options()).clone()).await
    }

    /// [`acquire`](Self::acquire) on a connection to `database_url`.
    pub async fn connect(database_url: &str) -> Result<Self> {
        let options: PgConnectOptions = database_url
            .parse()
            .context("failed to parse the database URL")?;
        let conn = PgConnection::connect_with(&options)
            .await
            .context("failed to connect to PostgreSQL")?;
        Self::lock(conn, options).await
    }

    async fn lock(mut conn: PgConnection, options: PgConnectOptions) -> Result<Self> {
        // Polled, not `pg_advisory_lock`: a backend blocked in that call holds
        // a snapshot for the whole wait, and a `CREATE INDEX CONCURRENTLY` in
        // the holder waits for every older snapshot, so the two would deadlock.
        // Each try is a short statement of its own, which also keeps a role's
        // `lock_timeout` or `statement_timeout` from failing the wait.
        loop {
            let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
                .bind(MIGRATE_LOCK_KEY)
                .fetch_one(&mut conn)
                .await
                .context("failed to take the migration lock")?;
            if locked {
                let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
                    .fetch_one(&mut conn)
                    .await?;
                return Ok(Self {
                    conn,
                    lock_timeout: None,
                    plugin_statement_timeout: Duration::from_secs(
                        crate::plugin::PluginConfig::from_env()
                            .limits
                            .migration_statement_timeout_secs,
                    ),
                    attempts: 1,
                    backoff: Policy::default().backoff,
                    options,
                    pid,
                });
            }
            tokio::time::sleep(LOCK_POLL).await;
        }
    }

    /// Limit how long a migration's statement may wait for a table lock.
    ///
    /// It covers migration statements only: our own lock is polled and never
    /// waits. (sqlx's key, taken inside `run_direct`, does wait under it, but
    /// only a binary from before this change holds that key without ours.)
    /// Zero waits without limit, whatever the role or server default.
    pub async fn set_lock_timeout(&mut self, timeout: Duration) -> Result<()> {
        self.lock_timeout = Some(timeout);
        self.apply_lock_timeout(Some(timeout)).await
    }

    /// [`set_lock_timeout`](Self::set_lock_timeout) and how often, and how
    /// patiently, a run tries again after a statement hits it.
    pub async fn set_policy(&mut self, policy: Policy) -> Result<()> {
        self.attempts = policy.attempts;
        self.backoff = policy.backoff;
        self.set_lock_timeout(policy.lock_timeout).await
    }

    /// What to do with the error of `attempt` (counted from 1): return it when
    /// the attempts are spent or it is not a lock timeout, otherwise wait out
    /// the backoff and return, for the caller to try again.
    ///
    /// The failed attempt rolled back, so a retry starts from the schema as it
    /// was and applies nothing twice.
    pub(crate) async fn retry_after(&mut self, err: anyhow::Error, attempt: u32) -> Result<()> {
        if !is_lock_timeout(&err) {
            return Err(err);
        }
        if attempt >= self.attempts {
            return Err(err.context(format!(
                "gave up after {attempt} attempt(s) at lock_timeout"
            )));
        }
        let ceiling = (self.backoff.saturating_mul(1 << (attempt - 1).min(16))).min(BACKOFF_CAP);
        let wait = ceiling.mul_f64(rand::thread_rng().gen_range(0.0..=1.0));
        info!(
            attempt,
            of = self.attempts,
            wait_ms = wait.as_millis() as u64,
            "a migration statement hit lock_timeout; trying again in a fresh transaction"
        );
        tokio::time::sleep(wait).await;
        Ok(())
    }

    /// A [`Watch`] on this lock's connection, to run one attempt under.
    pub(crate) fn watch(&self) -> Watch {
        Watch {
            options: self.options.clone(),
            pid: self.pid,
            timeout: self.lock_timeout.filter(|t| !t.is_zero()),
        }
    }

    pub(crate) fn plugin_statement_timeout(&self) -> Duration {
        self.plugin_statement_timeout
    }

    /// Put the session back as it was before a plugin's migrations ran, so that
    /// a setting or a role one plugin left behind is not the next one's.
    ///
    /// `RESET ALL` leaves the role and the session's user alone, and each of
    /// them may have been changed by a plugin.
    pub(crate) async fn restore_session(&mut self) -> Result<()> {
        sqlx::raw_sql("RESET SESSION AUTHORIZATION; RESET ROLE; RESET ALL")
            .execute(&mut self.conn)
            .await
            .context("failed to reset the session after a plugin's migrations")?;
        self.apply_lock_timeout(self.lock_timeout).await
    }

    /// Put the session's `lock_timeout` to `timeout`, or back to its default.
    async fn apply_lock_timeout(&mut self, timeout: Option<Duration>) -> Result<()> {
        let sql = match timeout {
            Some(t) => format!("SET lock_timeout = '{}ms'", t.as_millis()),
            None => "RESET lock_timeout".to_string(),
        };
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut self.conn)
            .await
            .context("failed to set lock_timeout")?;
        Ok(())
    }

    /// The connection holding the lock; migrations run on it.
    pub fn conn(&mut self) -> &mut PgConnection {
        &mut self.conn
    }

    /// Release the lock and close the connection.
    pub async fn release(mut self) -> Result<()> {
        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(MIGRATE_LOCK_KEY)
            .execute(&mut self.conn)
            .await
            .context("failed to release the migration lock")?;
        let _ = self.conn.close().await;
        Ok(())
    }
}

/// Watches, from a connection of its own, which table a migration statement
/// waits for and which transaction holds it: Postgres's lock timeout error
/// names neither, and once the statement is cancelled the wait is gone.
pub(crate) struct Watch {
    options: PgConnectOptions,
    pid: i32,
    timeout: Option<Duration>,
}

/// Longest a [`Watch`] goes between two looks at the migration.
const WATCH_POLL_CAP: Duration = Duration::from_secs(1);

impl Watch {
    /// Run `attempt`; when it fails on a lock timeout, say what it waited for.
    ///
    /// Boxed: the attempt and the watch side by side would otherwise sit
    /// inline in every caller's future, up to the server's start, and that
    /// overflowed a thread's stack.
    pub(crate) fn run<'a, T: Send + 'a>(
        self,
        attempt: impl Future<Output = Result<T>> + Send + 'a,
    ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>> {
        Box::pin(async move {
            let Some(timeout) = self.timeout else {
                return attempt.await;
            };
            let mut seen = None;
            let result = tokio::select! {
                biased;
                result = attempt => result,
                never = self.observe((timeout / 4).min(WATCH_POLL_CAP), &mut seen) => match never {},
            };
            match (result, seen) {
                (Err(e), Some(seen)) if is_lock_timeout(&e) => Err(e.context(seen)),
                (result, _) => result,
            }
        })
    }

    /// Every `poll`, put into `seen` what the migration's backend waits for.
    /// `poll` is a fraction of the lock timeout, so the wait that times out is
    /// always looked at after any earlier wait of the same attempt. Failing to
    /// look only loses the diagnosis.
    async fn observe(&self, poll: Duration, seen: &mut Option<String>) -> Infallible {
        tokio::time::sleep(poll).await;
        if let Ok(mut conn) = PgConnection::connect_with(&self.options).await {
            while let Ok(row) = blocker_of(&mut conn, self.pid).await {
                if let Some((table, pid, query, queued)) = row {
                    *seen = Some(describe_wait(
                        table.as_deref(),
                        pid,
                        query.as_deref().unwrap_or_default(),
                        queued,
                    ));
                }
                tokio::time::sleep(poll).await;
            }
            *seen = None;
        }
        std::future::pending().await
    }
}

/// What the backend `waiter` waits for: the table, the backend in its way, that
/// one's statement, and whether it only queues for the same lock.
///
/// PostgreSQL shows another session's statement only to a member of the role that
/// logged it in. The kernel's role may act as an owner role that is no such member
/// (`ALTER ROLE ... SET role`, as deploy/aws makes it), so this asks as the role
/// that logged in, for one transaction: behind a pooler the session is another
/// client's next.
async fn blocker_of(
    conn: &mut PgConnection,
    waiter: i32,
) -> sqlx::Result<Option<(Option<String>, i32, Option<String>, bool)>> {
    let mut tx = conn.begin().await?;
    sqlx::query("SET LOCAL ROLE NONE").execute(&mut *tx).await?;
    // Every kind of lock counts, not only a table's: a wait for a row
    // is one for the transaction that wrote it, and its table is that
    // of the row lock the waiter took first. `pg_blocking_pids` lists
    // the sessions queued ahead beside the holders, so a session that
    // is itself waiting for the same lock sorts last.
    let row = sqlx::query_as(
        "SELECT c.relname::text, b.pid, a.query, \
                EXISTS (SELECT 1 FROM pg_locks q \
                        WHERE q.pid = b.pid AND NOT q.granted \
                          AND (q.locktype, q.relation, q.page, q.tuple, q.transactionid) \
                              IS NOT DISTINCT FROM \
                              (w.locktype, w.relation, w.page, w.tuple, w.transactionid) \
                       ) AS queued \
         FROM pg_locks w \
         CROSS JOIN LATERAL unnest(pg_blocking_pids(w.pid)) AS b(pid) \
         LEFT JOIN pg_stat_activity a ON a.pid = b.pid \
         LEFT JOIN pg_class c ON c.oid = COALESCE(w.relation, \
             (SELECT t.relation FROM pg_locks t \
              WHERE t.pid = w.pid AND t.locktype = 'tuple' AND t.granted LIMIT 1)) \
         WHERE w.pid = $1 AND NOT w.granted \
         ORDER BY queued, a.xact_start NULLS LAST LIMIT 1",
    )
    .bind(waiter)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

/// What a migration waits for, for its error. `queued` says that backend `pid`
/// waits for the same lock ahead of the migration; `pid` 0 is how Postgres
/// shows a prepared transaction.
fn describe_wait(table: Option<&str>, pid: i32, query: &str, queued: bool) -> String {
    let what = table.map_or_else(|| "a lock".to_string(), |t| format!("table {t}"));
    if pid == 0 {
        return format!("waiting for {what}, held by a prepared transaction");
    }
    let who = if queued {
        format!("queued behind backend {pid}, which waits for it too")
    } else {
        format!("held by backend {pid}")
    };
    format!("waiting for {what}, {who}: {}", without_values(query))
}

/// `query` up to the first place a value or a comment can start. The query is
/// another session's, and its literals can hold a password or personal data
/// that must not reach a deployment's log.
fn without_values(query: &str) -> String {
    let mut previous = ' ';
    for (at, c) in query.char_indices() {
        let in_word = previous.is_alphanumeric() || previous == '_';
        let comment = query[at..].starts_with("--") || query[at..].starts_with("/*");
        if matches!(c, '\'' | '$') || comment || (c.is_ascii_digit() && !in_word) {
            return format!("{}...", &query[..at]);
        }
        previous = c;
    }
    query.to_string()
}

/// Whether `err` is Postgres cancelling a statement on `lock_timeout`
/// (`lock_not_available`).
fn is_lock_timeout(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<sqlx::Error>()
            .and_then(|e| e.as_database_error())
            .and_then(|e| e.code())
            .is_some_and(|code| code == "55P03")
    })
}

/// The kernel's migrations against the database.
#[derive(Debug, Default)]
pub struct KernelReport {
    /// Applied migrations this binary knows.
    pub applied: usize,
    /// Migrations this binary has that the database does not: (version, description).
    pub pending: Vec<(i64, String)>,
    /// Applied migrations this binary does not know: (version, description).
    pub unknown: Vec<(i64, String)>,
    /// What stops this binary from using the schema at all.
    pub problems: Vec<String>,
}

/// One plugin's migrations against the database.
#[derive(Debug, Default)]
pub struct PluginReport {
    /// The plugin.
    pub name: String,
    /// Applied migrations its manifest lists.
    pub applied: usize,
    /// Migrations its manifest lists that are not applied.
    pub pending: Vec<String>,
    /// Applied migrations its manifest does not list.
    pub unknown: Vec<String>,
    /// What stops this binary from using the schema.
    pub problems: Vec<String>,
}

/// Everything this binary would migrate, and where the database stands.
#[derive(Debug, Default)]
pub struct Report {
    /// The release the schema belongs to, when one is recorded.
    pub release: Option<String>,
    /// The kernel.
    pub kernel: KernelReport,
    /// Each plugin that would be migrated, by name.
    pub plugins: Vec<PluginReport>,
}

impl Report {
    /// Read the state of the schema. Changes nothing and takes no lock.
    pub async fn read(
        conn: &mut PgConnection,
        migrator: &Migrator,
        plugins: &PluginSet,
    ) -> Result<Self> {
        let release = release::of_schema(conn).await?;
        let kernel = kernel_report(conn, migrator).await?;
        let mut names: Vec<&String> = plugins.keys().collect();
        names.sort();
        let applied = applied_plugin_migrations(conn).await?;
        let plugins = names
            .into_iter()
            .map(|name| plugin_report(name, &plugins[name].0, applied.get(name)))
            .collect();
        Ok(Self {
            release,
            kernel,
            plugins,
        })
    }

    /// Migrations not yet applied, kernel and plugin.
    pub fn pending(&self) -> usize {
        self.kernel.pending.len() + self.plugins.iter().map(|p| p.pending.len()).sum::<usize>()
    }

    /// What stops this binary from using the schema at all.
    pub fn problems(&self) -> Vec<String> {
        let mut all = self.kernel.problems.clone();
        for p in &self.plugins {
            all.extend(p.problems.iter().map(|m| format!("plugin {}: {m}", p.name)));
        }
        all
    }

    /// Whether this binary can serve on the schema as it is.
    ///
    /// Nothing pending is not enough: a release without migrations is recorded
    /// by `trovato migrate` too, and with it whether it is a rollback floor.
    pub fn ready(&self) -> bool {
        self.pending() == 0
            && self.problems().is_empty()
            && self.release.as_deref().is_some_and(release::is_reached)
    }

    /// Fail when [`run`] would refuse the schema; otherwise the
    /// `trovato migrate --check` text. `deploy.sh` reads all lines but the first.
    pub fn check(&self, servers_stopped: bool) -> Result<String> {
        refuse(&self.problems())?;
        release::check(self.release.as_deref(), servers_stopped)?;
        Ok(format!(
            "This release may migrate the schema (release {}): {} migration(s) pending.\n\
             Release: {}\nPrevious release: {}\nRollback floor: {}\n",
            self.release.as_deref().unwrap_or("not recorded"),
            self.pending(),
            release::VERSION,
            release::PREVIOUS_RELEASE,
            release::ROLLBACK_FLOORS.last().unwrap_or(&"none"),
        ))
    }

    /// The `trovato migrate --status` text.
    pub fn render_status(&self) -> String {
        let mut out = String::new();
        let k = &self.kernel;
        out.push_str(&format!(
            "Kernel: {} applied, {} pending, {} unknown (applied by a newer release)\n",
            k.applied,
            k.pending.len(),
            k.unknown.len()
        ));
        for (v, d) in &k.pending {
            out.push_str(&format!("  pending  {v} {d}\n"));
        }
        for (v, d) in &k.unknown {
            out.push_str(&format!("  unknown  {v} {d}\n"));
        }
        for p in &self.plugins {
            out.push_str(&format!(
                "Plugin {}: {} applied, {} pending, {} unknown\n",
                p.name,
                p.applied,
                p.pending.len(),
                p.unknown.len()
            ));
            for m in &p.pending {
                out.push_str(&format!("  pending  {m}\n"));
            }
            for m in &p.unknown {
                out.push_str(&format!("  unknown  {m}\n"));
            }
        }
        for problem in self.problems() {
            out.push_str(&format!("Problem: {problem}\n"));
        }
        out.push_str(&format!("Pending: {}\n", self.pending()));
        out
    }

    /// The `trovato migrate --dry-run` text.
    pub fn render_dry_run(&self) -> String {
        let mut out = format!("Would apply {} migration(s):\n", self.pending());
        for (v, d) in &self.kernel.pending {
            out.push_str(&format!("  kernel {v} {d}\n"));
        }
        for p in &self.plugins {
            for m in &p.pending {
                out.push_str(&format!("  plugin {} {m}\n", p.name));
            }
        }
        for problem in self.problems() {
            out.push_str(&format!("Problem: {problem}\n"));
        }
        out
    }
}

/// Fail when a schema has any of `problems`.
fn refuse(problems: &[String]) -> Result<()> {
    if !problems.is_empty() {
        bail!(
            "the database schema cannot be migrated by this binary:\n  {}",
            problems.join("\n  ")
        );
    }
    Ok(())
}

pub(crate) async fn table_exists(conn: &mut PgConnection, table: &str) -> Result<bool> {
    Ok(
        sqlx::query_scalar::<_, bool>("SELECT to_regclass($1) IS NOT NULL")
            .bind(table)
            .fetch_one(conn)
            .await?,
    )
}

async fn kernel_report(conn: &mut PgConnection, migrator: &Migrator) -> Result<KernelReport> {
    let rows = if table_exists(conn, "_sqlx_migrations").await? {
        sqlx::query(
            "SELECT version, description, success, checksum FROM _sqlx_migrations ORDER BY version",
        )
        .fetch_all(&mut *conn)
        .await
        .context("failed to read _sqlx_migrations")?
    } else {
        Vec::new()
    };

    let mut report = KernelReport::default();
    report.problems.extend(release::below_floor(conn).await?);
    let mut applied: HashMap<i64, Vec<u8>> = HashMap::new();
    for row in &rows {
        let version: i64 = row.get("version");
        let description: String = row.get("description");
        if !row.get::<bool, _>("success") {
            report.problems.push(format!(
                "migration {version} ({description}) is marked failed (dirty); fix it by hand"
            ));
        }
        applied.insert(version, row.get("checksum"));
        if !migrator.iter().any(|m| m.version == version) {
            if is_incompatible_description(&description) {
                report.problems.push(format!(
                    "migration {version} ({description}) was applied by a newer release \
                     and is marked incompatible with this one"
                ));
            }
            report.unknown.push((version, description));
        }
    }
    for m in migrator
        .iter()
        .filter(|m| m.migration_type.is_up_migration())
    {
        match applied.get(&m.version) {
            Some(checksum) => {
                report.applied += 1;
                if checksum.as_slice() != m.checksum.as_ref() {
                    report.problems.push(format!(
                        "migration {} ({}) was edited after it was applied",
                        m.version, m.description
                    ));
                }
            }
            None => report.pending.push((m.version, m.description.to_string())),
        }
    }
    Ok(report)
}

async fn applied_plugin_migrations(
    conn: &mut PgConnection,
) -> Result<HashMap<String, HashSet<String>>> {
    let mut by_plugin: HashMap<String, HashSet<String>> = HashMap::new();
    if !table_exists(conn, "plugin_migration").await? {
        return Ok(by_plugin);
    }
    let rows = sqlx::query("SELECT plugin, migration FROM plugin_migration")
        .fetch_all(conn)
        .await
        .context("failed to read plugin_migration")?;
    for row in rows {
        by_plugin
            .entry(row.get("plugin"))
            .or_default()
            .insert(row.get("migration"));
    }
    Ok(by_plugin)
}

fn plugin_report(name: &str, info: &PluginInfo, applied: Option<&HashSet<String>>) -> PluginReport {
    let empty = HashSet::new();
    let applied = applied.unwrap_or(&empty);
    let listed: HashSet<&str> = info.migrations.files.iter().map(String::as_str).collect();
    let mut report = PluginReport {
        name: name.to_string(),
        ..Default::default()
    };
    for file in &info.migrations.files {
        if applied.contains(file) {
            report.applied += 1;
        } else {
            report.pending.push(file.clone());
        }
    }
    let mut unknown: Vec<&String> = applied
        .iter()
        .filter(|m| !listed.contains(m.as_str()))
        .collect();
    unknown.sort();
    for m in unknown {
        if is_incompatible_name(m) {
            report.problems.push(format!(
                "migration {m} was applied by a newer release and is marked incompatible with this one"
            ));
        }
        report.unknown.push(m.clone());
    }
    report
}

/// The plugins `serve` would run, and so the plugins whose migrations it needs:
/// those enabled in `plugin_status`, plus discovered plugins not yet recorded
/// there that `serve` will auto-enable. Writes nothing.
pub async fn plugins_to_migrate(
    conn: &mut PgConnection,
    path: impl Into<PluginPath>,
    disabled_plugins: &[String],
) -> Result<PluginSet> {
    let discovered = crate::plugin::PluginRuntime::discover_plugins(path).await;
    let recorded: HashMap<String, i16> = if table_exists(conn, "plugin_status").await? {
        sqlx::query("SELECT name, status FROM plugin_status")
            .fetch_all(conn)
            .await
            .context("failed to read plugin_status")?
            .into_iter()
            .map(|r| (r.get("name"), r.get("status")))
            .collect()
    } else {
        HashMap::new()
    };
    Ok(discovered
        .into_iter()
        .filter(|(name, (info, _))| match recorded.get(name) {
            Some(status) => *status == crate::plugin::status::STATUS_ENABLED,
            None => crate::plugin::gate::should_auto_enable(
                info.default_enabled,
                disabled_plugins,
                name,
            ),
        })
        .collect())
}

/// What a [`run`] applied.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    /// Kernel migrations applied.
    pub kernel: usize,
    /// Plugin migrations applied.
    pub plugins: usize,
}

/// Apply the kernel's pending migrations on the lock's connection.
///
/// Refuses, changing nothing, when the schema has a problem this binary cannot
/// fix: a dirty or edited migration, or a newer one marked incompatible.
/// Unknown newer migrations are otherwise accepted.
///
/// Each pending migration runs on its own, and one that hits `lock_timeout` is
/// tried again as the lock's [`Policy`] says.
pub async fn run_kernel(lock: &mut MigrationLock, migrator: &Migrator) -> Result<usize> {
    let report = kernel_report(lock.conn(), migrator).await?;
    refuse(&report.problems)?;
    if report.pending.is_empty() {
        return Ok(0);
    }
    // A `CREATE INDEX CONCURRENTLY` waits, by design, for every older
    // transaction, and `lock_timeout` would cancel it and leave an INVALID
    // index, so a no-transaction migration runs with the timeout cleared.
    let no_tx: HashSet<i64> = migrator
        .iter()
        .filter(|m| m.no_tx)
        .map(|m| m.version)
        .collect();
    // Our own check above has vetted every unknown migration, so sqlx's blanket
    // refusal of them is switched off.
    let mut tolerant = Migrator::with_migrations(migrator.iter().cloned().collect());
    tolerant.set_ignore_missing(true);
    for (version, description) in &report.pending {
        if no_tx.contains(version) {
            lock.apply_lock_timeout(Some(Duration::ZERO)).await?;
            info!(
                version,
                "a kernel migration runs outside a transaction, without lock_timeout"
            );
            // Nothing can time out here, so nothing watches it.
            let ran = Box::pin(run_kernel_migration(lock, &tolerant, *version)).await;
            let configured = lock.lock_timeout;
            lock.apply_lock_timeout(configured).await?;
            ran?;
        } else {
            let mut attempt = 1;
            while let Err(e) = lock
                .watch()
                .run(run_kernel_migration(lock, &tolerant, *version))
                .await
            {
                lock.retry_after(e, attempt).await?;
                attempt += 1;
            }
        }
        info!(version, description = %description, "applied kernel migration");
    }
    Ok(report.pending.len())
}

/// Apply the kernel migrations up to `version`, the next pending one.
async fn run_kernel_migration(
    lock: &mut MigrationLock,
    migrator: &Migrator,
    version: i64,
) -> Result<()> {
    // `run_direct` rather than `run`: `run` is generic over `Acquire`, which
    // on a borrowed connection makes every caller's future fail the `Send`
    // check (sqlx documents `run_direct` as the way around exactly that).
    migrator
        .run_direct(Some(version), lock.conn(), false)
        .await
        .context("failed to run kernel migrations")
}

/// Apply the pending plugin migrations of `plugins` on the lock's connection.
/// Refuses, changing nothing, when an applied plugin migration this binary
/// does not know is named incompatible. Returns the files applied, by plugin.
pub async fn run_plugins(
    lock: &mut MigrationLock,
    plugins: &PluginSet,
) -> Result<HashMap<String, Vec<String>>> {
    refuse_plugin_problems(
        lock.conn(),
        plugins
            .iter()
            .map(|(name, (info, _))| (name.as_str(), info)),
    )
    .await?;
    let results = crate::plugin::migration::run_all_pending_migrations(lock, plugins)
        .await
        .context("failed to run plugin migrations")?;
    for (plugin, files) in &results {
        info!(plugin = %plugin, count = files.len(), "applied plugin migrations");
    }
    Ok(results)
}

/// Fail, before anything is applied, when any of `plugins` has an applied
/// migration this binary does not know that is named incompatible. Every path
/// that applies plugin migrations calls this first.
pub(crate) async fn refuse_plugin_problems<'a>(
    conn: &mut PgConnection,
    plugins: impl IntoIterator<Item = (&'a str, &'a PluginInfo)>,
) -> Result<()> {
    let applied = applied_plugin_migrations(conn).await?;
    let problems: Vec<String> = plugins
        .into_iter()
        .flat_map(|(name, info)| {
            plugin_report(name, info, applied.get(name))
                .problems
                .into_iter()
                .map(move |p| format!("plugin {name}: {p}"))
        })
        .collect();
    refuse(&problems)
}

/// Kernel then plugin migrations, all under one hold of the lock, and the
/// release recorded once they are all applied.
///
/// Refuses a schema that is more than one release behind, which its servers
/// may still be running, unless `servers_stopped` ([`release::refusal`]).
pub async fn run(
    lock: &mut MigrationLock,
    migrator: &Migrator,
    path: impl Into<PluginPath>,
    disabled_plugins: &[String],
    servers_stopped: bool,
) -> Result<Applied> {
    release::check(
        release::of_schema(lock.conn()).await?.as_deref(),
        servers_stopped,
    )?;
    // Plugin problems first, so a refusal changes nothing, kernel half
    // included. (On a fresh database there is nothing applied to refuse.)
    let path = path.into();
    let before = plugins_to_migrate(lock.conn(), &path, disabled_plugins).await?;
    refuse_plugin_problems(
        lock.conn(),
        before.iter().map(|(name, (info, _))| (name.as_str(), info)),
    )
    .await?;
    let kernel = run_kernel(lock, migrator).await?;
    // Read after the kernel half: on a fresh database `plugin_status` exists
    // only now.
    let plugins = plugins_to_migrate(lock.conn(), &path, disabled_plugins).await?;
    let plugins = run_plugins(lock, &plugins)
        .await?
        .values()
        .map(Vec::len)
        .sum();
    release::record(lock.conn(), release::VERSION, release::ROLLBACK_FLOORS).await?;
    Ok(Applied { kernel, plugins })
}

/// Read the schema state on a connection of its own: no lock, no writes.
pub async fn read_report(
    database_url: &str,
    migrator: &Migrator,
    path: impl Into<PluginPath>,
    disabled_plugins: &[String],
) -> Result<Report> {
    let mut conn = PgConnection::connect(database_url)
        .await
        .context("failed to connect to PostgreSQL")?;
    let plugins = plugins_to_migrate(&mut conn, path, disabled_plugins).await?;
    let report = Report::read(&mut conn, migrator, &plugins).await;
    let _ = conn.close().await;
    report
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_blocking_query_is_shown_without_its_values() {
        for (query, shown) in [
            ("SELECT count(*) FROM thing", "SELECT count(*) FROM thing"),
            ("SELECT x2 FROM t_3", "SELECT x2 FROM t_3"),
            (
                "ALTER ROLE app PASSWORD 'hunter2'",
                "ALTER ROLE app PASSWORD ...",
            ),
            ("UPDATE t SET phone = 5551234", "UPDATE t SET phone = ..."),
            ("SELECT $q$secret$q$", "SELECT ..."),
            ("SELECT x -- secret", "SELECT x ..."),
            ("SELECT x /* secret */", "SELECT x ..."),
        ] {
            assert_eq!(super::without_values(query), shown);
        }
    }

    #[test]
    fn a_wait_is_described_by_what_holds_it() {
        assert_eq!(
            super::describe_wait(Some("thing"), 7, "SELECT x", true),
            "waiting for table thing, queued behind backend 7, which waits for it too: SELECT x"
        );
        assert_eq!(
            super::describe_wait(None, 0, "", false),
            "waiting for a lock, held by a prepared transaction"
        );
    }

    /// `AppState::new` awaits these, and every test spawns `AppState::new` on a
    /// multi-threaded runtime, so they must stay `Send`. sqlx's generic
    /// `Acquire` breaks that silently for every caller; this fails to compile
    /// instead.
    #[allow(dead_code)]
    fn migration_futures_are_send(
        pool: &'static sqlx::PgPool,
        lock: &'static mut super::MigrationLock,
    ) {
        fn assert_send<T: Send>(_: T) {}
        assert_send(crate::db::run_migrations(pool));
        assert_send(super::MigrationLock::acquire(pool));
        assert_send(super::run_kernel(lock, crate::db::migrator()));
    }

    #[allow(dead_code)]
    fn plugin_migration_futures_are_send(
        lock: &'static mut super::MigrationLock,
        plugins: &'static super::PluginSet,
    ) {
        fn assert_send<T: Send>(_: T) {}
        assert_send(super::run_plugins(lock, plugins));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn an_unknown_plugin_migration_is_a_problem_only_when_named_incompatible() {
        let info: crate::plugin::PluginInfo = toml::from_str(
            r#"
name = "p"
description = "p"
version = "1.0.0"
[migrations]
files = ["migrations/001_a.sql"]
"#,
        )
        .unwrap();
        let applied: std::collections::HashSet<String> = [
            "migrations/001_a.sql",
            "migrations/002_newer.sql",
            "migrations/003_incompatible_drop_x.sql",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let report = super::plugin_report("p", &info, Some(&applied));
        assert_eq!(report.applied, 1);
        assert!(report.pending.is_empty());
        assert_eq!(report.unknown.len(), 2, "{report:?}");
        assert_eq!(report.problems.len(), 1, "{report:?}");
        assert!(report.problems[0].contains("003_incompatible_drop_x"));

        let nothing_applied = super::plugin_report("p", &info, None);
        assert_eq!(nothing_applied.pending, vec!["migrations/001_a.sql"]);
        assert!(nothing_applied.problems.is_empty());
    }
}
