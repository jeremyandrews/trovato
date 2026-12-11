//! The side effects of writing an item row, in the write's own transaction:
//! [`apply_row_effects`], the one function every writer of an item's fields
//! calls.
//!
//! The writers: `ItemService` creates, updates and stage saves (through
//! `Item::create_with_file_refs`, `Item::update_with_file_refs` and
//! `Item::insert_stage_revision_checked`), `trovato import` (`import::item`),
//! config import of items (`config_storage::direct`), `trovato generate`, a
//! stage publish (`stage::execute`, which moves rows and makes revisions
//! current with its own SQL) and a stage discard (`stage::service`). A
//! deleted item's effects go by `ON DELETE CASCADE`.
//!
//! In this part the one effect is the unique field claims (`item_unique`,
//! [`crate::content::unique`]). Later parts add theirs here, beside them,
//! not in each writer: aggregate deltas, tag parent edges and item
//! references.
//!
//! ## Unique claims
//!
//! An item holds the keys of its row's values (Live, or the stage a new
//! item was made in) and of each open stage revision of it
//! (`stage_item_revision`). A write claims the keys its new values add,
//! with `INSERT ... ON CONFLICT DO NOTHING RETURNING`: a key another item
//! holds is the `unique` refusal of its field ([`InvalidFieldValues`]), and
//! the caller's transaction rolls back. Two concurrent writes of one key
//! meet at the primary key, so one of them is refused, whatever wrote them.
//! A write that drops a value releases its key only when nothing else the
//! item holds still has it, so a Live edit never drops a stage revision's
//! claim, and a discard frees only what the stage alone held.

use std::borrow::Cow;
use std::collections::BTreeSet;

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::{PgConnection, Row};
use trovato_sdk::types::FieldDefinition;
use uuid::Uuid;

use crate::content::field_values::{FieldValueError, InvalidFieldValues};
use crate::content::unique::{self, UniqueField};
use crate::models::stage::LIVE_STAGE_ID;

/// An item row as a write leaves it, or as it was before.
#[derive(Debug, Clone, Copy)]
pub struct ItemRow<'a> {
    /// The item's id.
    pub id: Uuid,
    /// Its type.
    pub item_type: &'a str,
    /// Its field map.
    pub fields: &'a Value,
}

/// Where a write's values are held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteStage {
    /// The item row itself: Live, or the stage a new item was made in (its
    /// `stage_id`). Its claims carry that stage (`NULL` for Live).
    Row,
    /// A stage's pending revision of a Live item (`stage_item_revision`).
    /// Its claims carry the stage.
    Pending(Uuid),
}

impl WriteStage {
    /// The stage a claim made by this write names, when it names one other
    /// than the row's own.
    fn pending(self) -> Option<Uuid> {
        match self {
            Self::Row => None,
            Self::Pending(stage) => Some(stage),
        }
    }
}

