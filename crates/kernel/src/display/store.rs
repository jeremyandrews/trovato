//! Stored lens configurations: the `lens_config` table, and the registry
//! every render reads them from without a query.
//!
//! The registry is loaded at startup and reloaded on every server when one
//! changes, through the `Lenses` cache generation, as text formats are. A
//! row that no longer parses is disabled with an error in the log and the
//! type draws through its generated default: a broken configuration never
//! stops a server starting or a page drawing.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, RwLock};

use anyhow::{Context as _, Result};
use sqlx::PgPool;
use trovato_sdk::types::FieldDefinition;

use super::lens::{self, LensConfig, LensError, ResolvedLens};
use crate::cache::reload::ReloadOrder;

/// One stored configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredLens {
    /// The item type.
    pub item_type: String,
    /// The lens.
    pub lens: String,
    /// The configuration.
    pub config: LensConfig,
    /// When it last changed, Unix seconds: its version.
    pub changed: i64,
}

impl StoredLens {
    /// The config entity id, `<item_type>.<lens>`.
    pub fn id(&self) -> String {
        format!("{}.{}", self.item_type, self.lens)
    }
}

type Registry = HashMap<(String, String), StoredLens>;

#[cfg(test)]
thread_local! {
    /// How many times this thread enumerated the registry's lens names.
    pub(crate) static NAME_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

static REGISTRY: LazyLock<RwLock<Arc<Registry>>> =
    LazyLock::new(|| RwLock::new(Arc::new(Registry::new())));

fn snapshot() -> Arc<Registry> {
    match REGISTRY.read() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

fn registry_of(rows: Vec<StoredLens>) -> Arc<Registry> {
    Arc::new(
        rows.into_iter()
            .map(|r| ((r.item_type.clone(), r.lens.clone()), r))
            .collect(),
    )
}

/// Put `next` in, and hand back what it replaces.
fn replace(next: Arc<Registry>) -> Arc<Registry> {
    let mut held = match REGISTRY.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    std::mem::replace(&mut *held, next)
}

/// The configuration `item_type` draws `lens` with: the stored one, read
/// leniently against the type's current `fields`; else the preset the
/// plugin declaring the type ships ([`super::plugin_defs::preset`]), read
/// the same way; else the generated default. A site's saved configuration
/// always wins over a preset, and a preset is never written to the table,
/// so enabling, upgrading or reinstalling its plugin never replaces one.
pub fn resolve(item_type: &str, lens_name: &str, fields: &[FieldDefinition]) -> ResolvedLens {
    match snapshot().get(&(item_type.to_string(), lens_name.to_string())) {
        Some(stored) => ResolvedLens {
            lens: lens_name.to_string(),
            config: lens::read_lenient(item_type, lens_name, stored.config.clone(), fields),
            generated: false,
            version: stored.changed,
        },
        None => match super::plugin_defs::preset(item_type, lens_name) {
            Some(preset) => ResolvedLens {
                lens: lens_name.to_string(),
                config: lens::read_lenient(item_type, lens_name, preset.clone(), fields),
                generated: false,
                version: 0,
            },
            None => ResolvedLens::generated(lens_name, fields),
        },
    }
}

/// The version of the stored configuration of `lens` for `item_type`, its
/// change time; 0 when the type draws the generated default.
pub fn stored_version(item_type: &str, lens_name: &str) -> i64 {
    snapshot()
        .get(&(item_type.to_string(), lens_name.to_string()))
        .map_or(0, |stored| stored.changed)
}

/// Every lens name some stored configuration uses: the names site builders
/// added, beside the kernel's.
pub fn stored_lens_names() -> std::collections::BTreeSet<String> {
    #[cfg(test)]
    NAME_READS.with(|n| n.set(n.get() + 1));
    snapshot().keys().map(|(_, lens)| lens.clone()).collect()
}

/// Every stored configuration for `item_type`, by lens.
pub fn stored_for_type(item_type: &str) -> Vec<StoredLens> {
    let mut rows: Vec<StoredLens> = snapshot()
        .values()
        .filter(|r| r.item_type == item_type)
        .cloned()
        .collect();
    rows.sort_by(|a, b| a.lens.cmp(&b.lens));
    rows
}

#[derive(sqlx::FromRow)]
struct Row {
    item_type: String,
    lens: String,
    config: serde_json::Value,
    changed: i64,
}

/// A stored row as this release reads it; `None`, with an error naming it,
/// when its configuration no longer parses.
fn parse(row: Row) -> Option<StoredLens> {
    match serde_json::from_value::<LensConfig>(row.config) {
        Ok(config) => Some(StoredLens {
            item_type: row.item_type,
            lens: row.lens,
            config,
            changed: row.changed,
        }),
        Err(e) => {
            tracing::error!(
                lens = %format!("lens.{}.{}", row.item_type, row.lens),
                error = %e,
                "stored lens configuration does not parse; disabled, the type draws its default"
            );
            None
        }
    }
}

/// Every stored configuration, by type and lens. A row whose configuration
/// no longer parses is left out with an error naming it.
pub async fn list(pool: &PgPool) -> Result<Vec<StoredLens>> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT item_type, lens, config, changed FROM lens_config ORDER BY item_type, lens",
    )
    .fetch_all(pool)
    .await
    .context("failed to list lens configurations")?;
    Ok(rows.into_iter().filter_map(parse).collect())
}

