//! Stored lens configurations: the two tables, and the registry every render
//! reads them from without a query.
//!
//! `site_lens_config` holds the lenses each site has of its own, the main site
//! included, and `lens_config` those a plugin's migration ships. A site draws a
//! type through its own lens of the name, else the shipped one, and changes only
//! its own (hosted tenancy part S11, `docs/design/hosted-tenancy.md`, "What S11
//! built"); every function here is about the request's site
//! ([`crate::tenant_scope::write_tenant`]) unless it is given one.
//!
//! The registry holds the shipped lenses once and each site's own beside them.
//! It is loaded at startup, and reloaded on every server when one changes,
//! through the `Lenses` cache generation: for one site's change that site's
//! lenses alone. A row that no longer parses is disabled with an error in the log and the
//! type draws through its generated default: a broken configuration never
//! stops a server starting or a page drawing.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, RwLock};

use anyhow::{Context as _, Result};
use sqlx::PgPool;
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use super::lens::{self, LensConfig, LensError, ResolvedLens};
use crate::tenant_scope::write_tenant;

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

/// What an audit row calls a lens, whose id is `<item type>.<lens>`.
pub const AUDIT_ENTITY: &str = "lens";

/// Lenses by item type and name.
type Lenses = HashMap<(String, String), StoredLens>;

#[derive(Debug, Clone, Default)]
struct Registry {
    /// What the plugins ship.
    shipped: Arc<Lenses>,
    /// Every lens name `lens_config` holds, a row an operator had set before each
    /// site had its own among them: a setting may still name one.
    names: Arc<BTreeSet<String>>,
    /// Each site's own; a site with none has no entry.
    own: HashMap<Uuid, Arc<Lenses>>,
}

impl Registry {
    /// The lens `site` draws `item_type` with under the name `lens`, if any is
    /// stored for it.
    fn get(&self, site: Uuid, item_type: &str, lens: &str) -> Option<&StoredLens> {
        let key = (item_type.to_string(), lens.to_string());
        self.own
            .get(&site)
            .and_then(|own| own.get(&key))
            .or_else(|| self.shipped.get(&key))
    }
}