/// Apply the side effects of one item write, inside its transaction on
/// `conn`, after the write's own statements.
///
/// `old` is the holder's values before the write (the locked row on an
/// update, the stage's previous version on a stage save, `None` on a
/// create); `new` is what the write leaves (`None` when the holder goes: a
/// discarded stage revision). `stage` says which holder the write is.
/// `definitions` are the field definitions of `new`'s type as the writer
/// read them (of `old`'s when `new` is `None`), or `None` to read them here.
///
/// A write that leaves the type and fields as they were runs no statement;
/// so does any write of a type with no unique field.
///
/// # Errors
///
/// [`InvalidFieldValues`] with a `unique` refusal for each field whose new
/// value another item of the type holds on the item's blog; the caller rolls
/// its transaction back. Or a statement's failure.
pub async fn apply_row_effects(
    conn: &mut PgConnection,
    old: Option<ItemRow<'_>>,
    new: Option<ItemRow<'_>>,
    stage: WriteStage,
    definitions: Option<&[FieldDefinition]>,
) -> Result<()> {
    let Some(new) = new else {
        // The holder went: what it alone held is released. An item delete
        // needs nothing: its claims go by the foreign key's cascade.
        if let Some(old) = old {
            release_unheld(conn, old.id, definitions).await?;
        }
        return Ok(());
    };
    if let Some(old) = old
        && old.item_type == new.item_type
        && old.fields == new.fields
    {
        return Ok(());
    }
    let definitions = match definitions {
        Some(d) => Cow::Borrowed(d),
        None => Cow::Owned(
            crate::content::file_refs::load_field_definitions(conn, new.item_type).await?,
        ),
    };
    let fields = unique::unique_fields(&definitions);
    let retyped = old.is_some_and(|o| o.item_type != new.item_type);
    if fields.is_empty() && !retyped {
        return Ok(());
    }

    let new_keys = unique::keys_of(&fields, new.fields);
    let old_keys = match old {
        Some(o) if !retyped => unique::keys_of(&fields, o.fields),
        _ => BTreeSet::new(),
    };
    let added: Vec<&(String, String)> = new_keys.difference(&old_keys).collect();
    if !added.is_empty() {
        claim(conn, new, stage, &fields, &added).await?;
    }
    if retyped || !old_keys.is_subset(&new_keys) {
        release_unheld_with(conn, new.id, new.item_type, &fields).await?;
    }
    Ok(())
}

