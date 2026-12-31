//! Plugin status tracking.
//!
//! Manages the `plugin_status` table which tracks which plugins are installed,
//! their version, and whether they are enabled or disabled.

use anyhow::Result;
use sqlx::{FromRow, PgPool, Row};

/// Status values for plugins.
pub const STATUS_DISABLED: i16 = 0;
pub const STATUS_ENABLED: i16 = 1;

/// A row from the `plugin_status` table.
#[derive(Debug, Clone, FromRow)]
pub struct PluginStatus {
    pub name: String,
    pub status: i16,
    pub version: String,
    pub installed_at: i64,
    pub updated_at: i64,
    /// Whether its `tap_install` has run: set at its first enable, cleared
    /// when it is uninstalled. A disabled plugin with this set has something
    /// to uninstall.
    pub tap_install_called: bool,
}

/// Get all plugin statuses.
pub async fn get_all_statuses(pool: &PgPool) -> Result<Vec<PluginStatus>> {
    let rows = sqlx::query_as::<_, PluginStatus>(
        "SELECT name, status, version, installed_at, updated_at, tap_install_called \
         FROM plugin_status ORDER BY name",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows)
}

/// Whether the named plugin has a status row marking it disabled.
pub async fn is_disabled(pool: &PgPool, name: &str) -> Result<bool> {
    let status = sqlx::query_scalar::<_, i16>("SELECT status FROM plugin_status WHERE name = $1")
        .bind(name)
        .fetch_optional(pool)
        .await?;
    Ok(status == Some(STATUS_DISABLED))
}

/// Get names of all enabled plugins.
pub async fn get_enabled_names(pool: &PgPool) -> Result<Vec<String>> {
    let rows = sqlx::query("SELECT name FROM plugin_status WHERE status = $1 ORDER BY name")
        .bind(STATUS_ENABLED)
        .fetch_all(pool)
        .await?;

    Ok(rows.iter().map(|r| r.get("name")).collect())
}

/// Check if a plugin is installed (has a row in plugin_status).
pub async fn is_installed(pool: &PgPool, name: &str) -> Result<bool> {
    let row = sqlx::query("SELECT COUNT(*) as cnt FROM plugin_status WHERE name = $1")
        .bind(name)
        .fetch_one(pool)
        .await?;

    let count: i64 = row.get("cnt");
    Ok(count > 0)
}

///// Install a plugin: insert into plugin_status with status=enabled.
///
/// On conflict (re-install), also sets status to enabled and updates the version.
pub async fn install_plugin(pool: &PgPool, name: &str, version: &str) -> Result<()> {
    let now = chrono::Utc::now().timestamp();

    sqlx::query(
        "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (name) DO UPDATE SET status = $2, version = $3, updated_at = $5",
    )
    .bind(name)
    .bind(STATUS_ENABLED)
    .bind(version)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;

    Ok(())
}

/// Set a plugin's status (enable/disable).
pub async fn set_status(pool: &PgPool, name: &str, status: i16) -> Result<bool> {
    let now = chrono::Utc::now().timestamp();

    let result =
        sqlx::query("UPDATE plugin_status SET status = $1, updated_at = $2 WHERE name = $3")
            .bind(status)
            .bind(now)
            .bind(name)
            .execute(pool)
            .await?;

    Ok(result.rows_affected() > 0)
}

/// Record the version of a plugin's files, leaving its status as it is.
pub async fn set_version(pool: &PgPool, name: &str, version: &str) -> Result<()> {
    sqlx::query("UPDATE plugin_status SET version = $1, updated_at = $2 WHERE name = $3")
        .bind(version)
        .bind(chrono::Utc::now().timestamp())
        .bind(name)
        .execute(pool)
        .await?;
    Ok(())
}

