//! Plugin tables declared per site (BG54a, `docs/design/hosted-tenancy.md`,
//! "Plugin storage per site").
//!
//! A plugin lists in `[capabilities] site_tables` the tables of its own whose
//! rows each belong to one site. After the plugin's migrations run, on every
//! start, [`make_per_site`] gives each such table what the kernel's per site
//! tables have: a `tenant_id` that defaults to the network tenant (so a
//! single site, and every row that was there before, is unchanged), an index
//! that leads with it, and every unique key led by it, so two sites may each
//! have a row of one key. The structured `db` host functions then filter and
//! stamp the table by the request's site on a site's own host
//! (`crate::host::db`).
//!
//! A hosted operator whose plugin ran on one site before the table was
//! declared moves the network's rows onto that site with
//! `trovato plugin site-tables <plugin> --assign <site>` ([`assign_to_site`]).

use anyhow::{Context, Result, bail};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use tracing::{info, warn};

use super::info_parser::PluginInfo;
use crate::models::tenant::DEFAULT_TENANT_ID;

/// The tables `info` declares per site.
pub fn declared(info: &PluginInfo) -> &[String] {
    info.capabilities
        .as_ref()
        .map_or(&[], |caps| caps.site_tables.as_slice())
}

/// What [`make_per_site`] changed on one table.
#[derive(Debug, Default)]
struct Changed {
    added_column: bool,
    widened: Vec<String>,
    added_index: bool,
}

/// Make every table `info` declares per site, on `conn` (the plugin
/// migration runner's transaction). Idempotent: a table that already is per
/// site is read and left alone, so this runs on every start without taking
/// a lock it does not need.
///
/// A declared table the plugin's own migrations do not create is refused:
/// the kernel changes the shape of a plugin's tables only. A declared table
/// that does not exist (a migration that creates it only when an extension
/// is there) is skipped with a warning, and stays refused on a site host,
/// since it has no `tenant_id`.
///
/// Returns whether it changed any table, so the caller, once its
/// transaction commits, forgets the table shapes the structured calls keep
/// (`crate::host::table_shape::forget_all`); a start that finds every table
/// per site already leaves them as they are.
///
/// # Errors
///
/// A declared table not created by the plugin's migrations, or a database
/// error.
pub async fn make_per_site(
    conn: &mut PgConnection,
    plugin: &str,
    info: &PluginInfo,
    plugin_dir: &std::path::Path,
) -> Result<bool> {
    let tables = declared(info);
    if tables.is_empty() {
        return Ok(false);
    }
    let mut created = std::collections::HashSet::new();
    let mut any_changed = false;
    for file in &info.migrations.files {
        if let Ok(sql) = std::fs::read_to_string(plugin_dir.join(file)) {
            created.extend(super::db_policy::extract_created_tables(&sql));
        }
    }
    for table in tables {
        if !created.contains(table) {
            bail!(
                "plugin '{plugin}' declares '{table}' in site_tables, but none of its migrations \
                 creates it: the kernel makes only a plugin's own tables per site"
            );
        }
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(table)
            .fetch_one(&mut *conn)
            .await?;
        if !exists {
            warn!(
                plugin,
                table, "a table declared per site does not exist; it stays refused on a site host"
            );
            continue;
        }
        let changed = make_table_per_site(conn, table)
            .await
            .with_context(|| format!("failed to make {plugin}'s table '{table}' per site"))?;
        if changed.added_column || changed.added_index || !changed.widened.is_empty() {
            any_changed = true;
            info!(
                plugin,
                table,
                added_tenant_id = changed.added_column,
                added_index = changed.added_index,
                widened = ?changed.widened,
                "made a plugin table per site"
            );
        }
    }
    Ok(any_changed)
}

