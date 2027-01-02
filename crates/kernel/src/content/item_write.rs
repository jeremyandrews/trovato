//! The side effects of writing an item row, in the write's own transaction:
//! [`apply_row_effects`], the one function every writer of an item's fields
//! calls.
//!
//! The writers: `ItemService` creates, updates and stage saves (through
//! `Item::create_with_file_refs`, `Item::update_with_file_refs` and
//! `Item::insert_stage_revision_checked`), `trovato import` (`import::item`),
//! config import of items (`config_storage::direct`), `trovato generate` (and
//! its `--demo` posts, `generate::demo`), a stage publish (`stage::execute`,
//! which moves rows and makes revisions current with its own SQL) and a stage
//! discard (`stage::service`). A deleted item's effects go by
//! `ON DELETE CASCADE`.
//!
//! The effects: the unique field claims (`item_unique`,
//! [`crate::content::unique`]), the item reference index
//! (`item_reference`, [`crate::content::references`]), whose `File` values
//! name the media items [`crate::content::media::adopt_files`] gave their
//! files just before, in the same transaction, and the tag index with
//! its aggregate deltas (`item_tag_index` and `item_aggregate`,
//! [`crate::aggregate`]), and the parent edges of a tag row
//! (`item_tag_parent`, `crate::content::tag_kind::row_effects`, BG11
//! part 12), judged by the category's rules in the same transaction. Later
//! parts add theirs here, beside them, not in each writer.
//!
//! ## Aggregates
//!
//! A write of the row (not a stage revision) whose type has a field that
//! holds tags rewrites the item's tag index rows when its tags, or what
//! decides whether it is listed (its status, stage and date: [`Listing`]),
//! may have changed, and each row added or removed moves its tag's `tagged`
//! count by one ([`crate::aggregate::apply`]). Whether the item is listed is
//! read from the row as the write left it. A writer that knows the row's
//! listing before and after ([`apply_row_effects_listed`]) skips the rewrite
//! when neither the tags nor the listing changed; any other writer's write
//! of the row reads it again. An item delete releases its rows and their
//! counts first ([`crate::aggregate::tag_index`]); the foreign keys'
//! cascades are the fallback.
//!
//! ## Public uses of media
//!
//! The references of a published Live item in no group are the public uses of
//! the media items they show, marked and counted ([`media_uses`]) by the
//! statement that writes them, or by one more when only the item's status or
//! stage may have changed. They move before the tags' counts, in every write,
//! so two writes take the counts' rows in one order.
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
//!
//! ## References
//!
//! The holder's references are the rows of its stage: the row's (its
//! `stage_id`, the Live stage's id for a Live item) or the stage revision's.
//! A write rewrites them when they change. A status change of the row needs
//! nothing here: the `item_reference_published` trigger keeps
//! `source_live_published` on the row's Live rows, whatever writes the
//! status. A publish's moves and a discard's deletes are the stage code's
//! own (`references::move_rows` and `references::drop_stage`), as a
//! publish's moves of unique claims are.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::aggregate::{media_uses, tag_index};
use crate::content::field_values::{FieldValueError, InvalidFieldValues};
use crate::content::references;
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
    /// The menu it is in, for a menu link (`item.menu_name`); `None` for any
    /// other item. A write that names one is checked under the menu's lock
    /// ([`crate::content::menu_tree`]).
    pub menu: Option<&'a str>,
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

/// How often a claim is tried again when a key it was refused is released
/// before its holder could be read.
const CLAIM_ATTEMPTS: usize = 3;

/// What decides whether a row is listed under its tags: its status, its
/// stage and its date ([`apply_row_effects_listed`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listing {
    /// The row's `status`.
    pub status: i16,
    /// The row's `stage_id`.
    pub stage_id: Uuid,
    /// The row's `created`.
    pub created: i64,
}

