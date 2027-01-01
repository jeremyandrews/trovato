//! The first start after the upgrade that gives every site its own definitions
//! of a kind (hosted tenancy part S5, `docs/design/hosted-tenancy.md`, "What S5
//! built").
//!
//! Before it, one table held the definitions the code ships, those an operator
//! changed and those the main site wrote, and every site read them all. Only
//! the kernel can tell them apart, by the definitions it ships
//! ([`crate::catalogue::shipped_definition`]), so a migration cannot. The first
//! start does, once, before the server answers a request, so that every site
//! reads after it what it read before:
//!
//! - a definition that is **as shipped** stays the catalogue's;
//! - one the code ships and somebody **changed** is copied to every site, the
//!   main site too, and the catalogue's row goes back to what is shipped;
//! - any other is the main site's **template**: every other site is given a
//!   copy, which records its origin.
//!
//! A definition nobody changed is not always the very one shipped today: a
//! plugin's update leaves the order of the fields and a field it stopped
//! declaring, and a release may ship another form without changing what is
//! stored. Those count as shipped, and stay as they are.
//!
//! **To divide another kind:** a function as [`item_types`], which does its work
//! in the transaction [`begin`] opens and ends with [`finish`]. [`begin`] holds a
//! lock, so of two servers starting together the second waits and finds it
//! done, and `catalogue_split` records the kind for good.

use anyhow::{Context, Result};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use tracing::{info, warn};
use trovato_sdk::types::ContentTypeDefinition;
use uuid::Uuid;

use crate::catalogue::{self, DefinitionKind};
use crate::content::declared;
use crate::gather::{GatherQuery, store};
use crate::models::ItemType;
use crate::models::item_type::SharedItemType;
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::plugin::names;

/// The owner of the queue that builds the search vectors again.
pub const VECTORS_PLUGIN: &str = names::KERNEL_SEARCH_VECTORS;

/// The one queue of [`VECTORS_PLUGIN`].
pub const VECTORS_QUEUE: &str = "rebuild";

/// Start dividing `kind`, in the transaction that is returned; `None` when it
/// was done before, which costs one statement.
///
/// # Errors
///
/// When a statement fails.
pub async fn begin(
    pool: &PgPool,
    kind: DefinitionKind,
) -> Result<Option<Transaction<'static, Postgres>>> {
    if done(pool, kind).await? {
        return Ok(None);
    }
    let mut tx = pool.begin().await.context("failed to begin")?;
    // The first of the locks a site being made takes, so that none is made
    // while the definitions it is given are divided; and a second server
    // starting waits here.
    sqlx::query("SELECT pg_advisory_xact_lock(96, 2)")
        .execute(&mut *tx)
        .await
        .context("failed to wait for another start")?;
    // And the second: the types are locked before the sites they are copied to.
    ItemType::wait_for_site_deletions(&mut tx).await?;
    let done = done(&mut *tx, kind).await?;
    Ok((!done).then_some(tx))
}

/// Whether `kind` is divided. A server that found it was not, before it loaded
/// the definitions, loads them again once it is, whichever server did it.
///
/// # Errors
///
/// When the statement fails.
pub async fn done<'e>(pool: impl sqlx::PgExecutor<'e>, kind: DefinitionKind) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM catalogue_split WHERE kind = $1)")
        .bind(kind.as_str())
        .fetch_one(pool)
        .await
        .context("failed to read which definitions are divided")
}

/// Record that `kind` is divided, and commit `tx`.
///
/// # Errors
///
/// When a statement fails: nothing was done then, and the next start tries again.
pub async fn finish(mut tx: Transaction<'static, Postgres>, kind: DefinitionKind) -> Result<()> {
    sqlx::query(
        "INSERT INTO catalogue_split (kind, finished) \
         VALUES ($1, EXTRACT(EPOCH FROM NOW())::BIGINT)",
    )
    .bind(kind.as_str())
    .execute(&mut *tx)
    .await
    .context("failed to record the division")?;
    tx.commit().await.context("failed to commit the division")
}

