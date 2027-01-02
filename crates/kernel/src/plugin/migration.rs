//! Plugin migration runner.
//!
//! Reads SQL migration files declared in a plugin's `info.toml`, tracks
//! which have been applied in the `plugin_migration` table, and runs
//! pending migrations inside a per-plugin transaction. A file whose first line
//! is `-- no-transaction` runs outside it, on its own: an index built
//! `CONCURRENTLY` on a table that is being written.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, Row};
use tracing::{debug, info, warn};

use super::error::PluginError;
use super::info_parser::PluginInfo;

/// Get the list of already-applied migration names for a plugin.
pub async fn get_applied_migrations(
    conn: &mut PgConnection,
    plugin_name: &str,
) -> Result<Vec<String>> {
    let rows =
        sqlx::query("SELECT migration FROM plugin_migration WHERE plugin = $1 ORDER BY migration")
            .bind(plugin_name)
            .fetch_all(conn)
            .await?;

    Ok(rows.iter().map(|r| r.get("migration")).collect())
}

/// The plugins among `plugins` with a migration that has not run here.
///
/// # Errors
///
/// When the applied migrations cannot be read.
pub async fn with_pending(
    pool: &sqlx::PgPool,
    plugins: &crate::migrate::PluginSet,
) -> Result<HashSet<String>> {
    let applied: HashSet<(String, String)> =
        sqlx::query_as("SELECT plugin::text, migration::text FROM plugin_migration")
            .fetch_all(pool)
            .await
            .context("failed to read the applied plugin migrations")?
            .into_iter()
            .collect();
    Ok(plugins
        .iter()
        .filter(|(name, (info, _))| {
            info.migrations
                .files
                .iter()
                .any(|file| !applied.contains(&((*name).clone(), file.clone())))
        })
        .map(|(name, _)| name.clone())
        .collect())
}

/// Run pending migrations for a single plugin.
///
/// Reads SQL files from disk, skips already-applied ones, and runs pending
/// migrations in a single transaction, split only where a file asks to run
/// outside one (`runs_outside_a_transaction`). Records each applied
/// migration in `plugin_migration`.
///
/// Returns the list of newly applied migration names.
///
/// Takes the migration lock ([`crate::migrate::MigrationLock`]) for the run,
/// so two processes never apply the same file, and refuses, as
/// [`crate::migrate::run_plugins`] does, when a newer release applied a
/// migration of this plugin named incompatible.
pub async fn run_plugin_migrations(
    pool: &PgPool,
    plugin_name: &str,
    info: &PluginInfo,
    plugin_dir: &Path,
) -> Result<Vec<String>> {
    let mut lock = crate::migrate::MigrationLock::acquire(pool).await?;
    // On an error the lock is dropped, which closes its connection and frees it.
    crate::migrate::refuse_plugin_problems(lock.conn(), [(plugin_name, info)]).await?;
    lock.set_policy(crate::migrate::Policy::default()).await?;
    let applied = run_plugin_retrying(&mut lock, plugin_name, info, plugin_dir).await?;
    lock.release().await?;
    Ok(applied)
}

/// [`run_plugin_migrations_on`], tried again as the lock's
/// [`crate::migrate::Policy`] says when a statement hits `lock_timeout`.
async fn run_plugin_retrying(
    lock: &mut crate::migrate::MigrationLock,
    plugin_name: &str,
    info: &PluginInfo,
    plugin_dir: &Path,
) -> Result<Vec<String>> {
    let mut attempt = 1;
    loop {
        let watch = lock.watch();
        let timeout = lock.plugin_statement_timeout();
        let done = watch
            .run(run_plugin_migrations_on(
                lock.conn(),
                timeout,
                plugin_name,
                info,
                plugin_dir,
            ))
            .await;
        // After a failure too: a file may have committed what it set.
        let restored = lock.restore_session().await;
        match done {
            Ok(applied) => {
                restored?;
                return Ok(applied);
            }
            Err(e) => lock.retry_after(e, attempt).await?,
        }
        restored?;
        attempt += 1;
    }
}

/// Give each statement of `tx` from here on `timeout` to run, whatever a file
/// before set. For the session, not the transaction, so that it holds after a
/// file that commits; `MigrationLock::restore_session` ends it.
async fn limit_statements(tx: &mut PgConnection, timeout: Duration) -> Result<()> {
    // PostgreSQL's own ceiling.
    let ms = timeout.as_millis().clamp(1, i32::MAX as u128);
    sqlx::query(AssertSqlSafe(format!("SET statement_timeout = {ms}")))
        .execute(tx)
        .await?;
    Ok(())
}

