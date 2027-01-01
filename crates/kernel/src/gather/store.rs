//! Where the gathers are stored: the catalogue, which the code ships
//! (`gather_query`, keyed by id), and each site's own (`site_gather_query`,
//! keyed by site and id, the main site included).
//!
//! **The one rule, for a page, a feed, a tile, a tool, an import: a site's own
//! gather of an id, else the catalogue's.** In memory [`super::registry`] holds
//! both and answers by it; the statements that read or write the two tables are
//! here, in the first start's division
//! ([`crate::services::catalogue_split`]) and in the catalogue's report.
//!
//! The locks, in their order: (96, 2) and (96, 1)
//! ([`ItemType::wait_for_site_deletions`]), the catalogue's row, the sites'.

use anyhow::{Context, Result};
use sqlx::{AssertSqlSafe, PgConnection, PgExecutor};
use uuid::Uuid;

use super::types::{GatherQuery, QueryDefinition, QueryDisplay};
use crate::models::tenant::DEFAULT_TENANT_ID;

/// The columns both tables have.
pub(crate) const COLS: &str =
    "query_id, label, description, definition, display, plugin, created, changed";

/// A stored gather, its definition and display not parsed yet.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct Row {
    pub query_id: String,
    pub label: String,
    pub description: Option<String>,
    pub definition: serde_json::Value,
    pub display: serde_json::Value,
    pub plugin: String,
    pub created: i64,
    pub changed: i64,
}

impl Row {
    /// The gather the row holds.
    pub(crate) fn parse(self) -> Result<GatherQuery> {
        let definition: QueryDefinition = serde_json::from_value(self.definition)
            .with_context(|| format!("failed to parse query definition for '{}'", self.query_id))?;
        let display: QueryDisplay = serde_json::from_value(self.display)
            .with_context(|| format!("failed to parse query display for '{}'", self.query_id))?;
        Ok(GatherQuery {
            query_id: self.query_id,
            label: self.label,
            description: self.description,
            definition,
            display,
            plugin: self.plugin,
            created: self.created,
            changed: self.changed,
        })
    }
}

/// A site's own gather as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct OwnRow {
    pub tenant_id: Uuid,
    /// Whether a new site is given a copy.
    pub template: bool,
    /// Whether the site was given it and has not saved it since.
    pub given: bool,
    #[sqlx(flatten)]
    pub row: Row,
}

/// A site's own gather.
#[derive(Debug, Clone)]
pub struct Own {
    /// The gather.
    pub query: GatherQuery,
    /// Whether a new site is given a copy: the main site's only.
    pub template: bool,
    /// Whether the site was given it and has not saved it since.
    pub given: bool,
}

impl OwnRow {
    pub(crate) fn parse(self) -> Result<(Uuid, Own)> {
        let (template, given) = (self.template, self.given);
        Ok((
            self.tenant_id,
            Own {
                query: self.row.parse()?,
                template,
                given,
            },
        ))
    }
}

/// The catalogue's gathers.
pub(crate) async fn catalogue<'e>(db: impl PgExecutor<'e>) -> Result<Vec<Row>> {
    sqlx::query_as(AssertSqlSafe(format!("SELECT {COLS} FROM gather_query")))
        .fetch_all(db)
        .await
        .context("failed to load the catalogue's gathers")
}

/// Every site's own gathers, or `site`'s alone.
pub(crate) async fn of_sites<'e>(
    db: impl PgExecutor<'e>,
    site: Option<Uuid>,
) -> Result<Vec<OwnRow>> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT tenant_id, template, given, {COLS} FROM site_gather_query \
         WHERE $1::uuid IS NULL OR tenant_id = $1"
    )))
    .bind(site)
    .fetch_all(db)
    .await
    .context("failed to load the sites' gathers")
}

/// The gather `query_id` as the catalogue holds it.
pub(crate) async fn find_shipped<'e>(
    db: impl PgExecutor<'e>,
    query_id: &str,
) -> Result<Option<GatherQuery>> {
    sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
        "SELECT {COLS} FROM gather_query WHERE query_id = $1"
    )))
    .bind(query_id)
    .fetch_optional(db)
    .await
    .context("failed to read a gather of the catalogue")?
    .map(Row::parse)
    .transpose()
}