/// Apply the side effects of one item write, inside its transaction on
/// `conn`, after the write's own statements. The caller holds the item's row
/// lock (`FOR UPDATE`, or the write's own `UPDATE` of the row), so two writes
/// of one item's claims never interleave.
///
/// `old` is the holder's values before the write (the locked row on an
/// update, the stage's previous version on a stage save, `None` on a
/// create); `new` is what the write leaves (`None` when the holder goes: a
/// discarded stage revision). `stage` says which holder the write is.
///
/// A write of the row that leaves the type and fields as they were reads the
/// type's field definitions and rewrites the item's tag index rows when the
/// type has a field that holds tags (two statements, a third when a count
/// moves), since its status or stage may have changed: a writer that knows
/// they did not says so through [`apply_row_effects_listed`], and runs no
/// statement. A stage save that leaves them as they were reads the type's
/// field definitions (one statement), and writes the stage's references when
/// the type has a field that names items: on the stage's first save they are
/// what it continues from Live, and they stay the stage's when Live changes.
/// Any other write takes the type's shared unique lock and then reads the
/// type's field definitions (two statements), whatever the writer read
/// before its transaction: a definition that turns `unique` on takes the
/// lock exclusively (the `item_unique_definition_guard` trigger), so it
/// either committed before and is read here, or waits for this write and
/// then sees its values. The definitions are those of the item's own site,
/// whichever host the write came from. A type with neither a unique field
/// nor a field that names items nor one that holds tags stops there; one
/// whose references and tags are as they were writes none.
///
/// # Errors
///
/// [`InvalidFieldValues`] with a `unique` refusal for each field whose new
/// value another item of the type holds on the item's site; the caller rolls
/// its transaction back. Or a statement's failure.
pub async fn apply_row_effects(
    conn: &mut PgConnection,
    old: Option<ItemRow<'_>>,
    new: Option<ItemRow<'_>>,
    stage: WriteStage,
) -> Result<()> {
    apply_row_effects_listed(conn, old, new, stage, None).await
}

/// [`apply_row_effects`] for the publish of a stage revision into its item. The item held
/// the revision's values already, so while a field is being checked
/// ([`super::unique_check`]) one that another item holds too is not refused: the check
/// finds it.
///
/// # Errors
///
/// As [`apply_row_effects`].
pub async fn publish_row_effects(
    conn: &mut PgConnection,
    old: Option<ItemRow<'_>>,
    new: ItemRow<'_>,
) -> Result<()> {
    row_effects(conn, old, Some(new), WriteStage::Row, None, true).await
}

/// [`apply_row_effects`] for a writer that knows the row's [`Listing`]
/// before and after the write (`listing`, `(before, after)`): when they are
/// equal and the type and fields are as they were, no statement runs.
///
/// # Errors
///
/// As [`apply_row_effects`].
pub async fn apply_row_effects_listed(
    conn: &mut PgConnection,
    old: Option<ItemRow<'_>>,
    new: Option<ItemRow<'_>>,
    stage: WriteStage,
    listing: Option<(Listing, Listing)>,
) -> Result<()> {
    row_effects(conn, old, new, stage, listing, false).await
}