/// What a migration failed with. A statement that ran out of time says which
/// setting gives it more.
fn describe(error: &sqlx::Error, timeout: Duration) -> String {
    let code = error.as_database_error().and_then(|e| e.code());
    if code.as_deref() == Some("57014") {
        return format!(
            "{error}: one statement of a plugin's migration may run for {} seconds; \
             PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS gives it more",
            timeout.as_secs()
        );
    }
    error.to_string()
}

/// Record in `plugin_migration` that `file` of `plugin` is applied.
async fn record_applied(conn: &mut PgConnection, plugin: &str, file: &str, now: i64) -> Result<()> {
    sqlx::query("INSERT INTO plugin_migration (plugin, migration, applied_at) VALUES ($1, $2, $3)")
        .bind(plugin)
        .bind(file)
        .bind(now)
        .execute(conn)
        .await?;
    Ok(())
}

/// Whether a migration file asks to run outside a transaction, as a kernel
/// migration does: by its first line.
fn runs_outside_a_transaction(sql: &str) -> bool {
    sql.starts_with("-- no-transaction")
}

/// The name of the index `sql` builds, when it is a `CREATE INDEX CONCURRENTLY`.
fn index_built_concurrently(sql: &str) -> Option<String> {
    let mut words = sql
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .flat_map(str::split_whitespace);
    let mut next_is = |word: &str| words.next().is_some_and(|w| w.eq_ignore_ascii_case(word));
    if !next_is("CREATE") {
        return None;
    }
    let mut word = words.next()?;
    if word.eq_ignore_ascii_case("UNIQUE") {
        word = words.next()?;
    }
    if !word.eq_ignore_ascii_case("INDEX") || !words.next()?.eq_ignore_ascii_case("CONCURRENTLY") {
        return None;
    }
    // Only a plain or quoted name: what is not one is left to PostgreSQL.
    let name = words.next()?;
    let plain = name.trim_matches('"');
    (!plain.is_empty()
        && !plain.eq_ignore_ascii_case("ON")
        && !plain.eq_ignore_ascii_case("IF")
        && plain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.')))
    .then(|| name.to_string())
}

/// Run `sql`, one statement that cannot run in a transaction, on its own.
///
/// `CREATE INDEX CONCURRENTLY` waits, by design, for every older transaction
/// and reads a whole table, so neither `lock_timeout` nor the time a plugin's
/// statement may take holds here: either would cancel it and leave an INVALID
/// index under its name. A build that failed anyway, or whose process ended,
/// leaves one too: the next run is refused, naming the command that drops it,
/// rather than record the file over it. An index of the name that is valid is
/// the one an earlier run built and did not come to record, and counts as built.
async fn run_outside_a_transaction(
    conn: &mut PgConnection,
    plugin: &str,
    file: &str,
    sql: String,
) -> Result<()> {
    if let Some(index) = index_built_concurrently(&sql) {
        let valid: Option<bool> = sqlx::query_scalar(
            "SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass($1)",
        )
        .bind(&index)
        .fetch_optional(&mut *conn)
        .await?;
        match valid {
            None => {}
            Some(true) => {
                info!(plugin, migration = file, %index, "an earlier run built the index");
                return Ok(());
            }
            Some(false) => {
                return Err(PluginError::MigrationFailed {
                    plugin: plugin.to_string(),
                    migration: file.to_string(),
                    details: format!(
                        "an interrupted build left the index {index} INVALID: run \
                         `DROP INDEX CONCURRENTLY {index}` on the database, then try again"
                    ),
                }
                .into());
            }
        }
    }
    let (lock_timeout, statement_timeout): (String, String) = sqlx::query_as(
        "SELECT current_setting('lock_timeout'), current_setting('statement_timeout')",
    )
    .fetch_one(&mut *conn)
    .await?;
    let set = "SELECT set_config('lock_timeout', $1, false), \
               set_config('statement_timeout', $2, false)";
    sqlx::query(set)
        .bind("0")
        .bind("0")
        .execute(&mut *conn)
        .await?;
    info!(
        plugin,
        migration = file,
        "a plugin migration runs outside a transaction, without a timeout"
    );
    let ran = sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut *conn).await;
    sqlx::query(set)
        .bind(lock_timeout)
        .bind(statement_timeout)
        .execute(&mut *conn)
        .await?;
    ran.map_err(|e| {
        let failed = PluginError::MigrationFailed {
            plugin: plugin.to_string(),
            migration: file.to_string(),
            details: e.to_string(),
        };
        anyhow::Error::new(e).context(failed)
    })?;
    Ok(())
}