/// Claim `added` for `row`, refusing a key another item holds.
async fn claim(
    conn: &mut PgConnection,
    row: ItemRow<'_>,
    stage: WriteStage,
    fields: &[UniqueField<'_>],
    added: &[&(String, String)],
) -> Result<()> {
    let names: Vec<&str> = added.iter().map(|(f, _)| f.as_str()).collect();
    let keys: Vec<&str> = added.iter().map(|(_, k)| k.as_str()).collect();
    // The claim takes the item's blog, and exists only with its item: the
    // row is read in the statement that writes the claim.
    let claimed: Vec<(String, String)> = sqlx::query_as(
        "INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id) \
         SELECT i.tenant_id, $2, u.field, u.value_key, i.id, \
                COALESCE($5, NULLIF(i.stage_id, $6)) \
         FROM item i, unnest($3::text[], $4::text[]) AS u(field, value_key) \
         WHERE i.id = $1 \
         ON CONFLICT DO NOTHING RETURNING field, value_key",
    )
    .bind(row.id)
    .bind(row.item_type)
    .bind(&names)
    .bind(&keys)
    .bind(stage.pending())
    .bind(LIVE_STAGE_ID)
    .fetch_all(&mut *conn)
    .await
    .context("failed to claim unique values")?;
    if claimed.len() == added.len() {
        return Ok(());
    }

    // A key not claimed now is held already: by this item (another of its
    // holders, or the stage being published) or by another item.
    let claimed: BTreeSet<(String, String)> = claimed.into_iter().collect();
    let (names, keys): (Vec<&str>, Vec<&str>) = added
        .iter()
        .filter(|k| !claimed.contains(**k))
        .map(|(f, k)| (f.as_str(), k.as_str()))
        .unzip();
    let held = sqlx::query(
        "SELECT u.field, u.item_id FROM item_unique u JOIN item i ON i.id = $1 \
         WHERE u.tenant_id = i.tenant_id AND u.item_type = $2 \
         AND (u.field, u.value_key) IN \
             (SELECT field, value_key FROM unnest($3::text[], $4::text[]) AS h(field, value_key))",
    )
    .bind(row.id)
    .bind(row.item_type)
    .bind(&names)
    .bind(&keys)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the holders of unique values")?;
    let mut refused: Vec<FieldValueError> = Vec::new();
    for h in &held {
        let field: String = h.get("field");
        let holder: Uuid = h.get("item_id");
        if holder != row.id && !refused.iter().any(|e| e.field == field) {
            let label = fields
                .iter()
                .find(|f| f.name == field)
                .map_or(field.as_str(), |f| f.label);
            refused.push(FieldValueError::coded(
                &field,
                unique::UNIQUE,
                unique::unique_message(label),
            ));
        }
    }
    if !refused.is_empty() {
        return Err(InvalidFieldValues(refused).into());
    }
    // Every one is this item's own. A write of the row takes them over: a
    // stage's claim of a value Live now holds too (a publish, or a Live edit
    // to the value a stage revision has) is Live's from now on.
    if stage == WriteStage::Row {
        sqlx::query(
            "UPDATE item_unique u SET stage_id = NULLIF(i.stage_id, $5) FROM item i \
             WHERE i.id = $1 AND u.item_id = i.id AND u.tenant_id = i.tenant_id \
             AND u.item_type = $2 AND u.stage_id IS DISTINCT FROM NULLIF(i.stage_id, $5) \
             AND (u.field, u.value_key) IN \
                 (SELECT field, value_key FROM unnest($3::text[], $4::text[]) AS h(field, value_key))",
        )
        .bind(row.id)
        .bind(row.item_type)
        .bind(&names)
        .bind(&keys)
        .bind(LIVE_STAGE_ID)
        .execute(&mut *conn)
        .await
        .context("failed to move unique claims to the item row")?;
    }
    Ok(())
}

/// Release the keys item `id` claims that none of its holders (its row and
/// each open stage revision of it) still holds. `definitions` are its type's,
/// or `None` to read them.
async fn release_unheld(
    conn: &mut PgConnection,
    id: Uuid,
    definitions: Option<&[FieldDefinition]>,
) -> Result<()> {
    let item_type: Option<String> = sqlx::query_scalar("SELECT type FROM item WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to read the item's type")?;
    let Some(item_type) = item_type else {
        return Ok(());
    };
    let definitions = match definitions {
        Some(d) => Cow::Borrowed(d),
        None => {
            Cow::Owned(crate::content::file_refs::load_field_definitions(conn, &item_type).await?)
        }
    };
    let fields = unique::unique_fields(&definitions);
    release_unheld_with(conn, id, &item_type, &fields).await
}

/// [`release_unheld`] with the item's type and its unique fields known.
async fn release_unheld_with(
    conn: &mut PgConnection,
    id: Uuid,
    item_type: &str,
    fields: &[UniqueField<'_>],
) -> Result<()> {
    let holders: Vec<Value> = sqlx::query_scalar(
        "SELECT fields FROM item WHERE id = $1 \
         UNION ALL SELECT r.fields FROM stage_item_revision p \
         JOIN item_revision r ON r.id = p.revision_id WHERE p.item_id = $1",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read what the item holds")?;
    let held: BTreeSet<(String, String)> = holders
        .iter()
        .flat_map(|fields_of| unique::keys_of(fields, fields_of))
        .collect();
    let (names, keys): (Vec<&str>, Vec<&str>) =
        held.iter().map(|(f, k)| (f.as_str(), k.as_str())).unzip();
    sqlx::query(
        "DELETE FROM item_unique u WHERE u.item_id = $1 AND NOT (u.item_type = $2 \
         AND (u.field, u.value_key) IN \
             (SELECT field, value_key FROM unnest($3::text[], $4::text[]) AS h(field, value_key)))",
    )
    .bind(id)
    .bind(item_type)
    .bind(&names)
    .bind(&keys)
    .execute(&mut *conn)
    .await
    .context("failed to release unique values")?;
    Ok(())
}

/// Move the claims items `ids` made on stage `from` to stage `to`, as their
/// rows move (a publish of new items, a workflow move): Live is `NULL` on a
/// claim.
pub async fn move_claims(
    conn: &mut PgConnection,
    ids: &[Uuid],
    from: Uuid,
    to: Uuid,
) -> Result<()> {
    sqlx::query(
        "UPDATE item_unique SET stage_id = NULLIF($3, $4) \
         WHERE item_id = ANY($1) AND stage_id IS NOT DISTINCT FROM NULLIF($2, $4)",
    )
    .bind(ids)
    .bind(from)
    .bind(to)
    .bind(LIVE_STAGE_ID)
    .execute(conn)
    .await
    .context("failed to move unique claims")?;
    Ok(())
}