/// What [`item_types`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Divided {
    /// How many types were as shipped.
    pub shipped: usize,
    /// The shipped types somebody had changed.
    pub changed: Vec<String>,
    /// The main site's own types, now templates.
    pub templates: Vec<String>,
    /// Types of a plugin that is none of this repository's and does not declare
    /// them now (it is disabled, did not load, or no longer ships them): left as
    /// they are, as if shipped.
    pub unread: Vec<String>,
    /// How many items had their search vector built again, because their type
    /// limits its long text to see.
    pub reindexed: u64,
    /// How many copies the sites were given.
    pub copies: u64,
}

/// What a row of `item_type` is.
enum Part {
    Shipped,
    Changed(Box<ItemType>),
    Template,
    Unread,
}

/// Divide the item types, unless that was done: `None` then. `declared` is what
/// the plugins declared at this start, each with its plugin's name.
///
/// # Errors
///
/// When a statement fails; nothing is changed then.
pub async fn item_types(
    pool: &PgPool,
    declared: &[(String, ContentTypeDefinition)],
) -> Result<Option<Divided>> {
    let kind = DefinitionKind::ItemType;
    let Some(mut tx) = begin(pool, kind).await? else {
        return Ok(None);
    };
    let known: Vec<String> = sqlx::query_scalar("SELECT name::text FROM plugin_status")
        .fetch_all(&mut *tx)
        .await
        .context("failed to read the plugins")?;
    // Until now the search vector of such an item held its title and its long
    // text alone, the text even when the type limits it to see: a search left
    // it out as it read the vector, which it no longer does.
    let own: Vec<(Uuid, String, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT s.tenant_id, s.type::text, {} FROM site_item_type s ORDER BY s.tenant_id, s.type",
        crate::search::site_limits::limited_text_sql("s")
    )))
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the sites' own types")?;
    let rows: Vec<SharedItemType> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT template, {} FROM item_type ORDER BY type FOR UPDATE",
        crate::models::item_type::ITEM_TYPE_COLS
    )))
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the item types")?;

    let mut divided = Divided::default();
    for SharedItemType {
        template,
        item_type: row,
    } in rows
    {
        let name = row.type_name.clone();
        if template {
            // Imported into the main site since the migration ran: no other site
            // read it before, so none is given a copy.
            divided.templates.push(name);
            continue;
        }
        match part_of(&row, declared, &known)? {
            Part::Shipped => divided.shipped += 1,
            Part::Changed(shipped) => {
                divided.copies += copy_to_sites(&mut tx, &shipped, true).await?.len() as u64;
                ItemType::put_shipped_in(&mut tx, &shipped).await?;
                divided.changed.push(name);
            }
            Part::Template => {
                divided.copies += copy_to_sites(&mut tx, &row, false).await?.len() as u64;
                sqlx::query("UPDATE item_type SET template = TRUE WHERE type = $1")
                    .bind(&name)
                    .execute(&mut *tx)
                    .await
                    .context("failed to mark the main site's type")?;
                fold_main_copy(&mut tx, &name).await?;
                divided.templates.push(name);
            }
            Part::Unread => {
                warn!(
                    type_name = %name,
                    plugin = %row.plugin,
                    "the plugin of this item type does not declare it at this start (it is \
                     disabled, did not load, or no longer ships the type): the type is left as it \
                     is and counts as shipped"
                );
                divided.unread.push(name);
            }
        }
    }
    // Within this start, before any search: a job later would leave the words of
    // a limited text to be found until it ran.
    for (tenant, item_type, limited) in &own {
        if *limited {
            divided.reindexed +=
                crate::search::reindex_type_in(&mut tx, *tenant, item_type).await?;
        }
    }
    for (tenant, item_type, _) in own.into_iter().filter(|(_, _, limited)| !limited) {
        queue_vectors_in(&mut tx, tenant, &item_type).await?;
    }
    finish(tx, kind).await?;
    info!(
        shipped = divided.shipped,
        changed = divided.changed.len(),
        templates = divided.templates.len(),
        copies = divided.copies,
        reindexed = divided.reindexed,
        "every site has its own item types"
    );
    Ok(Some(divided))
}