/// [`run_plugin_migrations`] on a connection that already holds the lock, with
/// `timeout` for each statement.
async fn run_plugin_migrations_on(
    conn: &mut PgConnection,
    timeout: Duration,
    plugin_name: &str,
    info: &PluginInfo,
    plugin_dir: &Path,
) -> Result<Vec<String>> {
    if info.migrations.files.is_empty() {
        return Ok(Vec::new());
    }

    let applied = get_applied_migrations(conn, plugin_name).await?;
    let applied_set: HashSet<&str> = applied.iter().map(|s| s.as_str()).collect();

    // Collect pending migrations
    let pending: Vec<&str> = info
        .migrations
        .files
        .iter()
        .map(|s| s.as_str())
        .filter(|f| !applied_set.contains(*f))
        .collect();

    if pending.is_empty() {
        debug!(plugin = plugin_name, "no pending migrations");
        // The tables it declares per site, on every start: a release that
        // adds a declaration to a plugin with no new migration still gets
        // its tables made per site.
        if !super::site_tables::declared(info).is_empty() {
            let mut tx = conn.begin().await?;
            limit_statements(&mut tx, timeout).await?;
            let changed =
                super::site_tables::make_per_site(&mut tx, plugin_name, info, plugin_dir).await?;
            tx.commit().await?;
            if changed {
                crate::host::table_shape::forget_all();
            }
        }
        return Ok(Vec::new());
    }

    info!(
        plugin = plugin_name,
        count = pending.len(),
        "running pending migrations"
    );

    // Run all pending migrations in a single transaction (atomic per plugin).
    // A file that runs outside one splits it: what came before is committed
    // and recorded first, so a run that fails there goes on from that file.
    let mut tx = conn.begin().await?;
    let now = chrono::Utc::now().timestamp();
    let mut newly_applied = Vec::new();

    for migration_file in &pending {
        let sql_path = plugin_dir.join(migration_file);

        if !sql_path.exists() {
            return Err(PluginError::MigrationFileNotFound {
                plugin: plugin_name.to_string(),
                path: sql_path.display().to_string(),
            }
            .into());
        }

        let sql = std::fs::read_to_string(&sql_path).map_err(|e| PluginError::MigrationFailed {
            plugin: plugin_name.to_string(),
            migration: migration_file.to_string(),
            details: format!("failed to read file: {e}"),
        })?;

        debug!(
            plugin = plugin_name,
            migration = migration_file,
            "executing migration"
        );

        if runs_outside_a_transaction(&sql) {
            tx.commit().await?;
            run_outside_a_transaction(conn, plugin_name, migration_file, sql).await?;
            record_applied(conn, plugin_name, migration_file, now).await?;
            tx = conn.begin().await?;
            newly_applied.push(migration_file.to_string());
            continue;
        }

        limit_statements(&mut tx, timeout).await?;
        // Use raw_sql instead of query() because migration files contain
        // multiple SQL statements. query() uses prepared statements which
        // only support a single statement per call.
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                let failed = PluginError::MigrationFailed {
                    plugin: plugin_name.to_string(),
                    migration: migration_file.to_string(),
                    details: describe(&e, timeout),
                };
                // Keep the database error as the source: a retry looks for a lock timeout in it.
                anyhow::Error::new(e).context(failed)
            })?;

        record_applied(&mut tx, plugin_name, migration_file, now).await?;

        newly_applied.push(migration_file.to_string());
    }

    // After the plugin's own migrations, in their transaction: the tables it
    // declares per site get `tenant_id` and per site unique keys (BG54a).
    limit_statements(&mut tx, timeout).await?;
    super::site_tables::make_per_site(&mut tx, plugin_name, info, plugin_dir).await?;

    tx.commit().await?;
    crate::host::table_shape::forget_all();

    info!(
        plugin = plugin_name,
        applied = newly_applied.len(),
        "migrations complete"
    );

    Ok(newly_applied)
}

