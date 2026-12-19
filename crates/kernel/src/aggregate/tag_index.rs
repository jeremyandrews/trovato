//! The tag index (BG11 part 7): `item_tag_index`, one row per published Live
//! content item and tag it holds, with the item's `created`, for the tag
//! page's keyset read ([`KEYSET_SQL`]).
//!
//! A copy kept for one query, rebuildable from the items' fields, never a
//! second source of truth. Its rows are written in each item write's own
//! transaction (`sync`, from
//! [`crate::content::item_write::apply_row_effects`]), and each row the sync
//! adds or removes moves the tag's [`super::TAGGED`] count by one, through
//! [`super::apply`] in the same transaction: the index and the count move
//! together. An item is listed when it is Live, published and content
//! (`stage_id` is Live, `status = 1`, `kind = 0`), read from the row as the
//! write left it, so whatever changed (its tags, its status, its stage, its
//! date) the rows follow. A tag is listed only when it is a tag of the
//! item's own site.
//!
//! A delete releases the item's rows first (`release`); the foreign keys'
//! cascades are the fallback, which `trovato aggregates rebuild` repairs.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use crate::models::stage::LIVE_STAGE_ID;

/// The tag page's read: the next `$5` entries of tag `$2` on site `$1`
/// after the cursor `($3, $4)`, newest first. `item_tag_index_listing`
/// answers it with one index range read whatever the tag's size; the first
/// page's cursor is [`FIRST_CURSOR`].
pub const KEYSET_SQL: &str = "SELECT created, item_id FROM item_tag_index \
     WHERE tenant_id = $1 AND tag_id = $2 AND (created, item_id) < ($3, $4) \
     ORDER BY created DESC, item_id DESC LIMIT $5";

/// [`KEYSET_SQL`] read backwards, for a "previous" link: the `$5` entries
/// before the cursor, oldest first.
pub const KEYSET_BEFORE_SQL: &str = "SELECT created, item_id FROM item_tag_index \
     WHERE tenant_id = $1 AND tag_id = $2 AND (created, item_id) > ($3, $4) \
     ORDER BY created ASC, item_id ASC LIMIT $5";

/// The cursor before every entry: a first page reads from here.
pub const FIRST_CURSOR: (i64, Uuid) = (i64::MAX, Uuid::max());

/// The tag page's whole statement: `keyset` ([`KEYSET_SQL`] or
/// [`KEYSET_BEFORE_SQL`], read in `order`, `DESC` or `ASC` to match) with
/// each entry's item read by `row_sql`, the gather's own query for one item,
/// which names the entry's id as `k.item_id`. Each entry gives one row, its
/// item's or none.
pub fn page_sql(keyset: &str, row_sql: &str, order: &str) -> String {
    format!(
        "SELECT k.created, k.item_id, row_to_json(t) FROM ({keyset}) k \
         LEFT JOIN LATERAL ({row_sql}) t ON true \
         ORDER BY k.created {order}, k.item_id {order}"
    )
}

/// Whether `definitions` have a field that holds tags.
pub(crate) fn has_tag_fields(definitions: &[FieldDefinition]) -> bool {
    definitions.iter().any(holds_tags)
}

/// Whether the field `definition` holds tags: a `CategoryReference`, or a
/// `RecordReference` to the `category_term` record type (the `blog` type's
/// `field_tags`), both stored as a list of tag ids.
pub(crate) fn holds_tags(definition: &FieldDefinition) -> bool {
    match &definition.field_type {
        FieldType::CategoryReference(_) => true,
        FieldType::RecordReference(target) => target == crate::content::CATEGORY_TERM_RECORD_TYPE,
        _ => false,
    }
}

/// The tag ids `fields` hold in the fields `definitions` say hold tags, each
/// once. A value is read as a reference is: a uuid string, `{"target_id":
/// …}` or `{"value": …}`, or a list of those.
pub(crate) fn tags_in(fields: &Value, definitions: &[FieldDefinition]) -> BTreeSet<Uuid> {
    let mut out = BTreeSet::new();
    for definition in definitions.iter().filter(|d| holds_tags(d)) {
        if let Some(value) = fields.get(&definition.field_name) {
            crate::content::references::ids_in(value, &mut out);
        }
    }
    out
}