/// [`apply_row_effects_listed`], `published` for [`publish_row_effects`].
async fn row_effects(
    conn: &mut PgConnection,
    old: Option<ItemRow<'_>>,
    new: Option<ItemRow<'_>>,
    stage: WriteStage,
    listing: Option<(Listing, Listing)>,
    published: bool,
) -> Result<()> {
    let Some(new) = new else {
        // The holder went: what it alone held is released. An item delete
        // needs nothing: its claims and references go by the foreign keys'
        // cascades. A discard deletes the stage's references itself.
        if let Some(old) = old {
            release_unheld(conn, old.id).await?;
        }
        return Ok(());
    };
    // A menu link moved, or new: checked under its menu's lock first. No
    // statement for any other item, or for a link whose place stays.
    if let Some(menu) = new.menu {
        let link = crate::content::menu_tree::LinkWrite {
            id: new.id,
            old: old.and_then(|o| o.menu.map(|m| (m, o.fields))),
            new: (menu, new.fields),
        };
        if crate::content::menu_tree::needs_check(&link) {
            crate::content::menu_tree::check_link_write(conn, link).await?;
        }
    }
    // Whether the row's listing under its tags may have moved: a write of
    // the row whose writer did not say it stayed.
    let relisted =
        stage == WriteStage::Row && listing.is_none_or(|(before, after)| before != after);
    // Whether every reader may view it may have moved with its status or stage.
    let reopened = stage == WriteStage::Row
        && listing.is_none_or(|(before, after)| {
            (before.status, before.stage_id) != (after.status, after.stage_id)
        });
    if let Some(old) = old
        && old.item_type == new.item_type
        && (std::ptr::eq(old.fields, new.fields) || old.fields == new.fields)
    {
        // A stage revision's values are compared with what it continues,
        // which is Live's on the stage's first save: its references are
        // written even when they are Live's, so they stay the stage's when
        // Live changes. Its unique claims need nothing.
        if let WriteStage::Pending(stage) = stage {
            let definitions =
                crate::content::file_refs::load_item_field_definitions(conn, new.id, new.item_type)
                    .await?;
            let wanted = references::Held::of(new.fields, &definitions);
            if references::has_reference_fields(&definitions) || wanted.embeds_files() {
                let files = references::file_fields(&definitions);
                references::write(conn, new.id, Some(stage), &wanted, &files).await?;
            }
        } else if relisted {
            // Same references and tags; the status, stage or date may have
            // moved.
            let definitions =
                crate::content::file_refs::load_item_field_definitions(conn, new.id, new.item_type)
                    .await?;
            if reopened && !references::Held::of(new.fields, &definitions).is_empty() {
                media_uses::sync(conn, &[new.id]).await?;
            }
            if tag_index::has_tag_fields(&definitions) {
                let tags = tag_index::tags_in(new.fields, &definitions);
                tag_index::sync(conn, &[(new.id, tags)]).await?;
            }
        }
        return Ok(());
    }
    // With the unique lock, in the same statement, the one a type that becomes
    // a group type waits for (`media_uses::close_type`).
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT pg_advisory_xact_lock_shared(hashtext('item_unique:' || $1)), \
                pg_advisory_xact_lock_shared({})",
        media_uses::type_lock_key("$1")
    )))
    .bind(new.item_type)
    .execute(&mut *conn)
    .await
    .context("failed to take the type's locks")?;
    let (definitions, kind, checked) =
        crate::content::file_refs::load_item_field_definitions_and_kind(
            conn,
            new.id,
            new.item_type,
        )
        .await?;
    let retyped = old.is_some_and(|o| o.item_type != new.item_type);
    // Against the type as it is now: the save may have been checked before a field went
    // and another of its name was made.
    if kind == crate::content::kind::PROFILE_CODE {
        let was = old.map(|o| o.fields);
        crate::content::profile_kind::refuse_a_link_elsewhere(&definitions, was, new.fields)?;
    }
    // A tag row's parents, judged and indexed before anything else of it.
    if kind == crate::content::kind::TAG_CODE && stage == WriteStage::Row {
        crate::content::tag_kind::row_effects(conn, old, new).await?;
    }
    let fields = unique::unique_fields(&definitions);
    if !fields.is_empty() || retyped {
        let lenient = if published { checked } else { BTreeSet::new() };
        let fields = Claimed {
            fields: &fields,
            lenient: &lenient,
        };
        claim_effects(conn, old, new, stage, fields, retyped).await?;
    }
    reference_effects(conn, old, new, stage, &definitions, retyped, reopened).await?;
    tag_effects(conn, old, new, stage, &definitions, retyped, relisted).await
}

