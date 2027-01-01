//! The aggregate store (BG11 part 7): `item_aggregate`, maintained counts of
//! items, one row per name, key and access scope.
//!
//! A count is moved by delta inside the item write that changes it, by one
//! function, [`apply`], which [`crate::content::item_write::apply_row_effects`]
//! (and the few writers that move or delete rows past it) call with the deltas
//! each kind computes from the old and new row. Never a trigger: the deltas
//! stay in Rust beside the kind code. Every writer (`ItemService`, `trovato
//! import`, config import of items, a stage publish, `trovato generate`)
//! moves the counts.
//!
//! The store is generic: a name, a key, a scope and a signed amount. A later
//! kind adds its names (submissions) as rows, never as a column. Every key names a per site thing (a tag is one site's); a key
//! whose subject every site shares is written `<tenant_id>:<name>`.
//!
//! The first name is [`TAGGED`]: for each tag (key, the tag's id), the
//! published Live content items holding it (scope [`PUBLISHED`]). Its rows
//! move with the tag index ([`tag_index`]), the tag page's ordered copy.
//! `tagged` cannot match what every reader may see (group rules, per type
//! view permissions and `tap_item_access` hide some published items), so it
//! is shown only to holders of `administer categories` and the bypass, and
//! never on a public page.
//!
//! The second is [`COMMENTS`]: for each item with comment items (key, the
//! host's id), all of them (scope [`ALL`]) and those a visitor of the host
//! sees (scope [`PUBLIC`]). Its `all` row is also the lock a host's thread keys
//! are allocated under ([`crate::content::comment_kind`]).
//!
//! The third is [`MEDIA_PUBLIC_USES`]: for each media item (key, its id), its
//! uses by items every reader may view ([`media_uses`], scope [`ALL`]). The rule
//! that serves files reads it.
//!
//! The fourth is [`MEDIA_USES`]: for each media item (key, its id), every row
//! of `item_reference` that names it, whatever its source, field or stage
//! (scope [`ALL`]). The media item's page shows it beside the list of the
//! items using it, to holders of `administer media`.
//!
//! An item about to be deleted leaves the counts of tags and media uses first
//! (`release`).
//!
//! [`rebuild`] recounts online: `trovato aggregates rebuild [name]`.

pub mod media_uses;
pub mod tag_index;

use std::collections::BTreeMap;
use std::future::Future;

use anyhow::{Context, Result, bail};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// The name of the published Live content items holding a tag, keyed by the
/// tag's id.
pub const TAGGED: &str = "tagged";

/// The name of a media item's public uses, keyed by the media item's id
/// ([`media_uses`]).
pub const MEDIA_PUBLIC_USES: &str = "media_public_uses";

/// The name of every use of a media item, one per row of `item_reference`
/// naming it, keyed by the media item's id ([`media_uses`]).
pub const MEDIA_USES: &str = "media_uses";

/// The scope of a count of published Live content items: what a visitor may
/// at most see.
pub const PUBLISHED: &str = "published";

/// The name of the comment items on an item, keyed by the item's id.
pub const COMMENTS: &str = "comments";

/// How many comments a visitor of the item row named `item` sees: an expression
/// for the select list or the order of a statement over items, which reads one
/// row of the store by its primary key. `item` is an identifier of the
/// caller's own, quoted where it has to be.
pub fn comment_count_sql(item: &str) -> String {
    format!(
        "COALESCE((SELECT _n.value FROM item_aggregate _n WHERE _n.name = '{COMMENTS}' \
         AND _n.key = {item}.id::text AND _n.scope = '{PUBLIC}'), 0)"
    )
}

/// The scope of a count of what a visitor of the subject sees.
pub const PUBLIC: &str = "public";

/// The scope of a count of everything, whoever may see it.
pub const ALL: &str = "all";

/// The names [`rebuild`] knows how to count from their source, each with its
/// scopes.
pub const NAMES: &[(&str, &[&str])] = &[
    (TAGGED, &[PUBLISHED]),
    (COMMENTS, &[ALL, PUBLIC]),
    (MEDIA_PUBLIC_USES, &[ALL]),
    (MEDIA_USES, &[ALL]),
];