/// One stored configuration, read by its key.
pub async fn find(pool: &PgPool, item_type: &str, lens_name: &str) -> Result<Option<StoredLens>> {
    let row: Option<Row> = sqlx::query_as(
        "SELECT item_type, lens, config, changed FROM lens_config WHERE item_type = $1 AND lens = $2",
    )
    .bind(item_type)
    .bind(lens_name)
    .fetch_optional(pool)
    .await
    .context("failed to read the lens configuration")?;
    Ok(row.and_then(parse))
}

/// Load the stored configurations into the registry. A database the
/// migration has not reached yet loads none. Of two reloads at once the one
/// begun last wins.
pub async fn reload(pool: &PgPool) -> Result<()> {
    static ORDER: ReloadOrder = ReloadOrder::new();
    let read = async { Ok(registry_of(list(pool).await?)) };
    ORDER.run(read, replace).await
}

/// Save `config` as `lens` of `item_type`, whose fields are `fields`, after
/// validating it strictly ([`lens::validate`]); every refusal at once.
pub async fn save(
    pool: &PgPool,
    item_type: &str,
    lens_name: &str,
    config: &LensConfig,
    fields: &[FieldDefinition],
) -> Result<std::result::Result<(), Vec<LensError>>> {
    let errors = lens::validate(lens_name, config, fields);
    if !errors.is_empty() {
        return Ok(Err(errors));
    }
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO lens_config (item_type, lens, config, changed) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (item_type, lens) DO UPDATE SET config = EXCLUDED.config, \
         changed = GREATEST(EXCLUDED.changed, lens_config.changed + 1)",
    )
    .bind(item_type)
    .bind(lens_name)
    .bind(serde_json::to_value(config).context("failed to serialise the lens configuration")?)
    .bind(now)
    .execute(pool)
    .await
    .context("failed to save the lens configuration")?;
    changed(pool, item_type, lens_name).await;
    Ok(Ok(()))
}

/// Delete the configuration of `lens` for `item_type`; the type draws its
/// generated default again. Whether there was one.
pub async fn delete(pool: &PgPool, item_type: &str, lens_name: &str) -> Result<bool> {
    let done = sqlx::query("DELETE FROM lens_config WHERE item_type = $1 AND lens = $2")
        .bind(item_type)
        .bind(lens_name)
        .execute(pool)
        .await
        .context("failed to delete the lens configuration")?;
    if done.rows_affected() > 0 {
        changed(pool, item_type, lens_name).await;
    }
    Ok(done.rows_affected() > 0)
}

/// Make every server draw the change: reload here, bump the generation the
/// others watch, and purge the pages drawn with this lens, and only those.
async fn changed(pool: &PgPool, item_type: &str, lens_name: &str) {
    if let Err(e) = reload(pool).await {
        tracing::warn!(error = %e, "failed to reload lens configurations after a change");
    }
    crate::cache::generation::bump(crate::cache::generation::CacheKind::Lenses);
    crate::edge_cache::purge([super::plan::lens_tag(item_type, lens_name)]);
}

/// Split a config entity id, `<item_type>.<lens>`.
pub fn split_id(id: &str) -> Option<(&str, &str)> {
    let (item_type, lens_name) = id.rsplit_once('.')?;
    (!item_type.is_empty() && lens::is_lens_name(lens_name)).then_some((item_type, lens_name))
}