/// [`make_per_site`] for one table that exists. `table` is a declared
/// table name, a checked identifier ([`PluginInfo`] validation), which is
/// what lets it into the DDL; everything else the DDL names is built by the
/// server from its own catalog with `format('%I')`.
async fn make_table_per_site(conn: &mut PgConnection, table: &str) -> Result<Changed> {
    let mut changed = Changed::default();

    let has_column: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass($1) AND attname = 'tenant_id' AND NOT attisdropped)",
    )
    .bind(table)
    .fetch_one(&mut *conn)
    .await?;
    if !has_column {
        sqlx::raw_sql(AssertSqlSafe(format!(
            "ALTER TABLE {table} ADD COLUMN tenant_id UUID NOT NULL DEFAULT '{DEFAULT_TENANT_ID}'"
        )))
        .execute(&mut *conn)
        .await?;
        changed.added_column = true;
    }

    // Every unique key that does not include tenant_id among its key
    // columns (a column an index only INCLUDEs makes nothing unique), rebuilt
    // leading with it. A primary key is the row's identity and is left as it is, as is a
    // unique key a foreign key depends on (logged: rebuilding it would drop
    // the foreign key).
    let widen: Vec<(String, Option<String>)> = sqlx::query_as(
        "WITH t AS (SELECT to_regclass($1) AS oid), \
              tenant AS (SELECT a.attnum FROM pg_attribute a, t \
                         WHERE a.attrelid = t.oid AND a.attname = 'tenant_id') \
         SELECT name, ddl FROM ( \
           SELECT c.conname::text AS name, \
                  CASE WHEN EXISTS (SELECT 1 FROM pg_constraint f \
                                    WHERE f.contype = 'f' AND f.conindid = c.conindid) \
                       THEN NULL \
                       ELSE format('ALTER TABLE %s DROP CONSTRAINT %I, ADD CONSTRAINT %I %s', \
                                   c.conrelid::regclass, c.conname, c.conname, \
                                   regexp_replace(pg_get_constraintdef(c.oid), '\\(', '(tenant_id, ')) \
                  END AS ddl \
           FROM pg_constraint c, t, tenant \
           WHERE c.conrelid = t.oid AND c.contype = 'u' AND NOT tenant.attnum = ANY (c.conkey) \
           UNION ALL \
           SELECT ic.relname::text, \
                  CASE WHEN EXISTS (SELECT 1 FROM pg_constraint f \
                                    WHERE f.contype = 'f' AND f.conindid = i.indexrelid) \
                       THEN NULL \
                       ELSE format('DROP INDEX %s; %s', i.indexrelid::regclass, \
                                   regexp_replace(pg_get_indexdef(i.indexrelid), \
                                                  ' USING (\\w+) \\(', ' USING \\1 (tenant_id, ')) \
                  END \
           FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid, t, tenant \
           WHERE i.indrelid = t.oid AND i.indisunique AND NOT i.indisprimary \
             AND NOT tenant.attnum = ANY ((i.indkey::int2[])[0:i.indnkeyatts - 1]) \
             AND NOT EXISTS (SELECT 1 FROM pg_constraint c WHERE c.conindid = i.indexrelid) \
         ) keys ORDER BY name",
    )
    .bind(table)
    .fetch_all(&mut *conn)
    .await?;
    for (name, ddl) in widen {
        let Some(ddl) = ddl else {
            warn!(
                table,
                key = %name,
                "a unique key a foreign key depends on stays as it is; it is not per site"
            );
            continue;
        };
        sqlx::raw_sql(AssertSqlSafe(ddl))
            .execute(&mut *conn)
            .await
            .with_context(|| format!("failed to widen the unique key '{name}' on '{table}'"))?;
        changed.widened.push(name);
    }

    // An index that leads with tenant_id, unless a key above already does.
    let has_index: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_index i JOIN pg_attribute a \
           ON a.attrelid = i.indrelid AND a.attnum = i.indkey[0] \
         WHERE i.indrelid = to_regclass($1) AND a.attname = 'tenant_id')",
    )
    .bind(table)
    .fetch_one(&mut *conn)
    .await?;
    if !has_index {
        sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE INDEX IF NOT EXISTS {table}_tenant_id_idx ON {table} (tenant_id)"
        )))
        .execute(&mut *conn)
        .await?;
        changed.added_index = true;
    }
    Ok(changed)
}

/// How many rows of one declared table the backfill moved, or would move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignedRows {
    /// The declared table.
    pub table: String,
    /// Its rows that held the network tenant.
    pub rows: u64,
}