/// One change to one count: `amount` added to the row `(name, key, scope)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Delta {
    /// What is counted, e.g. [`TAGGED`].
    pub name: String,
    /// Of what: a per site id, or `<tenant_id>:<name>` for a shared subject.
    pub key: String,
    /// For which readers, e.g. [`PUBLISHED`].
    pub scope: String,
    /// The signed change.
    pub amount: i64,
}

impl Delta {
    /// A change of `amount` to `(name, key, scope)`.
    pub fn new(name: &str, key: impl Into<String>, scope: &str, amount: i64) -> Self {
        Self {
            name: name.to_string(),
            key: key.into(),
            scope: scope.to_string(),
            amount,
        }
    }
}

/// Apply `deltas` inside the caller's transaction on `conn`, in one
/// statement: each row's deltas summed, the rows written in key order (so two
/// writes moving the same rows lock them in the same order), a row inserted
/// when it is not there yet. Deltas that sum to nothing write nothing; no
/// deltas run no statement.
///
/// The row lock each write takes is held until the caller commits: a
/// [`rebuild`] of the key waits for it, and the rebuild's own lock makes the
/// write wait, so no committed delta is lost or counted twice.
///
/// # Errors
///
/// The statement's failure.
pub async fn apply(conn: &mut PgConnection, deltas: &[Delta]) -> Result<()> {
    apply_keyed(conn, deltas, None).await
}

/// [`apply`], writing the deltas of the name `only.0` only for the keys that
/// are the ids of items of the kind `only.1`, in the same statement: a count
/// kept for items of one kind whose source rows name items of any.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn apply_keyed(
    conn: &mut PgConnection,
    deltas: &[Delta],
    only: Option<(&str, i16)>,
) -> Result<()> {
    let mut summed: BTreeMap<(&str, &str, &str), i64> = BTreeMap::new();
    for delta in deltas {
        *summed
            .entry((&delta.name, &delta.key, &delta.scope))
            .or_default() += delta.amount;
    }
    summed.retain(|_, amount| *amount != 0);
    if summed.is_empty() {
        return Ok(());
    }
    let mut names = Vec::with_capacity(summed.len());
    let mut keys = Vec::with_capacity(summed.len());
    let mut scopes = Vec::with_capacity(summed.len());
    let mut amounts = Vec::with_capacity(summed.len());
    for ((name, key, scope), amount) in summed {
        names.push(name);
        keys.push(key);
        scopes.push(scope);
        amounts.push(amount);
    }
    let query = match only {
        None => sqlx::query(
            "INSERT INTO item_aggregate (name, key, scope, value) \
             SELECT * FROM unnest($1::text[], $2::text[], $3::text[], $4::bigint[]) \
             ON CONFLICT (name, key, scope) DO UPDATE \
                 SET value = item_aggregate.value + EXCLUDED.value",
        ),
        // The name and kind first: `$1` and `$2`, the rows after them.
        Some((name, kind)) => sqlx::query(
            "INSERT INTO item_aggregate (name, key, scope, value) \
             SELECT d.name, d.key, d.scope, d.value \
             FROM unnest($3::text[], $4::text[], $5::text[], $6::bigint[]) \
                 WITH ORDINALITY AS d(name, key, scope, value, n) \
             WHERE CASE WHEN d.name <> $1 THEN TRUE \
                   ELSE EXISTS (SELECT 1 FROM item i \
                                WHERE i.id = d.key::uuid AND i.kind = $2) END \
             ORDER BY d.n \
             ON CONFLICT (name, key, scope) DO UPDATE \
                 SET value = item_aggregate.value + EXCLUDED.value",
        )
        .bind(name)
        .bind(kind),
    };
    query
        .bind(&names)
        .bind(&keys)
        .bind(&scopes)
        .bind(&amounts)
        .execute(conn)
        .await
        .context("failed to apply the aggregate deltas")?;
    Ok(())
}

/// The stored value of `(name, key, scope)`; no row is zero.
///
/// # Errors
///
/// The statement's failure.
pub async fn value(pool: &PgPool, name: &str, key: &str, scope: &str) -> Result<i64> {
    let value: Option<i64> = sqlx::query_scalar(
        "SELECT value FROM item_aggregate WHERE name = $1 AND key = $2 AND scope = $3",
    )
    .bind(name)
    .bind(key)
    .bind(scope)
    .fetch_optional(pool)
    .await
    .context("failed to read an aggregate")?;
    Ok(value.unwrap_or(0))
}