/// `site`'s own gather `query_id`.
pub(crate) async fn find_own<'e>(
    db: impl PgExecutor<'e>,
    site: Uuid,
    query_id: &str,
) -> Result<Option<Own>> {
    sqlx::query_as::<_, OwnRow>(AssertSqlSafe(format!(
        "SELECT tenant_id, template, given, {COLS} FROM site_gather_query \
         WHERE tenant_id = $1 AND query_id = $2"
    )))
    .bind(site)
    .bind(query_id)
    .fetch_optional(db)
    .await
    .context("failed to read a site's gather")?
    .map(|row| row.parse().map(|(_, own)| own))
    .transpose()
}

/// The gathers `site` is served, its own in place of the catalogue's of their
/// ids, by id: those of `plugin`, or all.
pub(crate) async fn served_to<'e>(
    db: impl PgExecutor<'e>,
    site: Uuid,
    plugin: Option<&str>,
) -> Result<Vec<Row>> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {COLS} FROM ( \
             SELECT {COLS} FROM site_gather_query WHERE tenant_id = $1 \
             UNION ALL \
             SELECT {COLS} FROM gather_query g WHERE NOT EXISTS ( \
                 SELECT 1 FROM site_gather_query s \
                  WHERE s.tenant_id = $1 AND s.query_id = g.query_id) \
         ) served WHERE $2::text IS NULL OR plugin = $2 ORDER BY query_id"
    )))
    .bind(site)
    .bind(plugin)
    .fetch_all(db)
    .await
    .context("failed to list a site's gathers")
}

/// Store `query` as the catalogue's gather of its id, as a plugin's migration
/// does: what the kernel's own stock gathers are seeded with. No site's copy
/// changes.
///
/// # Errors
///
/// When the statement fails.
pub async fn ship(pool: &sqlx::PgPool, query: &GatherQuery) -> Result<()> {
    let now = chrono::Utc::now().timestamp();
    let mut conn = pool.acquire().await.context("failed to get a connection")?;
    put_shipped_in(&mut conn, query, now).await
}

/// [`ship`] on `conn`, changed at `now`.
pub(crate) async fn put_shipped_in(
    conn: &mut PgConnection,
    query: &GatherQuery,
    now: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO gather_query (query_id, label, description, definition, display, plugin, \
                                   created, changed) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $7) \
         ON CONFLICT (query_id) DO UPDATE SET \
             label = EXCLUDED.label, description = EXCLUDED.description, \
             definition = EXCLUDED.definition, display = EXCLUDED.display, \
             plugin = EXCLUDED.plugin, changed = EXCLUDED.changed",
    )
    .bind(&query.query_id)
    .bind(&query.label)
    .bind(&query.description)
    .bind(serde_json::to_value(&query.definition)?)
    .bind(serde_json::to_value(&query.display)?)
    .bind(&query.plugin)
    .bind(now)
    .execute(conn)
    .await
    .with_context(|| format!("failed to store the shipped gather '{}'", query.query_id))?;
    Ok(())
}

/// Take the gather `query_id` from the catalogue, whether it was there. The
/// copies sites have of it stay.
///
/// # Errors
///
/// When the statement fails.
#[doc(hidden)]
pub async fn unship(pool: &sqlx::PgPool, query_id: &str) -> Result<bool> {
    let done = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
        .bind(query_id)
        .execute(pool)
        .await
        .context("failed to take a gather from the catalogue")?;
    Ok(done.rows_affected() > 0)
}

/// What [`save_own_in`] stored: the row's times and plugin, and its mark.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct Saved {
    pub created: i64,
    pub changed: i64,
    pub plugin: String,
    pub template: bool,
}

/// Store `query` as `site`'s own. A row that is there keeps when it was made and
/// its plugin; the first copy of a catalogue gather takes both from it, so that
/// it goes and comes with the plugin. `template` says whether a new site is given
/// a copy; `None` leaves a row's mark and gives a new row of the main site the
/// mark when no catalogue gather has the id. With `its_plugin` a row that is there
/// takes the plugin `query` names, as a config file says it.
pub(crate) async fn save_own_in(
    conn: &mut PgConnection,
    site: Uuid,
    query: &GatherQuery,
    template: Option<bool>,
    its_plugin: bool,
) -> Result<Saved> {
    sqlx::query_as(
        "INSERT INTO site_gather_query AS s (tenant_id, query_id, label, description, definition, \
                                             display, plugin, created, changed, template) \
         SELECT $1, $2, $3, $4, $5, $6, COALESCE(g.plugin, $7), COALESCE(g.created, $8), $8, \
                $1 = $10 AND COALESCE($9, g.query_id IS NULL) \
           FROM (SELECT 1) one LEFT JOIN gather_query g ON g.query_id = $2 \
         ON CONFLICT (tenant_id, query_id) DO UPDATE SET \
             label = EXCLUDED.label, description = EXCLUDED.description, \
             definition = EXCLUDED.definition, display = EXCLUDED.display, \
             changed = EXCLUDED.changed, given = FALSE, \
             plugin = CASE WHEN $11 THEN EXCLUDED.plugin ELSE s.plugin END, \
             template = s.tenant_id = $10 AND COALESCE($9, s.template) \
         RETURNING created, changed, plugin, template",
    )
    .bind(site)
    .bind(&query.query_id)
    .bind(&query.label)
    .bind(&query.description)
    .bind(serde_json::to_value(&query.definition)?)
    .bind(serde_json::to_value(&query.display)?)
    .bind(&query.plugin)
    .bind(chrono::Utc::now().timestamp())
    .bind(template)
    .bind(DEFAULT_TENANT_ID)
    .bind(its_plugin)
    .fetch_one(conn)
    .await
    .with_context(|| format!("failed to store the gather '{}'", query.query_id))
}