/// What `row` is, by what the kernel and the plugins ship.
fn part_of(
    row: &ItemType,
    declared: &[(String, ContentTypeDefinition)],
    known: &[String],
) -> Result<Part> {
    let of_kernel = row.plugin == names::CORE;
    let mut shipped = shipped_type(
        if of_kernel {
            catalogue::KERNEL
        } else {
            &row.plugin
        },
        &row.type_name,
    )?;
    if shipped.is_none() {
        // A plugin outside this repository, or one that declares a type an
        // operator had written.
        shipped = match declared
            .iter()
            .find(|(_, def)| def.machine_name == row.type_name)
        {
            Some((plugin, def)) => Some(
                shipped_type(plugin, &row.type_name)?
                    .unwrap_or_else(|| ItemType::declared_by(plugin, def)),
            ),
            None => None,
        };
    }
    Ok(match shipped {
        // One the code ships as another kind is not the code's.
        Some(shipped) if shipped.kind != row.kind => Part::Template,
        Some(shipped) if is_shipped(row, &shipped) => Part::Shipped,
        // One an older version of its plugin shipped.
        Some(_) if !of_kernel && as_last_declared(row) => Part::Shipped,
        Some(shipped) => Part::Changed(Box::new(shipped)),
        None if !of_kernel
            && known
                .iter()
                .any(|name| names::unprefixed(name) == names::unprefixed(&row.plugin)) =>
        {
            Part::Unread
        }
        None => Part::Template,
    })
}

/// The settings of a kernel type's field that a later release ships and no
/// migration gives a site already running, as `(type, field, setting)`: a stored
/// type without one is as an earlier release shipped it.
const SHIPPED_LATER: &[(&str, &str, &str)] = &[
    // Given to the page type of a new site alone
    // (`services::install::finish_site_setup`).
    ("page", "body", "editor"),
];

/// Whether nobody changed `row`, which the code ships as `shipped`.
fn is_shipped(row: &ItemType, shipped: &ItemType) -> bool {
    let mut settings = row.settings.clone();
    for (_, field, setting) in SHIPPED_LATER
        .iter()
        .filter(|(name, _, _)| *name == row.type_name)
    {
        let of = |settings: &serde_json::Value| -> Option<usize> {
            settings.get("fields")?.as_array()?.iter().position(|f| {
                f.get("field_name").and_then(serde_json::Value::as_str) == Some(*field)
            })
        };
        let (Some(at), Some(from)) = (of(&settings), of(&shipped.settings)) else {
            continue;
        };
        let given = &shipped.settings["fields"][from]["settings"][*setting];
        if let Some(stored) = settings["fields"][at].as_object_mut().and_then(|f| {
            f.entry("settings")
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
        }) {
            stored.entry(*setting).or_insert_with(|| given.clone());
        }
    }
    row.label == shipped.label
        && row.description == shipped.description
        && row.has_title == shipped.has_title
        && row.title_label == shipped.title_label
        && row.kind == shipped.kind
        && declared::as_shipped(&settings, &shipped.settings)
}

/// Whether `row` is as its plugin last declared it, by its own records.
fn as_last_declared(row: &ItemType) -> bool {
    row.has_title
        && declared::as_last_declared(declared::Stored {
            label: &row.label,
            description: row.description.as_deref(),
            title_label: row.title_label.as_deref(),
            settings: &row.settings,
        })
}

/// Write the copy the main site has of its template `name` over the template: a
/// `trovato config import` between the migration and the first start took the
/// type for a shipped one and made the copy. The other sites have been given
/// what they read until now.
async fn fold_main_copy(conn: &mut PgConnection, name: &str) -> Result<()> {
    let written = sqlx::query(
        "UPDATE item_type t SET label = s.label, description = s.description, \
             has_title = s.has_title, title_label = s.title_label, plugin = s.plugin, \
             settings = s.settings \
         FROM site_item_type s \
         WHERE t.type = $1 AND s.type = t.type AND s.tenant_id = $2 AND s.kind = t.kind",
    )
    .bind(name)
    .bind(DEFAULT_TENANT_ID)
    .execute(&mut *conn)
    .await
    .context("failed to write the main site's change into its type")?;
    if written.rows_affected() > 0 {
        sqlx::query("DELETE FROM site_item_type WHERE type = $1 AND tenant_id = $2")
            .bind(name)
            .bind(DEFAULT_TENANT_ID)
            .execute(&mut *conn)
            .await
            .context("failed to remove the main site's copy of its own type")?;
    }
    Ok(())
}