/// The tag index rows and `tagged` counts of one write of the row
/// ([`apply_row_effects`]): rewritten when the type holds tags (or the write
/// changed the type) and the tags or the listing may have changed. A stage
/// revision lists nothing until its publish writes the row.
async fn tag_effects(
    conn: &mut PgConnection,
    old: Option<ItemRow<'_>>,
    new: ItemRow<'_>,
    stage: WriteStage,
    definitions: &[trovato_sdk::types::FieldDefinition],
    retyped: bool,
    relisted: bool,
) -> Result<()> {
    if stage != WriteStage::Row {
        return Ok(());
    }
    let holds_tags = tag_index::has_tag_fields(definitions);
    if !holds_tags && !retyped {
        return Ok(());
    }
    let wanted = if holds_tags {
        tag_index::tags_in(new.fields, definitions)
    } else {
        BTreeSet::new()
    };
    let unchanged = match old {
        Some(o) => !retyped && !relisted && tag_index::tags_in(o.fields, definitions) == wanted,
        // A new item: nothing to remove.
        None => wanted.is_empty(),
    };
    if unchanged {
        return Ok(());
    }
    tag_index::sync(conn, &[(new.id, wanted)]).await
}

/// The unique fields a write claims for.
#[derive(Clone, Copy)]
struct Claimed<'a> {
    fields: &'a [UniqueField<'a>],
    /// Those whose value may be another item's too ([`publish_row_effects`]).
    lenient: &'a BTreeSet<String>,
}

/// The unique claims of one write ([`apply_row_effects`]): claim what the
/// new values add, release what no holder of the item holds any more.
async fn claim_effects(
    conn: &mut PgConnection,
    old: Option<ItemRow<'_>>,
    new: ItemRow<'_>,
    stage: WriteStage,
    claimed: Claimed<'_>,
    retyped: bool,
) -> Result<()> {
    let fields = claimed.fields;
    let new_keys = unique::keys_of(fields, new.fields);
    let old_keys = match old {
        Some(o) if !retyped => unique::keys_of(fields, o.fields),
        _ => BTreeSet::new(),
    };
    let added: Vec<(String, String)> = new_keys.difference(&old_keys).cloned().collect();
    if !added.is_empty() {
        claim(conn, new, stage, claimed, added).await?;
    }
    if retyped && stage == WriteStage::Row && !fields.is_empty() {
        // The item's open stage revisions hold their values in the new type
        // too: claimed for their stages before the old type's claims go.
        let names: Vec<&str> = fields.iter().map(|f| f.name).collect();
        for (stage_id, held) in holders(conn, new.id, &names).await? {
            let Some(stage_id) = stage_id else { continue };
            let pending: Vec<(String, String)> = unique::keys_of(fields, &held)
                .difference(&new_keys)
                .cloned()
                .collect();
            if !pending.is_empty() {
                claim(conn, new, WriteStage::Pending(stage_id), claimed, pending).await?;
            }
        }
    }
    if retyped || !old_keys.is_subset(&new_keys) {
        release_unheld_with(conn, new.id, new.item_type, fields).await?;
    }
    Ok(())
}

/// The references of one write ([`apply_row_effects`]): the holder's rows
/// rewritten when its references change. A type with no field that names
/// items, whose text embeds no file before or after, writes nothing; a type change rewrites the rows whatever the new
/// type holds, so the old type's go. The rows a write leaves as they were are
/// marked again when the item was `reopened`: its status or stage may have
/// changed, and with it who sees what the item uses ([`media_uses`]).
async fn reference_effects(
    conn: &mut PgConnection,
    old: Option<ItemRow<'_>>,
    new: ItemRow<'_>,
    stage: WriteStage,
    definitions: &[trovato_sdk::types::FieldDefinition],
    retyped: bool,
    reopened: bool,
) -> Result<()> {
    let wanted = references::Held::of(new.fields, definitions);
    let held = old.map(|o| references::Held::of(o.fields, definitions));
    if !retyped
        && !references::has_reference_fields(definitions)
        && !wanted.embeds_files()
        && !held.as_ref().is_some_and(references::Held::embeds_files)
    {
        return Ok(());
    }
    let files = references::file_fields(definitions);
    let unchanged = match held {
        // A media item made for a file this write attaches has had the
        // item's rows written already (`media::adopt_files`).
        Some(held) => stage == WriteStage::Row && !retyped && held == wanted,
        // A new item: nothing to delete.
        None => wanted.is_empty(),
    };
    if unchanged {
        if reopened && !wanted.is_empty() {
            media_uses::sync_locked(conn, &[new.id]).await?;
        }
        return Ok(());
    }
    references::write(conn, new.id, stage.pending(), &wanted, &files).await?;
    if retyped && stage == WriteStage::Row {
        // The item's open stage revisions hold their values in the new type
        // too: their rows are the new type's references.
        for (stage_id, held) in references::pending_revisions(conn, new.id).await? {
            let held = references::Held::of(&held, definitions);
            references::write(conn, new.id, Some(stage_id), &held, &files).await?;
        }
    }
    Ok(())
}

