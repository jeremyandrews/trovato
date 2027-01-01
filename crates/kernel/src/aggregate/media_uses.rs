//! The count of a media item's public uses (BG15 part 6b):
//! [`super::MEDIA_PUBLIC_USES`], which lets a file a public page shows be
//! served by the statement that reads the file (`access::files`).
//!
//! A use is a row of `item_reference`: one field of one item that attaches or
//! embeds a file of the media item. It is public when everyone holding `access
//! content` may view the item by the published step of the item check, which
//! asks no plugin: the item is content, published, on Live, in no group, and
//! no group itself (`public_source`). A use that names the media item itself
//! is never counted, because it shows the file only while the media item is
//! published, on Live and in no group: the exact rule decides those.
//!
//! A row is marked (`item_reference.public_use`) as it is counted, so each
//! write moves the count by what it changed and no more. The writes that may
//! change it: an item's references ([`crate::content::references`]), an item's
//! status or stage ([`crate::content::item_write::apply_row_effects`]), a
//! group's content and the group types ([`crate::group`]), and a delete
//! (`release`). Each holds the lock of the item whose rows it marks.
//!
//! What no write of the kernel did (a plugin's own statement on `item`) leaves
//! the count behind until the item is saved or the count rebuilt: too low only
//! sends the file to the exact rule, and against one too high the file rule
//! reads a marked row's item beside the count.
//!
//! The same writes move [`super::MEDIA_USES`], every row naming a media item
//! whatever its source, field or stage (`apply_counts`): each statement that
//! inserts or deletes rows returns them, and the count moves by what it
//! returned. The parent rows that the children of a deleted menu link move to
//! (`content::menu_tree`) name menu links, never media, and are left out.

use anyhow::{Context, Result};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{ALL, Delta, MEDIA_PUBLIC_USES, MEDIA_USES};
use crate::models::stage::LIVE_STAGE_ID;

/// The `item` row `alias` is one every holder of `access content` may view,
/// whatever plugins and groups the site has: constant SQL.
pub(crate) fn public_source(alias: &str) -> String {
    format!(
        "({alias}.kind = 0 AND {alias}.status = 1 AND {alias}.stage_id = '{LIVE_STAGE_ID}' \
         AND NOT EXISTS (SELECT 1 FROM group_type gt WHERE gt.machine_name = {alias}.type \
             AND (gt.tenant_id IS NULL OR gt.tenant_id = {alias}.tenant_id)) \
         AND NOT EXISTS (SELECT 1 FROM group_relationship gc WHERE gc.target_type = 'item' \
             AND gc.target_id = {alias}.id AND gc.kind = 'content'))"
    )
}

/// How many marked uses [`has_public_use`] reads the items of, at most. Past
/// them the exact rule decides.
const USES_CONFIRMED: i64 = 8;

/// The media item `media` has a public use, said by its count: one read of
/// `item_aggregate` by its primary key. The count is what says so; a marked
/// row's item is then read as it is now, so a count a statement past the
/// kernel left too high opens nothing. The first one confirms it, unless such
/// a statement took that item down: no more than [`USES_CONFIRMED`] are read,
/// however many uses there are, each by the item's primary key. Constant SQL.
pub(crate) fn has_public_use(media: &str) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM item_aggregate a WHERE a.name = '{MEDIA_PUBLIC_USES}' \
             AND a.key = {media}::text AND a.scope = '{ALL}' AND a.value > 0) \
         AND EXISTS (SELECT 1 FROM (SELECT r.source_id FROM item_reference r \
                 WHERE r.target_id = {media} AND r.public_use LIMIT {USES_CONFIRMED}) u \
             WHERE (SELECT s.status = 1 AND s.stage_id = '{LIVE_STAGE_ID}' \
                    FROM item s WHERE s.id = u.source_id)))"
    )
}

/// Move the counts by `moved`, `(media item, signed change)` of each row
/// marked or unmarked. No statement when nothing changed.
pub(crate) async fn apply_moves(conn: &mut PgConnection, moved: &[(Uuid, i64)]) -> Result<()> {
    let deltas: Vec<Delta> = moved
        .iter()
        .map(|(media, amount)| Delta::new(MEDIA_PUBLIC_USES, media.to_string(), ALL, *amount))
        .collect();
    super::apply(conn, &deltas).await
}

/// Move both counts of the media items in `rows`, `(media item, change of
/// its public uses, change of its uses)` for each row of `item_reference`
/// written or deleted: one statement, none when nothing moved. A row names
/// an item of any kind; the count of uses is kept for media items alone.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn apply_counts(conn: &mut PgConnection, rows: &[(Uuid, i64, i64)]) -> Result<()> {
    let mut deltas = Vec::with_capacity(rows.len() * 2);
    for (media, public, all) in rows {
        if *public != 0 {
            deltas.push(Delta::new(
                MEDIA_PUBLIC_USES,
                media.to_string(),
                ALL,
                *public,
            ));
        }
        if *all != 0 {
            deltas.push(Delta::new(MEDIA_USES, media.to_string(), ALL, *all));
        }
    }
    super::apply_keyed(
        conn,
        &deltas,
        Some((MEDIA_USES, crate::content::kind::MEDIA_CODE)),
    )
    .await
}