/// The stored values of `name` in `scope` for each of `keys`, in one
/// statement; a key with no row is absent (zero).
///
/// # Errors
///
/// The statement's failure.
pub async fn values(
    pool: &PgPool,
    name: &str,
    scope: &str,
    keys: &[String],
) -> Result<std::collections::HashMap<String, i64>> {
    if keys.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT key, value FROM item_aggregate \
         WHERE name = $1 AND scope = $2 AND key = ANY($3)",
    )
    .bind(name)
    .bind(scope)
    .bind(keys)
    .fetch_all(pool)
    .await
    .context("failed to read aggregates")?;
    Ok(rows.into_iter().collect())
}

/// The items whose groups a delete takes with it ([`release`]): they leave the
/// rules of those groups once it is done.
#[derive(Debug, Default)]
#[must_use = "the freed items are counted again after the delete"]
pub(crate) struct Freed(Vec<Uuid>);

impl Freed {
    /// Count the freed items' uses of media again, after the delete.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub(crate) async fn recount(self, conn: &mut PgConnection) -> Result<()> {
        media_uses::sync(conn, &self.0).await
    }
}

/// Take items `ids` on the request's site, which the caller's transaction is
/// about to delete with the same site filter, out of every count: their uses
/// of media, and their tag index rows.
///
/// The items' rows are locked first, so a write to one of them that is still
/// open (a tagging whose index row is not committed yet) finishes before its
/// rows are read here: its row then goes with the item and its count with it,
/// rather than by the foreign key's cascade with no count moved. The content
/// of a group among them that uses media is locked before it, as adding
/// content to a group locks it, and is answered for the caller to count again
/// ([`Freed::recount`]).
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn release(conn: &mut PgConnection, ids: &[Uuid]) -> Result<Freed> {
    release_where(conn, ids, &crate::tenant_scope::sql_filter("tenant_id")).await
}

/// [`release`] for a delete that takes items `ids` on whichever site they
/// are, such as an account's erasure, which removes its items on every site.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn release_everywhere(conn: &mut PgConnection, ids: &[Uuid]) -> Result<Freed> {
    release_where(conn, ids, "").await
}

/// [`release`] with `filter` (a site filter's SQL, or nothing) on the lock.
async fn release_where(conn: &mut PgConnection, ids: &[Uuid], filter: &str) -> Result<Freed> {
    if ids.is_empty() {
        return Ok(Freed::default());
    }
    let freed: Vec<Uuid> = sqlx::query_scalar(
        "SELECT i.id FROM item i WHERE i.id IN (SELECT gc.target_id FROM group_relationship gc \
             WHERE gc.group_id = ANY($1) AND gc.kind = 'content' AND gc.target_type = 'item') \
         AND EXISTS (SELECT 1 FROM item_reference r WHERE r.source_id = i.id) \
         ORDER BY i.kind = 8, i.id FOR NO KEY UPDATE",
    )
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
    .context("failed to lock the content of the groups to delete")?;
    // Their translations go with them, after them (`stage::hosted`).
    let locked: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM item WHERE (id = ANY($1) OR (kind = 8 AND host_id = ANY($1))){filter} \
         ORDER BY kind = 8, id FOR UPDATE"
    )))
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
    .context("failed to lock the items to release")?;
    if locked.is_empty() {
        return Ok(Freed::default());
    }
    // The counts of media before those of tags, as a write of an item moves
    // them (`apply_row_effects`).
    media_uses::release(conn, &locked).await?;
    tag_index::release(conn, &locked).await?;
    Ok(Freed(freed))
}