#[cfg(test)]
thread_local! {
    /// How many times this thread enumerated the registry's lens names.
    pub(crate) static NAME_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

static REGISTRY: LazyLock<RwLock<Arc<Registry>>> =
    LazyLock::new(|| RwLock::new(Arc::new(Registry::default())));

fn snapshot() -> Arc<Registry> {
    match REGISTRY.read() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

fn by_name(lenses: impl IntoIterator<Item = StoredLens>) -> Lenses {
    lenses
        .into_iter()
        .map(|l| ((l.item_type.clone(), l.lens.clone()), l))
        .collect()
}

/// Change the registry with `change`.
fn update(change: impl FnOnce(&mut Registry)) {
    let mut held = match REGISTRY.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    change(Arc::make_mut(&mut held));
}

/// The configuration `item_type` draws `lens` with on the request's site: see
/// [`resolve_for`].
pub fn resolve(item_type: &str, lens_name: &str, fields: &[FieldDefinition]) -> ResolvedLens {
    resolve_for(write_tenant(), item_type, lens_name, fields)
}

/// The configuration `site` draws `item_type` with under `lens`, for a job that
/// runs for every site: the stored one, its own before the shipped, read
/// leniently against the type's current `fields`; else the preset the
/// plugin declaring the type ships ([`super::plugin_defs::preset`]), read
/// the same way; else the generated default. A site's saved configuration
/// always wins over a preset, and a preset is never written to the table,
/// so enabling, upgrading or reinstalling its plugin never replaces one.
pub fn resolve_for(
    site: Uuid,
    item_type: &str,
    lens_name: &str,
    fields: &[FieldDefinition],
) -> ResolvedLens {
    match snapshot().get(site, item_type, lens_name) {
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
        .get(write_tenant(), item_type, lens_name)
        .map_or(0, |stored| stored.changed)
}

/// Every lens name a stored configuration the request's site may read uses: the
/// names site builders added, beside the kernel's.
pub fn stored_lens_names() -> BTreeSet<String> {
    #[cfg(test)]
    NAME_READS.with(|n| n.set(n.get() + 1));
    let held = snapshot();
    let own = held.own.get(&write_tenant());
    held.names
        .iter()
        .chain(own.into_iter().flat_map(|own| own.keys().map(|(_, l)| l)))
        .cloned()
        .collect()
}

/// Every lens name of a configuration the request's site draws with: a shipped
/// one's, or its own.
pub fn drawn_lens_names() -> BTreeSet<String> {
    let held = snapshot();
    let own = held.own.get(&write_tenant());
    held.shipped
        .keys()
        .chain(own.into_iter().flat_map(|own| own.keys()))
        .map(|(_, lens)| lens.clone())
        .collect()
}

/// Every stored configuration the request's site draws `item_type` with, by
/// lens.
pub fn stored_for_type(item_type: &str) -> Vec<StoredLens> {
    let held = snapshot();
    let mut lenses: Lenses = held.shipped.as_ref().clone();
    if let Some(own) = held.own.get(&write_tenant()) {
        lenses.extend(own.iter().map(|(key, lens)| (key.clone(), lens.clone())));
    }
    let mut rows: Vec<StoredLens> = lenses
        .into_values()
        .filter(|r| r.item_type == item_type)
        .collect();
    rows.sort_by(|a, b| a.lens.cmp(&b.lens));
    rows
}

#[derive(sqlx::FromRow)]
struct Row {
    /// The site whose own it is; `None` for a shipped one.
    tenant_id: Option<Uuid>,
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

/// What a plugin ships: a row an operator had set before each site had its own
/// is none of these, but for what the plugin shipped in its place.
const SHIPPED: &str = "SELECT item_type, lens, NULL::uuid AS tenant_id, \
     CASE WHEN superseded THEN shipped ELSE config END AS config, changed \
     FROM lens_config WHERE NOT superseded OR shipped IS NOT NULL";

/// The site's own, of the site `$1`, or of every site when it is null.
const OWN: &str = "SELECT item_type, lens, tenant_id, config, changed \
     FROM site_lens_config WHERE $1::uuid IS NULL OR tenant_id = $1";

/// Every configuration stored for the request's site, by type and lens: its own,
/// and each shipped one it has none for. A row whose configuration no longer
/// parses is left out with an error naming it.
pub async fn list(pool: &PgPool) -> Result<Vec<StoredLens>> {
    let mut lenses = shipped(pool).await?;
    for (_, own) in own(pool, Some(write_tenant())).await? {
        lenses.extend(own);
    }
    let mut lenses: Vec<StoredLens> = lenses.into_values().collect();
    lenses.sort_by(|a, b| (&a.item_type, &a.lens).cmp(&(&b.item_type, &b.lens)));
    Ok(lenses)
}

/// The shipped configurations.
async fn shipped(pool: &PgPool) -> Result<Lenses> {
    let rows: Vec<Row> = sqlx::query_as(SHIPPED)
        .fetch_all(pool)
        .await
        .context("failed to list the shipped lens configurations")?;
    Ok(by_name(rows.into_iter().filter_map(parse)))
}

/// Each site's own configurations, or those of `site` alone.
async fn own(pool: &PgPool, site: Option<Uuid>) -> Result<HashMap<Uuid, Lenses>> {
    let rows: Vec<Row> = sqlx::query_as(OWN)
        .bind(site)
        .fetch_all(pool)
        .await
        .context("failed to list the sites' own lens configurations")?;
    let mut sites: HashMap<Uuid, Lenses> = HashMap::new();
    for row in rows {
        if let (Some(site), Some(lens)) = (row.tenant_id, parse(row)) {
            sites
                .entry(site)
                .or_default()
                .insert((lens.item_type.clone(), lens.lens.clone()), lens);
        }
    }
    Ok(sites)
}

/// The configuration stored for the request's site under one key: its own, else
/// the shipped one.
pub async fn find(pool: &PgPool, item_type: &str, lens_name: &str) -> Result<Option<StoredLens>> {
    let key = (item_type.to_string(), lens_name.to_string());
    let mut own = own(pool, Some(write_tenant())).await?;
    if let Some(lens) = own.values_mut().find_map(|own| own.remove(&key)) {
        return Ok(Some(lens));
    }
    Ok(shipped(pool).await?.remove(&key))
}

/// One reload at a time, so that none puts back what a later one read.
static RELOADS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Load every stored configuration into the registry.
pub async fn reload(pool: &PgPool) -> Result<()> {
    let _turn = RELOADS.lock().await;
    let shipped = Arc::new(shipped(pool).await?);
    let names: Vec<String> = sqlx::query_scalar("SELECT DISTINCT lens::text FROM lens_config")
        .fetch_all(pool)
        .await
        .context("failed to list the lens names")?;
    let names = Arc::new(names.into_iter().collect());
    let own = own(pool, None).await?;
    let own = own.into_iter().map(|(s, l)| (s, Arc::new(l))).collect();
    update(|held| {
        *held = Registry {
            shipped,
            names,
            own,
        }
    });
    Ok(())
}

/// [`reload`] for the lenses `site` has of its own alone: what a change of one of
/// them, on any server, runs.
pub async fn reload_site(pool: &PgPool, site: Uuid) -> Result<()> {
    let _turn = RELOADS.lock().await;
    let lenses = own(pool, Some(site)).await?.remove(&site);
    update(|held| {
        match lenses {
            Some(lenses) => held.own.insert(site, Arc::new(lenses)),
            None => held.own.remove(&site),
        };
    });
    Ok(())
}

/// Save `config` as the request's site's own `lens` of `item_type`, whose fields
/// are `fields`, after validating it strictly ([`lens::validate`]); every
/// refusal at once.
///
/// # Errors
///
/// When the site has no such type, or a statement fails.
pub async fn save(
    pool: &PgPool,
    item_type: &str,
    lens_name: &str,
    config: &LensConfig,
    fields: &[FieldDefinition],
) -> Result<std::result::Result<(), Vec<LensError>>> {
    save_beside(pool, item_type, lens_name, config, fields, &BTreeSet::new()).await
}

/// [`save`], for one of the lenses `coming` that an import brings, which may name
/// another of them before that is stored ([`lens::validate_beside`]).
///
/// # Errors
///
/// As [`save`].
pub(crate) async fn save_beside(
    pool: &PgPool,
    item_type: &str,
    lens_name: &str,
    config: &LensConfig,
    fields: &[FieldDefinition],
    coming: &BTreeSet<String>,
) -> Result<std::result::Result<(), Vec<LensError>>> {
    let errors = lens::validate_beside(lens_name, config, fields, coming);
    if !errors.is_empty() {
        return Ok(Err(errors));
    }
    let key = (item_type.to_string(), lens_name.to_string());
    let shipped = shipped(pool).await?.remove(&key);
    let now = chrono::Utc::now().timestamp();
    let mut tx = pool
        .begin()
        .await
        .context("failed to begin a transaction")?;
    crate::models::ItemType::wait_for_site_deletions(&mut tx).await?;
    sqlx::query(
        "INSERT INTO site_lens_config AS l (tenant_id, item_type, lens, config, changed) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (tenant_id, item_type, lens) DO UPDATE SET config = EXCLUDED.config, \
         changed = GREATEST(EXCLUDED.changed, l.changed + 1)",
    )
    .bind(write_tenant())
    .bind(item_type)
    .bind(lens_name)
    .bind(serde_json::to_value(config).context("failed to serialise the lens configuration")?)
    // Another version than the shipped one's, which a feed may have answered with.
    .bind(shipped.map_or(now, |s| now.max(s.changed + 1)))
    .execute(&mut *tx)
    .await
    .context("failed to save the lens configuration")?;
    tx.commit()
        .await
        .context("failed to save the lens configuration")?;
    changed(pool, item_type, lens_name).await;
    Ok(Ok(()))
}

/// Delete the request's site's own configuration of `lens` for `item_type`; the
/// type draws the shipped one again, else its generated default. Whether there
/// was one.
pub async fn delete(pool: &PgPool, item_type: &str, lens_name: &str) -> Result<bool> {
    let done = sqlx::query(
        "DELETE FROM site_lens_config WHERE tenant_id = $1 AND item_type = $2 AND lens = $3",
    )
    .bind(write_tenant())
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

/// Make every server draw the request's site's change: reload its lenses here,
/// bump the generation the others watch for that site, and purge its pages drawn
/// with this lens, and only those.
async fn changed(pool: &PgPool, item_type: &str, lens_name: &str) {
    let site = write_tenant();
    if let Err(e) = reload_site(pool, site).await {
        tracing::warn!(error = %e, "failed to reload lens configurations after a change");
    }
    crate::cache::generation::bump_tenant(crate::cache::generation::CacheKind::Lenses, site);
    crate::edge_cache::purge([super::plan::lens_tag(item_type, lens_name)]);
}

/// Purge the pages of `site` drawn with one of `lenses` of `item_type`.
pub(crate) fn purge_lenses(site: Uuid, item_type: &str, lenses: &[String]) {
    crate::edge_cache::purge(
        lenses
            .iter()
            .map(|lens| super::plan::lens_tag_of(site, item_type, lens)),
    );
}

/// Give each of `sites` the lenses the main site has of its own for its template
/// `item_type`, but for those it has, on `conn`: the names given. The caller tells the servers
/// ([`crate::cache::generation::bump_tenant`]) once it committed.
///
/// # Errors
///
/// When a statement fails.
pub(crate) async fn copy_from_main_in(
    conn: &mut sqlx::PgConnection,
    sites: &[Uuid],
    item_type: &str,
) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "INSERT INTO site_lens_config (tenant_id, item_type, lens, config, changed) \
         SELECT s.id, m.item_type, m.lens, m.config, m.changed \
         FROM site_lens_config m CROSS JOIN unnest($1::uuid[]) AS s(id) \
         WHERE m.tenant_id = $2 AND m.item_type = $3 AND s.id <> $2 \
         ON CONFLICT (tenant_id, item_type, lens) DO NOTHING \
         RETURNING lens::text",
    )
    .bind(sites)
    .bind(crate::models::tenant::DEFAULT_TENANT_ID)
    .bind(item_type)
    .fetch_all(&mut *conn)
    .await
    .context("failed to copy the template's lenses")
}

/// Make the lenses `site` has of its own for `item_type` those of the main
/// site's template of the name, on `conn`: the names of those that changed.
///
/// # Errors
///
/// When a statement fails.
pub(crate) async fn follow_main_in(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    item_type: &str,
) -> Result<Vec<String>> {
    // Each version is later than the one it takes the place of.
    let dropped: Vec<String> = sqlx::query_scalar(
        "DELETE FROM site_lens_config l \
         WHERE l.tenant_id = $1 AND l.item_type = $3 \
           AND NOT EXISTS (SELECT 1 FROM site_lens_config m WHERE m.tenant_id = $2 \
                           AND m.item_type = l.item_type AND m.lens = l.lens) \
         RETURNING l.lens::text",
    )
    .bind(site)
    .bind(crate::models::tenant::DEFAULT_TENANT_ID)
    .bind(item_type)
    .fetch_all(&mut *conn)
    .await
    .context("failed to drop the lenses the template has not")?;
    let written: Vec<String> = sqlx::query_scalar(
        "INSERT INTO site_lens_config AS l (tenant_id, item_type, lens, config, changed) \
         SELECT $1, m.item_type, m.lens, m.config, m.changed FROM site_lens_config m \
         WHERE m.tenant_id = $2 AND m.item_type = $3 \
         ON CONFLICT (tenant_id, item_type, lens) DO UPDATE SET config = EXCLUDED.config, \
         changed = GREATEST(EXCLUDED.changed, l.changed + 1) \
         WHERE l.config <> EXCLUDED.config \
         RETURNING lens::text",
    )
    .bind(site)
    .bind(crate::models::tenant::DEFAULT_TENANT_ID)
    .bind(item_type)
    .fetch_all(&mut *conn)
    .await
    .context("failed to give the site the template's lenses")?;
    Ok(dropped.into_iter().chain(written).collect())
}

/// Split a config entity id, `<item_type>.<lens>`.
pub fn split_id(id: &str) -> Option<(&str, &str)> {
    let (item_type, lens_name) = id.rsplit_once('.')?;
    (!item_type.is_empty() && lens::is_lens_name(lens_name)).then_some((item_type, lens_name))
}
