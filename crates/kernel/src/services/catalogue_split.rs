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
use crate::models::ItemType;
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
    const DONE: &str = "SELECT EXISTS (SELECT 1 FROM catalogue_split WHERE kind = $1)";
    let done: bool = sqlx::query_scalar(DONE)
        .bind(kind.as_str())
        .fetch_one(pool)
        .await
        .context("failed to read which definitions are divided")?;
    if done {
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
    let done: bool = sqlx::query_scalar(DONE)
        .bind(kind.as_str())
        .fetch_one(&mut *tx)
        .await
        .context("failed to read which definitions are divided")?;
    Ok((!done).then_some(tx))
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
    /// Types of a plugin whose definition cannot be read now (it is disabled, and
    /// is none of this repository's): left as they are, as if shipped.
    pub unread: Vec<String>,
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
    // text alone.
    let own: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT tenant_id, type::text FROM site_item_type ORDER BY tenant_id, type")
            .fetch_all(&mut *tx)
            .await
            .context("failed to read the sites' own types")?;
    let rows: Vec<ItemType> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM item_type ORDER BY type FOR UPDATE",
        crate::models::item_type::ITEM_TYPE_COLS
    )))
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the item types")?;

    let mut divided = Divided::default();
    for row in rows {
        let name = row.type_name.clone();
        match part_of(&row, declared, &known)? {
            Part::Shipped => divided.shipped += 1,
            Part::Changed(shipped) => {
                divided.copies += copy_to_sites(&mut tx, &shipped, true).await?;
                ItemType::put_shipped_in(&mut tx, &shipped).await?;
                divided.changed.push(name);
            }
            Part::Template => {
                divided.copies += copy_to_sites(&mut tx, &row, false).await?;
                sqlx::query("UPDATE item_type SET template = TRUE WHERE type = $1")
                    .bind(&name)
                    .execute(&mut *tx)
                    .await
                    .context("failed to mark the main site's type")?;
                divided.templates.push(name);
            }
            Part::Unread => {
                warn!(
                    type_name = %name,
                    plugin = %row.plugin,
                    "the plugin of this item type is not enabled, so what it ships cannot be \
                     read: the type is left as it is and counts as shipped"
                );
                divided.unread.push(name);
            }
        }
    }
    for (tenant, item_type) in own {
        crate::host::enqueue_for_tenant(
            &mut *tx,
            tenant,
            VECTORS_PLUGIN,
            VECTORS_QUEUE,
            &serde_json::json!({ "type": item_type }),
        )
        .await
        .context("failed to queue the search vectors of a site's own type")?;
    }
    finish(tx, kind).await?;
    info!(
        shipped = divided.shipped,
        changed = divided.changed.len(),
        templates = divided.templates.len(),
        copies = divided.copies,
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
        Some(shipped) if shipped.same_definition(row) => Part::Shipped,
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
/// for and passed over. How many were given one.
pub(crate) async fn copy_to_sites(
    conn: &mut PgConnection,
    source: &ItemType,
    changed: bool,
) -> Result<u64> {
    let given = sqlx::query(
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
         SELECT 1 FROM given",
    )
    .bind(&source.type_name)
    .bind(&source.plugin)
    .bind(changed)
    .bind(DEFAULT_TENANT_ID)
    .bind(source.definition_sha256())
    .execute(&mut *conn)
    .await
    .with_context(|| format!("failed to give the sites their own '{}'", source.type_name))?;
    Ok(given.rows_affected())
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
    let Some(item_type) = payload.get("type").and_then(serde_json::Value::as_str) else {
        // A kernel-produced payload is always well-formed; discard the rest.
        warn!("malformed search vector job payload; discarding");
        return Ok(());
    };
    let tenant = tenant.unwrap_or(DEFAULT_TENANT_ID);
    crate::search::reindex_type(pool, Some(tenant), item_type)
        .await
        .map(|_| ())
}