/// The type `name` as `owner` ships it, `None` when this repository has no such
/// definition of its.
fn shipped_type(owner: &str, name: &str) -> Result<Option<ItemType>> {
    catalogue::shipped_definition(owner, DefinitionKind::ItemType, name)?
        .map(|json| {
            serde_json::from_value(json)
                .with_context(|| format!("the shipped item type '{name}' does not parse"))
        })
        .transpose()
}

/// Give a copy of the stored row named as `source` to every site that has no type
/// of the name: a changed type's to each, naming the plugin that ships it, so
/// that its later declarations reach the copy; a template's to each site but
/// the main one, recording its origin. A site being deleted meanwhile is waited
/// for and passed over. The sites that were given one.
pub(crate) async fn copy_to_sites(
    conn: &mut PgConnection,
    source: &ItemType,
    changed: bool,
) -> Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "WITH given AS ( \
             INSERT INTO site_item_type (tenant_id, type, label, description, has_title, \
                                         title_label, plugin, settings, kind) \
             SELECT s.id, c.type, c.label, c.description, c.has_title, c.title_label, $2, \
                    c.settings, c.kind \
             FROM item_type c \
             CROSS JOIN (SELECT id FROM tenant ORDER BY id FOR KEY SHARE) s \
             WHERE c.type = $1 AND ($3 OR s.id <> $4) \
             ON CONFLICT (tenant_id, type) DO NOTHING \
             RETURNING tenant_id, type \
         ), origins AS ( \
             INSERT INTO template_origin (tenant_id, kind, template_id, template_sha256, copied) \
             SELECT tenant_id, 'item_type', type, $5, EXTRACT(EPOCH FROM NOW())::BIGINT \
             FROM given WHERE NOT $3 \
             ON CONFLICT (tenant_id, kind, template_id) DO NOTHING \
         ) \
         SELECT tenant_id FROM given",
    )
    .bind(&source.type_name)
    .bind(&source.plugin)
    .bind(changed)
    .bind(DEFAULT_TENANT_ID)
    .bind(source.definition_sha256())
    .fetch_all(&mut *conn)
    .await
    .with_context(|| format!("failed to give the sites their own '{}'", source.type_name))
}

/// What [`gathers`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DividedGathers {
    /// How many gathers were as shipped.
    pub shipped: usize,
    /// The shipped gathers somebody had changed.
    pub changed: Vec<String>,
    /// The main site's own gathers, now templates.
    pub templates: Vec<String>,
    /// Gathers of a plugin that is none of this repository's, or changed ones of a
    /// plugin of ours that is behind with its migrations or not on disk: left as
    /// they are, as if shipped.
    pub unread: Vec<String>,
    /// How many copies the sites were given.
    pub copies: u64,
}