/// Resolve migration order across all plugins using dependency graph.
///
/// Uses Kahn's algorithm, ordering by `migrations.depends_on` merged with
/// plugin `dependencies`.
///
/// # Panics
///
/// Panics if a plugin key is missing from the `in_degree` map. This cannot
/// happen because every key from `plugins` is inserted during initialization
/// before the graph-building loop.
pub fn resolve_migration_order(plugins: &HashMap<String, PluginInfo>) -> Result<Vec<String>> {
    // Build combined dependency graph: for migration ordering, a plugin's
    // migration depends on both its `dependencies` and `migrations.depends_on`.
    let mut in_degree: HashMap<&str, usize> = HashMap::new();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();

    for name in plugins.keys() {
        in_degree.insert(name, 0);
        dependents.entry(name.as_str()).or_default();
    }

    for (name, info) in plugins {
        // Combine plugin dependencies and migration depends_on.
        // Both are hard errors if the referenced plugin is not in the set —
        // this matches resolve_load_order behavior in dependency.rs.
        let mut all_deps: HashSet<&str> = HashSet::new();
        for dep in &info.dependencies {
            if !plugins.contains_key(dep) {
                bail!("plugin '{name}': depends on '{dep}' which is not in the enabled plugin set");
            }
            all_deps.insert(dep);
        }
        for dep in &info.migrations.depends_on {
            if !plugins.contains_key(dep) {
                bail!("plugin '{name}': migration depends_on '{dep}' which is not available");
            }
            all_deps.insert(dep);
        }

        for dep in all_deps {
            // Key guaranteed present: inserted in initialization loop above
            #[allow(clippy::expect_used)]
            {
                *in_degree
                    .get_mut(name.as_str())
                    .expect("plugin key missing from in_degree map") += 1;
            }
            dependents.entry(dep).or_default().push(name);
        }
    }

    // Kahn's algorithm with deterministic ordering.
    // Use a sorted BTreeSet for newly-unblocked nodes so that independent
    // plugins always appear in alphabetical order across runs.
    let mut result = Vec::with_capacity(plugins.len());
    let mut queue: VecDeque<&str> = VecDeque::new();

    // Seed with zero-in-degree nodes in sorted order
    let mut roots: Vec<&str> = in_degree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(name, _)| *name)
        .collect();
    roots.sort();
    queue.extend(roots);

    while let Some(plugin) = queue.pop_front() {
        result.push(plugin.to_string());

        if let Some(deps) = dependents.get(plugin) {
            // Collect newly-unblocked dependents and sort for determinism
            let mut newly_ready: Vec<&str> = Vec::new();
            for dependent in deps {
                // Key guaranteed present: inserted in initialization loop above
                #[allow(clippy::expect_used)]
                let degree = in_degree
                    .get_mut(*dependent)
                    .expect("dependent key missing from in_degree map");
                *degree -= 1;
                if *degree == 0 {
                    newly_ready.push(*dependent);
                }
            }
            newly_ready.sort();
            queue.extend(newly_ready);
        }
    }

    if result.len() != plugins.len() {
        let loaded: HashSet<_> = result.iter().map(|s| s.as_str()).collect();
        let in_cycle: Vec<_> = plugins
            .keys()
            .filter(|k| !loaded.contains(k.as_str()))
            .cloned()
            .collect();

        bail!(
            "circular migration dependency detected involving plugins: {}",
            in_cycle.join(", ")
        );
    }

    Ok(result)
}