/// `trovato plugin site-tables <plugin> --assign <site>`: put every row of
/// the plugin's declared tables that holds the network tenant on the site
/// `machine_name`, in one transaction, and say how many per table. With
/// `dry_run` the rows are counted and nothing is written.
///
/// Refused unless the plugin is `operator_assigned` and enabled on exactly
/// that site by the operator: only then are all its rows that site's. A
/// table whose trigger stores each row's site itself (a book's pages take
/// their item's) keeps what the trigger stores, and such a row is not
/// counted as moved.
///
/// # Errors
///
/// No such site, a plugin not assigned to exactly that site, a plugin that
/// declares no table per site, or a database error (a row whose key the
/// site already holds, say), in which case nothing is written.
pub async fn assign_to_site(
    pool: &PgPool,
    info: &PluginInfo,
    machine_name: &str,
    dry_run: bool,
) -> Result<Vec<AssignedRows>> {
    let plugin = info.name.as_str();
    let tables = declared(info);
    if tables.is_empty() {
        bail!("plugin '{plugin}' declares no table per site (site_tables)");
    }
    if let Some(table) = tables
        .iter()
        .find(|t| crate::tenant_scope::READ_ONLY_ON_A_SITE.contains(&t.as_str()))
    {
        bail!(
            "the kernel records the site of each row of '{table}': what the main site's own \
             rows say was done there stays there"
        );
    }
    let site = crate::services::site_roles::find_site(pool, machine_name).await?;

    let mut tx = pool.begin().await?;
    // Held exclusively until the commit: an operator's switch of the plugin
    // on another site, or a policy change, takes this row too, so none lands
    // while the rows move.
    let policy: Option<String> =
        sqlx::query_scalar("SELECT policy FROM plugin_site_policy WHERE plugin = $1 FOR UPDATE")
            .bind(plugin)
            .fetch_optional(&mut *tx)
            .await?;
    let assigned = super::site_plugins::SitePolicy::OperatorAssigned.as_str();
    if policy.as_deref() != Some(assigned) {
        bail!(
            "plugin '{plugin}' is {}, not {assigned}: only a plugin the operator assigned to one \
             site has all its rows on that site (`trovato plugin policy {plugin} {assigned}`)",
            policy.as_deref().unwrap_or("required")
        );
    }
    // An operator assigned plugin runs where the operator's own rows enable
    // it; a row a site's member set is kept across a policy change but runs
    // nothing (`site_plugins`).
    let sites: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT tenant_id FROM plugin_tenant \
         WHERE plugin = $1 AND enabled AND set_by = 'operator' ORDER BY tenant_id FOR SHARE",
    )
    .bind(plugin)
    .fetch_all(&mut *tx)
    .await?;
    if sites != [site.id] {
        bail!(
            "plugin '{plugin}' runs on {} site(s), not on '{machine_name}' alone: its rows are \
             not all that site's",
            sites.len()
        );
    }

    // Each row is moved, and counted only when it holds the site afterwards:
    // a table whose trigger stores each row's item's site keeps a row of a
    // network item on the network. A dry run moves them the same way and
    // rolls back, so it counts exactly what the run would move.
    let mut moved = Vec::with_capacity(tables.len());
    for table in tables {
        let landed: Vec<bool> = sqlx::query_scalar(AssertSqlSafe(format!(
            "UPDATE {table} SET tenant_id = $1 WHERE tenant_id = $2 RETURNING tenant_id = $1"
        )))
        .bind(site.id)
        .bind(DEFAULT_TENANT_ID)
        .fetch_all(&mut *tx)
        .await
        .with_context(|| format!("failed to move the network's rows of '{table}'"))?;
        moved.push(AssignedRows {
            table: table.clone(),
            rows: landed.iter().filter(|landed| **landed).count() as u64,
        });
    }
    if dry_run {
        tx.rollback().await?;
    } else {
        tx.commit().await?;
        info!(plugin, site = %machine_name, moved = ?moved, "assigned a plugin's rows to a site");
    }
    Ok(moved)
}