/// Count `(name, key, scope)` from its source, inside the caller's
/// transaction.
async fn count_source(conn: &mut PgConnection, name: &str, key: &str, scope: &str) -> Result<i64> {
    match (name, scope) {
        (TAGGED, PUBLISHED) => {
            let Ok(tag) = key.parse::<Uuid>() else {
                return Ok(0);
            };
            sqlx::query_scalar("SELECT count(*) FROM item_tag_index WHERE tag_id = $1")
                .bind(tag)
                .fetch_one(conn)
                .await
                .context("failed to count a tag's items")
        }
        (COMMENTS, PUBLIC | ALL) => {
            let Ok(host) = key.parse::<Uuid>() else {
                return Ok(0);
            };
            crate::content::comment_kind::count_source(conn, host, scope).await
        }
        (MEDIA_PUBLIC_USES, ALL) => {
            let Ok(media) = key.parse::<Uuid>() else {
                return Ok(0);
            };
            sqlx::query_scalar(
                "SELECT count(*) FROM item_reference WHERE target_id = $1 AND public_use",
            )
            .bind(media)
            .fetch_one(conn)
            .await
            .context("failed to count a media item's public uses")
        }
        (MEDIA_USES, ALL) => {
            let Ok(media) = key.parse::<Uuid>() else {
                return Ok(0);
            };
            // The source a recount reads: one key's rows, by the primary key,
            // when the key is a media item; any other item has no such count.
            sqlx::query_scalar(
                "SELECT count(*) FROM item_reference WHERE target_id = $1 \
                 AND EXISTS (SELECT 1 FROM item WHERE id = $1 AND kind = $2)",
            )
            .bind(media)
            .bind(crate::content::kind::MEDIA_CODE)
            .fetch_one(conn)
            .await
            .context("failed to count a media item's uses")
        }
        _ => bail!("no source counts the aggregate '{name}' in scope '{scope}'"),
    }
}

/// The scopes `name` is kept in, or an error for a name [`rebuild`] does not
/// know.
fn scopes_of(name: &str) -> Result<&'static [&'static str]> {
    NAMES
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, scopes)| *scopes)
        .with_context(|| {
            let known: Vec<&str> = NAMES.iter().map(|(n, _)| *n).collect();
            format!("unknown aggregate '{name}'; known: {}", known.join(", "))
        })
}

/// Recount `key` of `name` in each scope it is kept in, each scope in its own
/// short transaction: lock the row (`INSERT ... ON CONFLICT DO NOTHING`,
/// then `SELECT ... FOR UPDATE`), count the source, call `between` with the
/// backend pid of the rebuild's connection (once, in the first scope), then
/// write the count. Returns the
/// sum of the values written (the count, for a name kept in one scope).
///
/// A write's delta needs the same row lock: a write that committed before
/// the lock is in the count; one that holds the lock is waited for, and the
/// count, a statement that starts after its commit, sees it; one that comes
/// after applies its delta to the recounted value. `between` is where a test
/// holds the rebuild between its count and its write; [`rebuild`] passes one
/// that returns at once.
///
/// # Errors
///
/// An unknown name, or a statement's failure.
pub async fn rebuild_key_with<F, Fut>(
    pool: &PgPool,
    name: &str,
    key: &str,
    between: F,
) -> Result<i64>
where
    F: FnOnce(i32) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut total = 0;
    let mut between = Some(between);
    for scope in scopes_of(name)? {
        let mut tx = pool.begin().await.context("failed to start a recount")?;
        if name == COMMENTS && !holds_host(&mut tx, key).await? {
            // Deleted, and its counts with it: a row made now would be of
            // nothing.
            return Ok(total);
        }
        // One statement makes the row or locks the one there. Were they two, a
        // row deleted between them, as its item is, would leave none to lock.
        let pid: i32 = sqlx::query_scalar(
            "INSERT INTO item_aggregate (name, key, scope, value) VALUES ($1, $2, $3, 0) \
             ON CONFLICT (name, key, scope) DO UPDATE SET value = item_aggregate.value \
             RETURNING pg_backend_pid()",
        )
        .bind(name)
        .bind(key)
        .bind(scope)
        .fetch_one(&mut *tx)
        .await
        .context("failed to lock an aggregate row")?;
        let counted = count_source(&mut tx, name, key, scope).await?;
        if let Some(between) = between.take() {
            between(pid).await;
        }
        sqlx::query(
            "UPDATE item_aggregate SET value = $4 WHERE name = $1 AND key = $2 AND scope = $3",
        )
        .bind(name)
        .bind(key)
        .bind(scope)
        .bind(counted)
        .execute(&mut *tx)
        .await
        .context("failed to write a recount")?;
        tx.commit().await.context("failed to commit a recount")?;
        total += counted;
    }
    Ok(total)
}