/// Return names of enabled plugins whose `tap_install` has not been called yet.
///
/// Used at server startup to dispatch `tap_install` for newly-installed plugins
/// before the first request is served.
pub async fn get_pending_tap_install(pool: &PgPool) -> Result<Vec<String>> {
    let rows = sqlx::query(
        "SELECT name FROM plugin_status \
         WHERE status = $1 AND tap_install_called = FALSE \
         ORDER BY name",
    )
    .bind(STATUS_ENABLED)
    .fetch_all(pool)
    .await?;

    Ok(rows.iter().map(|r| r.get("name")).collect())
}

/// Whether the plugin's `tap_install` has run (been claimed): `false` for a
/// plugin never enabled since it was installed or uninstalled, or with no row.
pub async fn tap_install_called(pool: &PgPool, name: &str) -> Result<bool> {
    let called = sqlx::query_scalar::<_, bool>(
        "SELECT tap_install_called FROM plugin_status WHERE name = $1",
    )
    .bind(name)
    .fetch_optional(pool)
    .await?;
    Ok(called.unwrap_or(false))
}

/// Claim a plugin's `tap_install` before dispatching it.
///
/// Marks it called and returns `true` only if it was still pending, in one
/// statement, so when several servers start at once exactly one of them runs
/// each plugin's `tap_install`. The others get `false` and skip it.
///
/// The claim is kept even if the dispatch then fails: to run it again, set
/// `tap_install_called = FALSE` in `plugin_status` and restart.
pub async fn claim_tap_install(pool: &PgPool, name: &str) -> Result<bool> {
    let claimed = sqlx::query(
        "UPDATE plugin_status SET tap_install_called = TRUE, updated_at = $1 \
         WHERE name = $2 AND status = $3 AND tap_install_called = FALSE \
         RETURNING name",
    )
    .bind(chrono::Utc::now().timestamp())
    .bind(name)
    .bind(STATUS_ENABLED)
    .fetch_optional(pool)
    .await?;
    Ok(claimed.is_some())
}

/// Auto-install any plugins found on disk but not yet in the plugin_status table.
///
/// Each triple is (name, version, should_enable). New plugins are inserted with
/// the appropriate status. `ON CONFLICT DO NOTHING` is preserved so existing
/// installs are never touched.
pub async fn auto_install_new_plugins(
    pool: &PgPool,
    discovered: &[(&str, &str, bool)],
) -> Result<u64> {
    let now = chrono::Utc::now().timestamp();
    let mut count = 0u64;

    for &(name, version, should_enable) in discovered {
        let status = if should_enable {
            STATUS_ENABLED
        } else {
            STATUS_DISABLED
        };

        let result = sqlx::query(
            "INSERT INTO plugin_status (name, status, version, installed_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (name) DO NOTHING",
        )
        .bind(name)
        .bind(status)
        .bind(version)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await?;

        count += result.rows_affected();
    }

    Ok(count)
}

/// Store whether each plugin guards fields (`field_guards`), leaving a row
/// that already says so untouched. One statement, and no write on a start that
/// changes nothing.
pub async fn record_guards(
    pool: &PgPool,
    guards: &std::collections::BTreeMap<&str, bool>,
) -> Result<()> {
    if guards.is_empty() {
        return Ok(());
    }
    let (names, values): (Vec<&str>, Vec<bool>) = guards.iter().map(|(n, g)| (*n, *g)).unzip();
    sqlx::query(
        "UPDATE plugin_status p SET guards_fields = g.guards \
         FROM unnest($1::text[], $2::bool[]) AS g(name, guards) \
         WHERE p.name = g.name AND p.guards_fields IS DISTINCT FROM g.guards",
    )
    .bind(names)
    .bind(values)
    .execute(pool)
    .await?;
    Ok(())
}

/// Whether each of `names` guarded fields the last time it loaded; a plugin
/// that has not loaded since this is stored is absent.
pub async fn guard_records(
    pool: &PgPool,
    names: &[&String],
) -> Result<std::collections::HashMap<String, bool>> {
    let names: Vec<&str> = names.iter().map(|n| n.as_str()).collect();
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT name, guards_fields FROM plugin_status \
         WHERE name = ANY($1) AND guards_fields IS NOT NULL",
    )
    .bind(names)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}