/// The advisory lock, as an SQL expression, between a write that marks a use by
/// an item of the type `item_type` (an SQL expression) and one that makes the
/// type a group type ([`close_type`]). A marking write holds it shared, taken
/// in a statement before the one that marks, which then reads the group types
/// as they are. Constant SQL.
pub(crate) fn type_lock_key(item_type: &str) -> String {
    format!("hashtext('media_public_use:' || {item_type})")
}

/// Take the lock of [`type_lock_key`] for the types of the items `sources`,
/// in the order of their names.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn lock_types(conn: &mut PgConnection, sources: &[Uuid]) -> Result<()> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT pg_advisory_xact_lock_shared({}) FROM ( \
             SELECT DISTINCT i.type FROM item i WHERE i.id = ANY($1) ORDER BY i.type) t",
        type_lock_key("t.type")
    )))
    .bind(sources)
    .execute(conn)
    .await
    .context("failed to lock the items' types")?;
    Ok(())
}

/// [`sync_locked`] once the types of `sources` are locked ([`lock_types`]).
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn sync(conn: &mut PgConnection, sources: &[Uuid]) -> Result<()> {
    if sources.is_empty() {
        return Ok(());
    }
    lock_types(conn, sources).await?;
    sync_locked(conn, sources).await
}

/// Mark the rows of the items `sources` as each now is, and move the counts:
/// one statement, and one more when a mark changed. The caller's transaction
/// holds the items' row locks and their types' ([`lock_types`]), and has
/// written what changed.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn sync_locked(conn: &mut PgConnection, sources: &[Uuid]) -> Result<()> {
    let moved: Vec<(Uuid, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH src AS MATERIALIZED ( \
             SELECT s.id, s.tenant_id, s.fields, {public} AS public \
             FROM item s WHERE s.id = ANY($1)), \
         wanted AS MATERIALIZED ( \
             SELECT r.target_id, r.source_id, r.field, r.stage_id, \
                    CASE WHEN s.public AND r.stage_id = '{LIVE_STAGE_ID}' \
                              AND r.tenant_id = s.tenant_id \
                         THEN NOT {named} ELSE FALSE END AS public_use \
             FROM item_reference r JOIN src s ON s.id = r.source_id) \
         UPDATE item_reference r SET public_use = w.public_use FROM wanted w \
         WHERE r.target_id = w.target_id AND r.source_id = w.source_id AND r.field = w.field \
           AND r.stage_id = w.stage_id AND r.public_use <> w.public_use \
         RETURNING r.target_id, CASE WHEN r.public_use THEN 1 ELSE -1 END::bigint",
        public = public_source("s"),
        named = crate::access::files::names_uuid("s.fields -> r.field", "r.target_id"),
    )))
    .bind(sources)
    .fetch_all(&mut *conn)
    .await
    .context("failed to mark the items' public uses of media")?;
    apply_moves(conn, &moved).await
}

/// [`sync`] for a writer that changed what surrounds the items (a group) and
/// not the items: those of `sources` that use anything are locked first, in
/// the order of `stage::hosted`.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn lock_and_sync(conn: &mut PgConnection, sources: &[Uuid]) -> Result<()> {
    if sources.is_empty() {
        return Ok(());
    }
    let locked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT i.id FROM item i WHERE i.id = ANY($1) \
         AND EXISTS (SELECT 1 FROM item_reference r WHERE r.source_id = i.id) \
         ORDER BY i.kind = 8, i.id FOR NO KEY UPDATE",
    )
    .bind(sources)
    .fetch_all(&mut *conn)
    .await
    .context("failed to lock the items whose groups changed")?;
    sync(conn, &locked).await
}

/// Take a new group type's item type into account: an item of it is a group
/// from now on, so no use by one is public; those of the site `owner`, which
/// owns the type, or of every site for a type of the network (`None`).
/// `item_type`'s group type row is written and not committed yet. A write of an
/// item of the type that did not see it is waited for, and one that comes later
/// waits for this transaction and then sees it; writes of items of other types
/// go on beside it.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn close_type(
    conn: &mut PgConnection,
    item_type: &str,
    owner: Option<Uuid>,
) -> Result<()> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT pg_advisory_xact_lock({})",
        type_lock_key("$1::text")
    )))
    .bind(item_type)
    .execute(&mut *conn)
    .await
    .context("failed to wait for the writes of the type's items")?;
    let users: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT r.source_id FROM item_reference r JOIN item s ON s.id = r.source_id \
         WHERE r.public_use AND s.type = $1 AND ($2::uuid IS NULL OR s.tenant_id = $2)",
    )
    .bind(item_type)
    .bind(owner)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the uses by items of a new group type")?;
    if users.is_empty() {
        return Ok(());
    }
    sync_locked(conn, &users).await
}