/// Hold the item a count of comments is of until the caller commits, before its
/// count, as every write of a comment does; `false` when there is none.
async fn holds_host(conn: &mut PgConnection, key: &str) -> Result<bool> {
    let Ok(host) = Uuid::parse_str(key) else {
        return Ok(false);
    };
    let held: Option<i32> = sqlx::query_scalar("SELECT 1 FROM item WHERE id = $1 FOR KEY SHARE")
        .bind(host)
        .fetch_optional(conn)
        .await
        .context("failed to hold the item a count is of")?;
    Ok(held.is_some())
}

/// What [`rebuild`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RebuildReport {
    /// Items whose rows were checked: their tag index rows (a rebuild of
    /// [`TAGGED`]), or their uses of media ([`MEDIA_PUBLIC_USES`]).
    pub items: u64,
    /// Keys recounted, by name.
    pub keys: BTreeMap<String, u64>,
    /// Rows deleted because their key names nothing any more.
    pub orphans: u64,
}

/// The next items after `$1`, on every site, that have comments or a count of
/// the name `$3`: at most `$2`, in id order. Each half is a walk of an index:
/// one probe for each item with comments, however many it has, and the counts
/// by key, a UUID as text sorting as the UUID does. `kind = 1` names the index
/// of comments alone: the items with translations have a host key too.
const HOSTS_SQL: &str = "WITH RECURSIVE commented(id, n) AS ( \
         (SELECT host_id, 1 FROM item \
          WHERE kind = 1 AND host_id > $1 ORDER BY host_id LIMIT 1) \
         UNION ALL \
         SELECT next.host_id, c.n + 1 FROM commented c CROSS JOIN LATERAL ( \
             SELECT host_id FROM item \
             WHERE kind = 1 AND host_id > c.id ORDER BY host_id LIMIT 1) next \
         WHERE c.n < $2 \
     ) \
     SELECT id FROM ( \
         SELECT id FROM commented \
         UNION \
         (SELECT key::uuid FROM item_aggregate \
          WHERE name = $3 AND key > $1::text ORDER BY key LIMIT $2) \
     ) h ORDER BY id LIMIT $2";

/// How many keys or items one walk step reads.
const REBUILD_BATCH: i64 = 1_000;