/// Divide the gathers, unless that was done: `None` then. `behind` names the
/// plugins with migrations to run, which are disabled: what they stored is of an
/// earlier release, and the migration that brings it up to date writes the
/// catalogue.
///
/// Before the gathers are loaded, so that no server serves them undivided.
///
/// # Errors
///
/// When a statement fails, or a stored gather does not parse; nothing is changed
/// then.
pub async fn gathers(
    pool: &PgPool,
    behind: &std::collections::HashSet<String>,
    on_disk: &crate::migrate::PluginSet,
) -> Result<Option<DividedGathers>> {
    let kind = DefinitionKind::Gather;
    let Some(mut tx) = begin(pool, kind).await? else {
        return Ok(None);
    };
    let mut others: Vec<String> = sqlx::query_scalar("SELECT name::text FROM plugin_status")
        .fetch_all(&mut *tx)
        .await
        .context("failed to read the plugins")?;
    others.retain(|name| !names::is_bundled_only(name));
    let rows: Vec<store::Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM gather_query ORDER BY query_id FOR UPDATE",
        store::COLS
    )))
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the gathers")?;

    let now = chrono::Utc::now().timestamp();
    let mut divided = DividedGathers::default();
    for row in rows {
        let row = row.parse()?;
        let id = row.query_id.clone();
        let of_kernel = row.plugin == names::CORE;
        let owner = if of_kernel {
            catalogue::KERNEL
        } else {
            &row.plugin
        };
        match shipped_gather(owner, &id)? {
            Some(shipped) if same_gather(&row, &shipped) => divided.shipped += 1,
            // Whether one that is not on disk is behind, nobody can tell.
            Some(_)
                if names_plugin(behind, &row.plugin)
                    || !(of_kernel || names_plugin(on_disk.keys(), &row.plugin)) =>
            {
                divided.unread.push(id);
            }
            Some(shipped) => {
                divided.copies += give_gather(&mut tx, &row, &shipped.plugin, true).await?;
                store::put_shipped_in(&mut tx, &shipped, now).await?;
                divided.changed.push(id);
            }
            // The kernel's ids are its own: one it shipped once. What a plugin that is
            // not ours ships nobody here knows. One that names a plugin of ours that
            // does not ship it is the operator's, whatever its row says.
            None if (of_kernel && id.starts_with("core."))
                || names_plugin(&others, &row.plugin) =>
            {
                divided.unread.push(id);
            }
            None => {
                divided.copies += give_gather(&mut tx, &row, &row.plugin, false).await?;
                sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
                    .bind(&id)
                    .execute(&mut *tx)
                    .await
                    .context("failed to take the main site's gather from the catalogue")?;
                divided.templates.push(id);
            }
        }
    }
    finish(tx, kind).await?;
    for id in &divided.unread {
        warn!(
            query_id = %id,
            "this gather is of a plugin outside this release, or of one that has migrations to \
             run or is not in the plugins folder: it is left as it is and counts as shipped"
        );
    }
    info!(
        shipped = divided.shipped,
        changed = divided.changed.len(),
        templates = divided.templates.len(),
        copies = divided.copies,
        "every site has its own gathers"
    );
    Ok(Some(divided))
}

/// Whether `plugins` names `plugin`, with or without its `trovato_` prefix.
fn names_plugin<'a>(plugins: impl IntoIterator<Item = &'a String>, plugin: &str) -> bool {
    plugins
        .into_iter()
        .any(|name| names::unprefixed(name) == names::unprefixed(plugin))
}

/// The gather `id` as `owner` ships it, `None` when this repository has no such
/// definition of its.
fn shipped_gather(owner: &str, id: &str) -> Result<Option<GatherQuery>> {
    catalogue::shipped_definition(owner, DefinitionKind::Gather, id)?
        .map(|mut json| {
            // The times are no part of what is shipped.
            json["created"] = 0.into();
            json["changed"] = 0.into();
            serde_json::from_value(json)
                .with_context(|| format!("the shipped gather '{id}' does not parse"))
        })
        .transpose()
}

/// Whether the two are one definition. Both are parsed, so a key that an older
/// release left out, or wrote with its default, is no difference; nor is how the
/// plugin's name is written.
fn same_gather(row: &GatherQuery, shipped: &GatherQuery) -> bool {
    let mut row = row.clone();
    row.plugin.clone_from(&shipped.plugin);
    store::definition_of(&row) == store::definition_of(shipped)
}