/// Run all pending migrations for all plugins in dependency order.
///
/// Only through [`crate::migrate::run_plugins`], which holds the migration
/// lock: this takes neither the lock nor the incompatible check. Each plugin
/// is tried again on its own when a statement hits `lock_timeout`.
pub(crate) async fn run_all_pending_migrations(
    lock: &mut crate::migrate::MigrationLock,
    plugins: &crate::migrate::PluginSet,
) -> Result<HashMap<String, Vec<String>>> {
    // Build a PluginInfo-only map for ordering
    let info_map: HashMap<String, PluginInfo> = plugins
        .iter()
        .map(|(name, (info, _))| (name.clone(), info.clone()))
        .collect();

    let order = resolve_migration_order(&info_map)?;

    let mut results = HashMap::new();

    for plugin_name in &order {
        if let Some((info, dir)) = plugins.get(plugin_name) {
            if info.migrations.files.is_empty() {
                continue;
            }

            match run_plugin_retrying(lock, plugin_name, info, dir).await {
                Ok(applied) => {
                    if !applied.is_empty() {
                        results.insert(plugin_name.clone(), applied);
                    }
                }
                Err(e) => {
                    warn!(plugin = %plugin_name, error = %e, "migration failed");
                    return Err(e);
                }
            }
        }
    }

    Ok(results)
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::plugin::info_parser::{MigrationConfig, TapConfig};

    #[test]
    fn the_index_a_file_builds_is_read_from_it() {
        for (sql, name) in [
            (
                "-- no-transaction\n-- why\nCREATE INDEX CONCURRENTLY idx_a\n ON t (x);",
                Some("idx_a"),
            ),
            (
                "create unique index concurrently \"b\" on t (x)",
                Some("\"b\""),
            ),
            ("CREATE INDEX CONCURRENTLY ON t (x)", None),
            ("CREATE INDEX idx_a ON t (x)", None),
            ("DROP INDEX CONCURRENTLY idx_a", None),
            ("VACUUM t", None),
            ("", None),
        ] {
            assert_eq!(index_built_concurrently(sql).as_deref(), name, "{sql}");
        }
    }

    fn make_plugin(name: &str, deps: Vec<&str>, migration_deps: Vec<&str>) -> PluginInfo {
        PluginInfo {
            name: name.to_string(),
            description: format!("{name} plugin"),
            version: "1.0.0".to_string(),
            api_version: "0.2".to_string(),
            default_enabled: true,
            dependencies: deps.into_iter().map(String::from).collect(),
            taps: TapConfig::default(),
            migrations: MigrationConfig {
                files: Vec::new(),
                depends_on: migration_deps.into_iter().map(String::from).collect(),
            },
            capabilities: None,
            record_types: vec![],
            slots: Default::default(),
            config: Default::default(),
            vocabulary_owners: Vec::new(),
            item_tap_kinds: Vec::new(),
            access: Default::default(),
        }
    }

    #[test]
    fn migration_order_no_deps() {
        let mut plugins = HashMap::new();
        plugins.insert("a".to_string(), make_plugin("a", vec![], vec![]));
        plugins.insert("b".to_string(), make_plugin("b", vec![], vec![]));

        let order = resolve_migration_order(&plugins).unwrap();
        assert_eq!(order.len(), 2);
    }

    #[test]
    fn migration_order_deterministic() {
        let mut plugins = HashMap::new();
        plugins.insert("zebra".to_string(), make_plugin("zebra", vec![], vec![]));
        plugins.insert("alpha".to_string(), make_plugin("alpha", vec![], vec![]));
        plugins.insert("middle".to_string(), make_plugin("middle", vec![], vec![]));

        for _ in 0..10 {
            let order = resolve_migration_order(&plugins).unwrap();
            assert_eq!(order, vec!["alpha", "middle", "zebra"]);
        }
    }

    #[test]
    fn migration_order_respects_depends_on() {
        let mut plugins = HashMap::new();
        plugins.insert("base".to_string(), make_plugin("base", vec![], vec![]));
        plugins.insert("ext".to_string(), make_plugin("ext", vec![], vec!["base"]));

        let order = resolve_migration_order(&plugins).unwrap();
        let base_pos = order.iter().position(|x| x == "base").unwrap();
        let ext_pos = order.iter().position(|x| x == "ext").unwrap();
        assert!(base_pos < ext_pos);
    }

    #[test]
    fn migration_order_merges_plugin_deps_and_migration_deps() {
        let mut plugins = HashMap::new();
        plugins.insert("a".to_string(), make_plugin("a", vec![], vec![]));
        plugins.insert("b".to_string(), make_plugin("b", vec![], vec![]));
        // c depends on a (plugin dep) and b (migration dep)
        plugins.insert("c".to_string(), make_plugin("c", vec!["a"], vec!["b"]));

        let order = resolve_migration_order(&plugins).unwrap();
        let a_pos = order.iter().position(|x| x == "a").unwrap();
        let b_pos = order.iter().position(|x| x == "b").unwrap();
        let c_pos = order.iter().position(|x| x == "c").unwrap();

        assert!(a_pos < c_pos);
        assert!(b_pos < c_pos);
    }

    #[test]
    fn migration_order_detects_cycle() {
        let mut plugins = HashMap::new();
        plugins.insert("a".to_string(), make_plugin("a", vec![], vec!["b"]));
        plugins.insert("b".to_string(), make_plugin("b", vec![], vec!["a"]));

        let result = resolve_migration_order(&plugins);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("circular"));
    }

    #[test]
    fn migration_order_missing_migration_dep() {
        let mut plugins = HashMap::new();
        plugins.insert("a".to_string(), make_plugin("a", vec![], vec!["missing"]));

        let result = resolve_migration_order(&plugins);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("missing"));
    }

    #[test]
    fn migration_order_missing_plugin_dep_is_hard_error() {
        // Plugin "a" declares dependencies = ["missing_plugin"] but
        // missing_plugin is not in the set. This must be a hard error,
        // not silently skipped.
        let mut plugins = HashMap::new();
        plugins.insert(
            "a".to_string(),
            make_plugin("a", vec!["missing_plugin"], vec![]),
        );

        let result = resolve_migration_order(&plugins);
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("missing_plugin"),
            "error should name the missing dep: {msg}"
        );
    }
}