/// What became of the keys a claim's insert skipped, by who holds each now.
#[derive(Debug, Default, PartialEq, Eq)]
struct Skipped {
    /// The fields whose key another item holds: the write is refused.
    taken: Vec<String>,
    /// Keys this item holds already (another of its holders).
    own: Vec<(String, String)>,
    /// Keys no one holds any more: released after the insert skipped them,
    /// so claimed again.
    released: Vec<(String, String)>,
}

/// Sort the `skipped` keys of item `id` by their `holders` (`(field, key,
/// item)` of each claim found).
fn sort_skipped(
    id: Uuid,
    skipped: Vec<(String, String)>,
    holders: &[(String, String, Uuid)],
) -> Skipped {
    let mut sorted = Skipped::default();
    for key in skipped {
        match holders.iter().find(|h| h.0 == key.0 && h.1 == key.1) {
            Some(h) if h.2 != id => {
                if !sorted.taken.contains(&key.0) {
                    sorted.taken.push(key.0);
                }
            }
            Some(_) => sorted.own.push(key),
            None => sorted.released.push(key),
        }
    }
    sorted
}

/// Claim `added` for `row`, refusing a key another item holds.
async fn claim(
    conn: &mut PgConnection,
    row: ItemRow<'_>,
    stage: WriteStage,
    claimed_for: Claimed<'_>,
    added: Vec<(String, String)>,
) -> Result<()> {
    let mut wanted = added;
    for _ in 0..CLAIM_ATTEMPTS {
        let (names, keys) = split(&wanted);
        // The claim takes the item's site, and exists only with its item:
        // the row is read in the statement that writes the claim.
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
        if claimed.len() == wanted.len() {
            return Ok(());
        }

        // A key not claimed now was held when the insert ran: by this item
        // (another of its holders, or the stage being published), by another
        // item, or by one whose release committed since.
        let claimed: BTreeSet<(String, String)> = claimed.into_iter().collect();
        let skipped: Vec<(String, String)> = wanted
            .into_iter()
            .filter(|k| !claimed.contains(k))
            .collect();
        let (names, keys) = split(&skipped);
        let held: Vec<(String, String, Uuid)> = sqlx::query_as(
            "SELECT u.field, u.value_key, u.item_id FROM item_unique u JOIN item i ON i.id = $1 \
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
        let mut sorted = sort_skipped(row.id, skipped, &held);
        sorted
            .taken
            .retain(|field| !claimed_for.lenient.contains(field));
        if !sorted.taken.is_empty() {
            let refused = sorted
                .taken
                .iter()
                .map(|field| {
                    let label = claimed_for
                        .fields
                        .iter()
                        .find(|f| f.name == field)
                        .map_or(field.as_str(), |f| f.label);
                    FieldValueError::coded(field, unique::UNIQUE, unique::unique_message(label))
                })
                .collect();
            return Err(InvalidFieldValues(refused).into());
        }
        // This item's own. A write of the row takes them over: a stage's
        // claim of a value Live now holds too (a publish, or a Live edit to
        // the value a stage revision has) is Live's from now on.
        if stage == WriteStage::Row && !sorted.own.is_empty() {
            let (names, keys) = split(&sorted.own);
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
        if sorted.released.is_empty() {
            return Ok(());
        }
        wanted = sorted.released;
    }
    anyhow::bail!(
        "unique values of item {} were released and taken again {CLAIM_ATTEMPTS} times while \
         it claimed them",
        row.id
    )
}

/// The fields and keys of `pairs`, as two arrays to bind.
fn split(pairs: &[(String, String)]) -> (Vec<&str>, Vec<&str>) {
    pairs.iter().map(|(f, k)| (f.as_str(), k.as_str())).unzip()
}

/// What each holder of item `id` holds of the fields `names`: its row
/// (`None`) and each open stage revision of it (the stage), with only those
/// fields read.
async fn holders(
    conn: &mut PgConnection,
    id: Uuid,
    names: &[&str],
) -> Result<Vec<(Option<Uuid>, Value)>> {
    sqlx::query_as(
        "SELECT h.stage_id, (SELECT COALESCE(jsonb_object_agg(n, h.fields -> n) \
                                 FILTER (WHERE h.fields ? n), '{}'::jsonb) \
                             FROM unnest($2::text[]) AS n) \
         FROM (SELECT NULL::uuid AS stage_id, fields FROM item WHERE id = $1 \
               UNION ALL SELECT p.stage_id, r.fields FROM stage_item_revision p \
               JOIN item_revision r ON r.id = p.revision_id WHERE p.item_id = $1) h",
    )
    .bind(id)
    .bind(names)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read what the item holds")
}

/// Release the keys item `id` claims that none of its holders (its row and
/// each open stage revision of it) still holds.
async fn release_unheld(conn: &mut PgConnection, id: Uuid) -> Result<()> {
    let item_type: Option<String> = sqlx::query_scalar("SELECT type FROM item WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to read the item's type")?;
    let Some(item_type) = item_type else {
        return Ok(());
    };
    let definitions =
        crate::content::file_refs::load_item_field_definitions(conn, id, &item_type).await?;
    let fields = unique::unique_fields(&definitions);
    release_unheld_with(conn, id, &item_type, &fields).await
}

/// [`release_unheld`] with the item's type and its unique fields known.
///
/// The item's address claims (item type `*`) are never released here: they
/// go when no `url_alias` row of the item holds the address (the
/// `url_alias_claim` trigger), whatever the item's fields hold.
async fn release_unheld_with(
    conn: &mut PgConnection,
    id: Uuid,
    item_type: &str,
    fields: &[UniqueField<'_>],
) -> Result<()> {
    let names: Vec<&str> = fields.iter().map(|f| f.name).collect();
    let held: BTreeSet<(String, String)> = if names.is_empty() {
        BTreeSet::new()
    } else {
        holders(conn, id, &names)
            .await?
            .iter()
            .flat_map(|(_, fields_of)| unique::keys_of(fields, fields_of))
            .collect()
    };
    let held: Vec<(String, String)> = held.into_iter().collect();
    let (names, keys) = split(&held);
    sqlx::query(
        "DELETE FROM item_unique u WHERE u.item_id = $1 AND u.item_type <> '*' \
         AND NOT (u.item_type = $2 \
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

#[cfg(test)]
mod tests {
    use super::*;

    fn key(field: &str, value: &str) -> (String, String) {
        (field.to_string(), value.to_string())
    }

    #[test]
    fn a_skipped_key_no_one_holds_is_claimed_again_not_taken_as_claimed() {
        let me = Uuid::now_v7();
        let other = Uuid::now_v7();
        let sorted = sort_skipped(
            me,
            vec![key("a", "v:1"), key("b", "v:2"), key("c", "v:3")],
            &[
                ("a".to_string(), "v:1".to_string(), me),
                ("b".to_string(), "v:2".to_string(), other),
            ],
        );
        assert_eq!(
            sorted,
            Skipped {
                taken: vec!["b".to_string()],
                own: vec![key("a", "v:1")],
                released: vec![key("c", "v:3")],
            }
        );
    }
}