/// Recount `name` (every known name when `None`) online, on the site
/// `tenant` (every site when `None`). For [`TAGGED`], the tag index is
/// rebuilt from the items' fields first ([`tag_index::rebuild`]), then every
/// tag is walked by keyset and recounted ([`rebuild_key_with`]), each in its
/// own short transaction; a row whose tag no longer exists is deleted.
/// For [`COMMENTS`], every item that has comments, or a count of them, is
/// walked the same way. For [`MEDIA_PUBLIC_USES`], every use is marked again,
/// then every media item with a public use or a count is recounted, in the same
/// way.
///
/// # Errors
///
/// An unknown name, or a statement's failure; what was rebuilt before it
/// stays written.
pub async fn rebuild(
    pool: &PgPool,
    name: Option<&str>,
    tenant: Option<Uuid>,
) -> Result<RebuildReport> {
    let names: Vec<&str> = match name {
        Some(name) => {
            scopes_of(name)?;
            vec![name]
        }
        None => NAMES.iter().map(|(n, _)| *n).collect(),
    };
    let mut report = RebuildReport::default();
    for name in names {
        // The two counts of media: the public uses are marked first, and
        // each count reads its own keys.
        if name == MEDIA_PUBLIC_USES || name == MEDIA_USES {
            if name == MEDIA_PUBLIC_USES {
                report.items += media_uses::mark_all(pool, tenant).await?;
            }
            let (mut after, mut keys) = (Uuid::nil(), 0u64);
            loop {
                let page = if name == MEDIA_USES {
                    media_uses::used(pool, tenant, after).await?
                } else {
                    media_uses::counted(pool, tenant, after).await?
                };
                let Some(last) = page.last().copied() else {
                    break;
                };
                for media in page {
                    rebuild_key_with(pool, name, &media.to_string(), |_| async {}).await?;
                    keys += 1;
                }
                after = last;
            }
            report.keys.insert(name.to_string(), keys);
            if tenant.is_none() {
                let gone = sqlx::query(
                    "DELETE FROM item_aggregate a WHERE a.name = $1 AND NOT EXISTS \
                     (SELECT 1 FROM item i WHERE i.id::text = a.key)",
                )
                .bind(name)
                .execute(pool)
                .await
                .context("failed to delete the counts of deleted media items")?;
                report.orphans += gone.rows_affected();
            }
        }
        if name == TAGGED {
            report.items += tag_index::rebuild(pool, tenant).await?;
            let mut after: Option<Uuid> = None;
            let mut keys = 0u64;
            loop {
                let tags: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM item \
                     WHERE category_id IS NOT NULL AND ($1::uuid IS NULL OR id > $1) \
                       AND ($2::uuid IS NULL OR tenant_id = $2) \
                     ORDER BY id LIMIT $3",
                )
                .bind(after)
                .bind(tenant)
                .bind(REBUILD_BATCH)
                .fetch_all(pool)
                .await
                .context("failed to read a batch of tags")?;
                let Some(last) = tags.last().copied() else {
                    break;
                };
                for tag in tags {
                    rebuild_key_with(pool, TAGGED, &tag.to_string(), |_| async {}).await?;
                    keys += 1;
                }
                after = Some(last);
            }
            report.keys.insert(TAGGED.to_string(), keys);
            if tenant.is_none() {
                // A key whose tag is gone: its count names nothing.
                let gone = sqlx::query(
                    "DELETE FROM item_aggregate a WHERE a.name = $1 AND NOT EXISTS \
                     (SELECT 1 FROM item t WHERE t.id::text = a.key AND t.category_id IS NOT NULL)",
                )
                .bind(TAGGED)
                .execute(pool)
                .await
                .context("failed to delete the counts of deleted tags")?;
                report.orphans += gone.rows_affected();
            }
        }
        if name == COMMENTS {
            // The items with comments, or with a count that says so.
            let mut after = Uuid::nil();
            let mut keys = 0u64;
            loop {
                let batch: Vec<Uuid> = sqlx::query_scalar(HOSTS_SQL)
                    .bind(after)
                    .bind(REBUILD_BATCH)
                    .bind(COMMENTS)
                    .fetch_all(pool)
                    .await
                    .context("failed to read a batch of items with comments")?;
                let Some(last) = batch.last().copied() else {
                    break;
                };
                let hosts: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM item WHERE id = ANY($1) \
                     AND ($2::uuid IS NULL OR tenant_id = $2) ORDER BY id",
                )
                .bind(&batch)
                .bind(tenant)
                .fetch_all(pool)
                .await
                .context("failed to read the site's items with comments")?;
                for host in hosts {
                    rebuild_key_with(pool, COMMENTS, &host.to_string(), |_| async {}).await?;
                    keys += 1;
                }
                after = last;
            }
            report.keys.insert(COMMENTS.to_string(), keys);
            if tenant.is_none() {
                // A key whose item is gone, or was deleted while this ran.
                let gone = sqlx::query(
                    "DELETE FROM item_aggregate a WHERE a.name = $1 AND NOT EXISTS \
                     (SELECT 1 FROM item i WHERE i.id::text = a.key)",
                )
                .bind(COMMENTS)
                .execute(pool)
                .await
                .context("failed to delete the comment counts of deleted items")?;
                report.orphans += gone.rows_affected();
            }
        }
    }
    Ok(report)
}

/// [`rebuild`] for the site named `machine_name`, or for every site when
/// `None`.
///
/// # Errors
///
/// No site with the name, an unknown aggregate name, or a statement's
/// failure.
pub async fn rebuild_site(
    pool: &PgPool,
    name: Option<&str>,
    machine_name: Option<&str>,
) -> Result<RebuildReport> {
    let tenant = match machine_name {
        Some(site) => Some(crate::tenant_scope::of_site(pool, site).await?.tenant),
        None => None,
    };
    rebuild(pool, name, tenant).await
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_known_name_has_a_scope() {
        for (name, scopes) in NAMES {
            assert!(!scopes.is_empty(), "{name}");
            assert_eq!(scopes_of(name).expect("known"), *scopes);
        }
        assert!(scopes_of("comments_unknown").is_err());
    }

    #[test]
    fn deltas_order_by_key() {
        let mut deltas = [
            Delta::new(TAGGED, "b", PUBLISHED, 1),
            Delta::new(TAGGED, "a", PUBLISHED, -1),
        ];
        deltas.sort();
        assert_eq!(deltas[0].key, "a");
    }
}