/// Make the rows of the items in `items` exactly what each now holds:
/// `(item, tags)` pairs, the tags its fields name. An item that is not Live,
/// published and content holds none; a tag that is not of the item's site is
/// left out. Inside the caller's transaction on `conn`, which holds the
/// items' row locks: one statement for the rows, then one for the counts
/// when a row came or went.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn sync(conn: &mut PgConnection, items: &[(Uuid, BTreeSet<Uuid>)]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = items.iter().map(|(id, _)| *id).collect();
    let (pair_items, pair_tags): (Vec<Uuid>, Vec<Uuid>) = items
        .iter()
        .flat_map(|(id, tags)| tags.iter().map(move |tag| (*id, *tag)))
        .unzip();
    let moved: Vec<(Uuid, i64)> = sqlx::query_as(
        "WITH src AS ( \
             SELECT id, tenant_id, created, \
                    (stage_id = $2 AND status = 1 AND kind = 0) AS listed \
             FROM item WHERE id = ANY($1)), \
         wanted AS ( \
             SELECT DISTINCT t.id AS tag_id, s.id AS item_id, s.created, s.tenant_id \
             FROM unnest($3::uuid[], $4::uuid[]) AS w(item_id, tag_id) \
             JOIN src s ON s.id = w.item_id AND s.listed \
             JOIN category_tag t ON t.id = w.tag_id AND t.tenant_id = s.tenant_id), \
         gone AS ( \
             DELETE FROM item_tag_index x WHERE x.item_id = ANY($1) \
               AND NOT EXISTS (SELECT 1 FROM wanted w \
                               WHERE w.item_id = x.item_id AND w.tag_id = x.tag_id) \
             RETURNING x.tag_id), \
         redated AS ( \
             UPDATE item_tag_index x SET created = w.created, tenant_id = w.tenant_id \
             FROM wanted w \
             WHERE x.item_id = w.item_id AND x.tag_id = w.tag_id \
               AND (x.created <> w.created OR x.tenant_id <> w.tenant_id) \
             RETURNING x.tag_id), \
         added AS ( \
             INSERT INTO item_tag_index (tag_id, item_id, created, tenant_id) \
             SELECT tag_id, item_id, created, tenant_id FROM wanted \
             ON CONFLICT (item_id, tag_id) DO NOTHING \
             RETURNING tag_id) \
         SELECT tag_id, -1::bigint FROM gone UNION ALL SELECT tag_id, 1::bigint FROM added",
    )
    .bind(&ids)
    .bind(LIVE_STAGE_ID)
    .bind(&pair_items)
    .bind(&pair_tags)
    .fetch_all(&mut *conn)
    .await
    .context("failed to write the items' tag index rows")?;
    apply_moves(conn, &moved).await
}

/// The [`super::TAGGED`] deltas of rows added (`1`) or removed (`-1`).
async fn apply_moves(conn: &mut PgConnection, moved: &[(Uuid, i64)]) -> Result<()> {
    if moved.is_empty() {
        return Ok(());
    }
    let deltas: Vec<super::Delta> = moved
        .iter()
        .map(|(tag, amount)| {
            super::Delta::new(super::TAGGED, tag.to_string(), super::PUBLISHED, *amount)
        })
        .collect();
    super::apply(conn, &deltas).await
}

/// Remove the rows of items `ids` on the request's site, which the caller's
/// transaction is about to delete with the same site filter, and their counts.
///
/// The items' rows are locked first, so a write to one of them that is still
/// open (a tagging whose index row is not committed yet) finishes before its
/// rows are read here: its row then goes with the item and its count with it,
/// rather than by the foreign key's cascade with no count moved.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn release(conn: &mut PgConnection, ids: &[Uuid]) -> Result<()> {
    release_where(conn, ids, &crate::tenant_scope::sql_filter("tenant_id")).await
}

/// [`release`] for a delete that takes items `ids` on whichever site they
/// are, such as an account's erasure, which removes its items on every site.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn release_everywhere(conn: &mut PgConnection, ids: &[Uuid]) -> Result<()> {
    release_where(conn, ids, "").await
}

/// [`release`] with `filter` (a site filter's SQL, or nothing) on the lock.
async fn release_where(conn: &mut PgConnection, ids: &[Uuid], filter: &str) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let locked: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM item WHERE id = ANY($1){filter} ORDER BY id FOR UPDATE"
    )))
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
    .context("failed to lock the items to release")?;
    if locked.is_empty() {
        return Ok(());
    }
    let gone: Vec<(Uuid, i64)> = sqlx::query_as(
        "DELETE FROM item_tag_index WHERE item_id = ANY($1) RETURNING tag_id, -1::bigint",
    )
    .bind(&locked)
    .fetch_all(&mut *conn)
    .await
    .context("failed to release the items' tag index rows")?;
    apply_moves(conn, &gone).await
}