/// Delete `site`'s own gather `query_id`: whether it had one.
pub(crate) async fn delete_own<'e>(
    db: impl PgExecutor<'e>,
    site: Uuid,
    query_id: &str,
) -> Result<bool> {
    let done = sqlx::query("DELETE FROM site_gather_query WHERE tenant_id = $1 AND query_id = $2")
        .bind(site)
        .bind(query_id)
        .execute(db)
        .await
        .context("failed to delete a gather")?;
    Ok(done.rows_affected() > 0)
}

/// Whether `query` is the network's alone: served on no site's host, so no site is
/// given a copy.
pub(crate) fn is_networks(query: &GatherQuery) -> bool {
    query.definition.network_wide
        || crate::tenant_scope::is_network_only_table(&query.definition.base_table)
}

/// The main site's templates, by id, on `conn`, each kept from any change until
/// its transaction ends: of `query_id`, or all. One that is the network's alone
/// ([`is_networks`]) is none.
pub(crate) async fn templates_in(
    conn: &mut PgConnection,
    query_id: Option<&str>,
) -> Result<Vec<GatherQuery>> {
    let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {COLS} FROM site_gather_query \
         WHERE tenant_id = $1 AND template AND ($2::text IS NULL OR query_id = $2) \
         ORDER BY query_id FOR SHARE"
    )))
    .bind(DEFAULT_TENANT_ID)
    .bind(query_id)
    .fetch_all(conn)
    .await
    .context("failed to read the main site's gathers for new sites")?;
    let mut templates = Vec::with_capacity(rows.len());
    for row in rows {
        let query = row.parse()?;
        if !is_networks(&query) {
            templates.push(query);
        }
    }
    Ok(templates)
}

/// What `query` is, its times apart: what an adoption and the first start compare,
/// and a `template_origin` row names by its hash.
pub(crate) fn definition_of(query: &GatherQuery) -> serde_json::Value {
    serde_json::json!({
        "query_id": query.query_id,
        "label": query.label,
        "description": query.description,
        "definition": query.definition,
        "display": query.display,
        "plugin": query.plugin,
    })
}

/// The SHA-256 of [`definition_of`].
pub(crate) fn sha256(query: &GatherQuery) -> String {
    crate::canonical::sha256_hex(&definition_of(query))
}

/// Give `site` a copy of the main site's template `query_id`: whether it got one.
/// One it has of its own stays, unless `replace`.
pub(crate) async fn copy_template_in(
    conn: &mut PgConnection,
    site: Uuid,
    query_id: &str,
    replace: bool,
) -> Result<bool> {
    let conflict = if replace {
        "DO UPDATE SET label = EXCLUDED.label, description = EXCLUDED.description, \
            definition = EXCLUDED.definition, display = EXCLUDED.display, \
            plugin = EXCLUDED.plugin, changed = EXTRACT(EPOCH FROM NOW())::BIGINT, given = FALSE"
    } else {
        "DO NOTHING"
    };
    let done = sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO site_gather_query (tenant_id, {COLS}) \
         SELECT $1, {COLS} FROM site_gather_query \
          WHERE tenant_id = $2 AND query_id = $3 AND template \
         ON CONFLICT (tenant_id, query_id) {conflict}"
    )))
    .bind(site)
    .bind(DEFAULT_TENANT_ID)
    .bind(query_id)
    .execute(conn)
    .await
    .with_context(|| format!("failed to copy the gather '{query_id}' to the site"))?;
    Ok(done.rows_affected() > 0)
}