/// Take the items `ids`, about to be deleted and locked by the caller, out of
/// the counts: the media items they use lose their uses, and the counts of
/// those among them that are media items go.
///
/// # Errors
///
/// A statement's failure.
pub(super) async fn release(conn: &mut PgConnection, ids: &[Uuid]) -> Result<()> {
    let gone: Vec<(Uuid, i64)> = sqlx::query_as(
        "UPDATE item_reference SET public_use = FALSE \
         WHERE source_id = ANY($1) AND public_use RETURNING target_id, -1::bigint",
    )
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
    .context("failed to release the items' uses of media")?;
    apply_moves(conn, &gone).await?;
    // Every row the items hold goes with them, by the foreign key's cascade:
    // each is one use less of its target, unless the target goes too.
    let used: Vec<(Uuid, i64, i64)> = sqlx::query_as(
        "SELECT target_id, 0::bigint, -1::bigint FROM item_reference \
         WHERE source_id = ANY($1) AND NOT target_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the items' uses of media")?;
    apply_counts(conn, &used).await?;
    sqlx::query(
        "DELETE FROM item_aggregate WHERE name = ANY($1) \
         AND key = ANY(SELECT id::text FROM unnest($2::uuid[]) AS t(id))",
    )
    .bind([MEDIA_PUBLIC_USES, MEDIA_USES])
    .bind(ids)
    .execute(conn)
    .await
    .context("failed to delete the counts of deleted media items")?;
    Ok(())
}

/// How many items one [`mark_all`] transaction marks, and how many media items
/// one [`counted`] page holds.
const REBUILD_BATCH: i64 = 1_000;

/// Mark the uses by every item of the site `tenant` (every site when `None`),
/// walking the items that use anything by id, a batch at a time with its rows
/// locked, translations in a transaction of their own (`stage::hosted`). Runs online, beside writes. Returns how many items it read.
///
/// # Errors
///
/// A statement's failure; the batches before it stay written.
pub(super) async fn mark_all(pool: &PgPool, tenant: Option<Uuid>) -> Result<u64> {
    let mut items = 0;
    let mut after = Uuid::nil();
    loop {
        let page: Vec<(Uuid, bool)> = sqlx::query_as(
            "SELECT i.id, i.kind = 8 FROM item i \
             WHERE i.id > $1 AND ($2::uuid IS NULL OR i.tenant_id = $2) \
             AND EXISTS (SELECT 1 FROM item_reference r WHERE r.source_id = i.id) \
             ORDER BY i.id LIMIT $3",
        )
        .bind(after)
        .bind(tenant)
        .bind(REBUILD_BATCH)
        .fetch_all(pool)
        .await
        .context("failed to read a batch of items")?;
        let Some((last, _)) = page.last().copied() else {
            return Ok(items);
        };
        for ids in crate::stage::hosted::in_lock_order(&page) {
            let mut tx = pool.begin().await.context("failed to start a batch")?;
            // One deleted since the page was read is not there to mark.
            let locked: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM item WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE",
            )
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await
            .context("failed to lock a batch of items")?;
            sync(&mut tx, &locked).await?;
            tx.commit().await.context("failed to commit a batch")?;
            items += locked.len() as u64;
        }
        after = last;
    }
}

/// The next media items of the site `tenant` (every site when `None`) after
/// `after` with a public use or a count, by id: what a rebuild recounts.
///
/// # Errors
///
/// The statement's failure.
pub(super) async fn counted(pool: &PgPool, tenant: Option<Uuid>, after: Uuid) -> Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT i.id FROM item i WHERE i.id > $1 AND ($2::uuid IS NULL OR i.tenant_id = $2) \
         AND (EXISTS (SELECT 1 FROM item_reference r WHERE r.target_id = i.id AND r.public_use) \
              OR EXISTS (SELECT 1 FROM item_aggregate a WHERE a.name = $3 \
                         AND a.key = i.id::text AND a.scope = $4)) \
         ORDER BY i.id LIMIT $5",
    )
    .bind(after)
    .bind(tenant)
    .bind(MEDIA_PUBLIC_USES)
    .bind(ALL)
    .bind(REBUILD_BATCH)
    .fetch_all(pool)
    .await
    .context("failed to read a page of media items")
}

/// The next items of the site `tenant` (every site when `None`) after `after`
/// that something uses or that have a count of uses, by id: what a rebuild of
/// [`MEDIA_USES`] recounts.
///
/// # Errors
///
/// The statement's failure.
pub(super) async fn used(pool: &PgPool, tenant: Option<Uuid>, after: Uuid) -> Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT i.id FROM item i WHERE i.id > $1 AND ($2::uuid IS NULL OR i.tenant_id = $2) \
         AND ((i.kind = $6 AND EXISTS (SELECT 1 FROM item_reference r WHERE r.target_id = i.id)) \
              OR EXISTS (SELECT 1 FROM item_aggregate a WHERE a.name = $3 \
                         AND a.key = i.id::text AND a.scope = $4)) \
         ORDER BY i.id LIMIT $5",
    )
    .bind(after)
    .bind(tenant)
    .bind(MEDIA_USES)
    .bind(ALL)
    .bind(REBUILD_BATCH)
    .bind(crate::content::kind::MEDIA_CODE)
    .fetch_all(pool)
    .await
    .context("failed to read a page of used items")
}