/// Make the rows of items `ids` what their stored rows hold now, reading
/// each item's type and fields and its site's field definitions: after a
/// write that moved rows past [`crate::content::item_write::apply_row_effects`]
/// (a stage publish moving items made in the stage to Live), and for a
/// rebuild. The caller's transaction holds the items' row locks.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn refresh(conn: &mut PgConnection, ids: &[Uuid]) -> Result<()> {
    use crate::models::tenant::DEFAULT_TENANT_ID;
    if ids.is_empty() {
        return Ok(());
    }
    let items: Vec<(Uuid, String, Value, Uuid)> =
        sqlx::query_as("SELECT id, type, fields, tenant_id FROM item WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(&mut *conn)
            .await
            .context("failed to read the items to index")?;
    let mut definitions: HashMap<(Uuid, String), Vec<FieldDefinition>> = HashMap::new();
    let mut wanted = Vec::with_capacity(items.len());
    for (id, item_type, fields, tenant) in &items {
        let defs = match definitions.entry((*tenant, item_type.clone())) {
            Entry::Occupied(found) => found.into_mut(),
            Entry::Vacant(slot) => {
                let site = (*tenant != DEFAULT_TENANT_ID).then_some(*tenant);
                slot.insert(
                    crate::content::file_refs::load_field_definitions_on(conn, item_type, site)
                        .await?,
                )
            }
        };
        wanted.push((*id, tags_in(fields, defs)));
    }
    // An id no longer stored holds nothing.
    let stored: HashSet<Uuid> = items.iter().map(|(id, ..)| *id).collect();
    for id in ids {
        if !stored.contains(id) {
            wanted.push((*id, BTreeSet::new()));
        }
    }
    sync(conn, &wanted).await
}

/// How many items one [`rebuild`] transaction indexes.
const REBUILD_BATCH: i64 = 1_000;

/// Rewrite the tag index rows of every item of the site `tenant` (every
/// site when `None`) from the items' fields, walking the items by id, a
/// batch per transaction with the batch's rows locked while it is written.
/// Each row added or removed moves its tag's count in the same transaction.
/// Idempotent; runs online, beside writes. Returns how many items it read.
///
/// # Errors
///
/// A statement's failure; the batches before it stay written.
pub async fn rebuild(pool: &PgPool, tenant: Option<Uuid>) -> Result<u64> {
    let mut items = 0u64;
    let mut after: Option<Uuid> = None;
    loop {
        let mut tx = pool
            .begin()
            .await
            .context("failed to start a tag index batch")?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM item WHERE ($1::uuid IS NULL OR tenant_id = $1) \
               AND ($2::uuid IS NULL OR id > $2) \
             ORDER BY id LIMIT $3 FOR UPDATE",
        )
        .bind(tenant)
        .bind(after)
        .bind(REBUILD_BATCH)
        .fetch_all(&mut *tx)
        .await
        .context("failed to read a batch of items")?;
        let Some(last) = ids.last().copied() else {
            break;
        };
        refresh(&mut tx, &ids).await?;
        tx.commit()
            .await
            .context("failed to commit a tag index batch")?;
        items += ids.len() as u64;
        after = Some(last);
    }
    Ok(items)
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn definitions() -> Vec<FieldDefinition> {
        vec![
            FieldDefinition::new("field_tags", FieldType::CategoryReference("tags".into())),
            FieldDefinition::new("field_ref", FieldType::RecordReference("page".into())),
            FieldDefinition::new(
                "field_terms",
                FieldType::RecordReference("category_term".into()),
            ),
        ]
    }

    #[test]
    fn every_stored_shape_of_a_tag_names_it_once() {
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let tags = |value: Value| tags_in(&json!({ "field_tags": value }), &definitions());
        assert_eq!(tags(json!(a.to_string())), BTreeSet::from([a]));
        assert_eq!(
            tags(json!([{ "target_id": a.to_string() }, b.to_string(), a.to_string()])),
            BTreeSet::from([a, b])
        );
        assert!(tags(json!("not a tag")).is_empty());
        assert!(tags_in(&json!({ "field_ref": a.to_string() }), &definitions()).is_empty());
        assert_eq!(
            tags_in(&json!({ "field_terms": [b.to_string()] }), &definitions()),
            BTreeSet::from([b]),
            "a reference to the category_term record type holds tags"
        );
        assert!(has_tag_fields(&definitions()));
        assert!(!has_tag_fields(&definitions()[1..2]));
    }

    #[test]
    fn the_first_cursor_comes_before_every_entry() {
        assert!((i64::MAX, Uuid::max()) >= (0_i64, Uuid::now_v7()));
        assert_eq!(FIRST_CURSOR, (i64::MAX, Uuid::max()));
    }
}