/// Give the gather stored as `row` in the catalogue to the sites that have none of
/// its id, as one of `plugin`: a changed one to each, as every site had the edit; a
/// template to the main site, which it is marked for, and to each other, recording
/// its origin, unless no site is served it. How many sites were given one. The main
/// site may have its own already, imported between the migration and this start: it
/// stays, and is the template.
async fn give_gather(
    conn: &mut PgConnection,
    row: &GatherQuery,
    plugin: &str,
    changed: bool,
) -> Result<u64> {
    let sites = changed || !store::is_networks(row);
    let given: i64 = sqlx::query_scalar(
        "WITH given AS ( \
             INSERT INTO site_gather_query AS own \
                 (tenant_id, query_id, label, description, definition, display, plugin, \
                  created, changed, template, given) \
             SELECT s.id, g.query_id, g.label, g.description, g.definition, g.display, $2, \
                    g.created, g.changed, s.id = $4 AND NOT $3, s.id <> $4 \
             FROM gather_query g \
             CROSS JOIN (SELECT id FROM tenant ORDER BY id FOR KEY SHARE) s \
             WHERE g.query_id = $1 AND ($5 OR s.id = $4) \
             ON CONFLICT (tenant_id, query_id) DO UPDATE SET template = TRUE \
                 WHERE EXCLUDED.template \
             RETURNING tenant_id, query_id \
         ), origins AS ( \
             INSERT INTO template_origin (tenant_id, kind, template_id, template_sha256, copied) \
             SELECT tenant_id, 'gather', query_id, $6, EXTRACT(EPOCH FROM NOW())::BIGINT \
             FROM given WHERE NOT $3 AND tenant_id <> $4 \
             ON CONFLICT (tenant_id, kind, template_id) DO NOTHING \
         ) \
         SELECT COUNT(*) FROM given",
    )
    .bind(&row.query_id)
    .bind(plugin)
    .bind(changed)
    .bind(DEFAULT_TENANT_ID)
    .bind(sites)
    .bind(store::sha256(row))
    .fetch_one(&mut *conn)
    .await
    .with_context(|| format!("failed to give the sites their own '{}'", row.query_id))?;
    Ok(u64::try_from(given).unwrap_or(0))
}

/// Queue a build of the search vectors of `tenant`'s items of `item_type`, in the
/// transaction of the change they follow. A job that waits for the same already is
/// enough: it is locked here, so that no worker takes it before the change is
/// there to be read.
///
/// # Errors
///
/// When a statement fails.
pub(crate) async fn queue_vectors_in(
    conn: &mut PgConnection,
    tenant: Uuid,
    item_type: &str,
) -> Result<()> {
    let payload = serde_json::json!({ "v": crate::batch::JOB_FORMAT, "type": item_type });
    let waiting: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM plugin_queue \
         WHERE plugin_name = $1 AND queue_name = $2 AND status = 'ready' AND payload = $3 \
           AND attempts < max_attempts AND tenant_id IS NOT DISTINCT FROM $4 \
         LIMIT 1 FOR UPDATE SKIP LOCKED",
    )
    .bind(VECTORS_PLUGIN)
    .bind(VECTORS_QUEUE)
    .bind(&payload)
    .bind((tenant != DEFAULT_TENANT_ID).then_some(tenant))
    .fetch_optional(&mut *conn)
    .await
    .context("failed to look for a waiting search vector job")?;
    if waiting.is_none() {
        crate::host::enqueue_for_tenant(
            &mut *conn,
            tenant,
            VECTORS_PLUGIN,
            VECTORS_QUEUE,
            &payload,
        )
        .await
        .context("failed to queue the search vectors of a site's type")?;
    }
    Ok(())
}

/// The item type a job of [`VECTORS_QUEUE`] names.
pub(crate) fn vectors_job_type(payload: &serde_json::Value) -> Option<&str> {
    payload.get("type").and_then(serde_json::Value::as_str)
}

/// Build the search vectors of the items of one site's own type again, as a job
/// of [`VECTORS_QUEUE`] asks. In `tenant`'s scope.
///
/// # Errors
///
/// When the statement fails.
pub(crate) async fn rebuild_vectors(
    pool: &PgPool,
    tenant: Option<Uuid>,
    payload: &serde_json::Value,
) -> Result<()> {
    let Some(item_type) = vectors_job_type(payload) else {
        // A kernel-produced payload is always well-formed; discard the rest.
        warn!("malformed search vector job payload; discarding");
        return Ok(());
    };
    let tenant = tenant.unwrap_or(DEFAULT_TENANT_ID);
    crate::search::reindex_type(pool, tenant, item_type)
        .await
        .map(|_| ())
}
