//! Undo a whole stage publish (B432).
//!
//! A publish keeps, in its record (`stage_publish.undo`), what Live held
//! before it for every entry it wrote: one [`UndoEntry`] per entry of each
//! review group, written by the group's kind
//! ([`GroupKind::snapshot_before`](super::groups::GroupKind::snapshot_before))
//! in the publish's own transaction before its first write.
//!
//! An undo never writes Live itself. It builds a generated stage holding the
//! inverse, each entry put back by its kind
//! ([`GroupKind::restore`](super::groups::GroupKind::restore)): a
//! pending revision carrying the replaced revision's values for an item the
//! publish changed, a deletion record for an item, alias or menu link the
//! publish created, and the rows a publish deleted with their original ids.
//! That stage is then reviewed and published by the one publish engine
//! (`plan_publish` and its executor), so a Live edit made since the publish
//! is a `live_modified` conflict like any other, skipped unless the editor
//! chooses Overwrite.
//!
//! A new group kind adds its own pair of functions; the record's shape does
//! not change. A record naming a kind this build does not have, or an entry
//! its kind kept nothing for, cannot be undone, and the undo says so before
//! anything is written.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::groups::{ReviewEntry, ReviewGroup, group_kinds};
use super::plan::{ITEM, MENU_LINK, URL_ALIAS};
use super::review::{EntryOutcome, ItemChange, StageRequestError, StageReview};
use crate::models::stage::LIVE_STAGE_ID;

/// What Live held before a publish wrote one entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoEntry {
    /// The entry's group kind (`items`, `url_aliases`, ...).
    pub kind: String,
    /// The entry's key in its review.
    pub key: String,
    /// What the kind kept; `None` when it keeps nothing, and the publish
    /// cannot be undone.
    #[serde(default)]
    pub before: Option<Value>,
}

/// Where an undo's inverse is put.
#[derive(Debug, Clone, Copy)]
pub struct RestoreTarget {
    /// The generated stage.
    pub stage_id: Uuid,
    /// Who asks for the undo, when it is a user (`None` for the command
    /// line's operator).
    pub user_id: Option<Uuid>,
    /// The publish being undone.
    pub publish_id: Uuid,
    /// When (Unix seconds).
    pub now: i64,
}

/// What each kind keeps of the entries `groups` of `review` that publish,
/// read in the publish's transaction on `conn` before it writes anything.
pub(crate) async fn snapshot_entries(
    conn: &mut PgConnection,
    review: &StageReview,
    groups: &[ReviewGroup],
) -> Result<Vec<UndoEntry>> {
    let kinds = group_kinds();
    let mut out = Vec::new();
    for group in groups {
        let kind = kinds.iter().find(|k| k.kind() == group.kind);
        for entry in group
            .entries
            .iter()
            .filter(|e| e.outcome == EntryOutcome::Publishes)
        {
            let before = match kind {
                Some(kind) => kind.snapshot_before(conn, review, entry).await?,
                None => None,
            };
            out.push(UndoEntry {
                kind: group.kind.clone(),
                key: entry.key.clone(),
                before,
            });
        }
    }
    Ok(out)
}

/// The refusal of an undo, in a sentence for the person who asked.
pub(crate) fn refused(message: impl Into<String>) -> anyhow::Error {
    StageRequestError::Refused(message.into()).into()
}

/// Why `entries` cannot be undone by this build, if they cannot: a kind it
/// does not have, or an entry its kind kept nothing for. Checked before
/// anything is written, so an undo is whole or not at all.
pub(crate) fn undoable(entries: &[UndoEntry]) -> Result<()> {
    let kinds = group_kinds();
    for entry in entries {
        if !kinds.iter().any(|k| k.kind() == entry.kind) {
            return Err(refused(format!(
                "This publish changed entries of the kind \u{201c}{}\u{201d}, which this version \
                 of the site no longer has, so it cannot be undone. Nothing was changed.",
                entry.kind
            )));
        }
        if entry.before.is_none() {
            return Err(refused(format!(
                "This publish did not keep what {} replaced, so it cannot be undone. Nothing \
                 was changed.",
                entry.key
            )));
        }
    }
    Ok(())
}

/// Put every entry's inverse into `target`'s stage, each by its kind.
pub(crate) async fn restore_entries(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    entries: &[UndoEntry],
) -> Result<()> {
    undoable(entries)?;
    let kinds = group_kinds();
    // Rows a publish deleted come back first: an alias or menu link the
    // undo restores may hang under a restored link.
    let mut ordered: Vec<&UndoEntry> = entries.iter().collect();
    ordered.sort_by_key(|e| e.kind != "deletions");
    for entry in ordered {
        if let Some(kind) = kinds.iter().find(|k| k.kind() == entry.kind) {
            kind.restore(conn, target, entry).await?;
        }
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// The kernel kinds' snapshots
// ─────────────────────────────────────────────────────────────────────────────

/// An item entry: a new item keeps the revision the publish left current (an
/// undo deletes it only while Live still has that one), a pending revision
/// keeps the Live revision it replaced and the one it made current.
pub(crate) fn items_before(review: &StageReview, entry: &ReviewEntry) -> Option<Value> {
    let item = review.items.iter().find(|i| i.key == entry.key)?;
    match item.change {
        ItemChange::New => Some(json!({
            "change": "new",
            "item": item.id,
            "title": item.title,
            "after_revision": item.revision_id,
        })),
        ItemChange::Changed => Some(json!({
            "change": "changed",
            "item": item.id,
            "title": item.title,
            "revision": item.live_revision_id?,
            "after_revision": item.revision_id,
        })),
        ItemChange::Deleted => None,
    }
}

/// A staged alias moved to Live: Live had no such row.
pub(crate) fn alias_before(review: &StageReview, entry: &ReviewEntry) -> Option<Value> {
    let alias = review.aliases.iter().find(|a| a.key == entry.key)?;
    Some(json!({ "change": "new", "id": alias.id, "path": alias.alias }))
}

/// A staged menu link moved to Live: Live had no such row.
pub(crate) fn menu_link_before(review: &StageReview, entry: &ReviewEntry) -> Option<Value> {
    let link = review.menu_links.iter().find(|l| l.key == entry.key)?;
    Some(json!({ "change": "new", "id": link.id, "title": link.title }))
}

/// One row of `table` by id, as JSON, or `None`.
async fn row_json(conn: &mut PgConnection, table: Table, id: Uuid) -> Result<Option<Value>> {
    sqlx::query_scalar::<_, Value>(table.select_one())
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .with_context(|| format!("failed to keep the {} row", table.name()))
}

/// The tables an undo copies rows of, each with its constant statements.
#[derive(Debug, Clone, Copy)]
enum Table {
    Item,
    UrlAlias,
    MenuLink,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Table::Item => "item",
            Table::UrlAlias => "url_alias",
            Table::MenuLink => "menu_link",
        }
    }

    fn select_one(self) -> &'static str {
        match self {
            Table::Item => "SELECT to_jsonb(t) FROM item t WHERE t.id = $1",
            Table::UrlAlias => "SELECT to_jsonb(t) FROM url_alias t WHERE t.id = $1",
            Table::MenuLink => "SELECT to_jsonb(t) FROM menu_link t WHERE t.id = $1",
        }
    }

    fn insert(self) -> &'static str {
        match self {
            Table::Item => "INSERT INTO item SELECT * FROM jsonb_populate_record(NULL::item, $1)",
            Table::UrlAlias => {
                "INSERT INTO url_alias SELECT * FROM jsonb_populate_record(NULL::url_alias, $1)"
            }
            Table::MenuLink => {
                "INSERT INTO menu_link SELECT * FROM jsonb_populate_record(NULL::menu_link, $1)"
            }
        }
    }
}

/// A deletion entry: the whole row of what went, and for an item what went
/// with it (its revisions, the record of which were published from a stage,
/// its translations, and the Live aliases and menu links its delete took).
pub(crate) async fn deletion_before(
    conn: &mut PgConnection,
    review: &StageReview,
    entry: &ReviewEntry,
) -> Result<Option<Value>> {
    let Some(d) = review.deletions.iter().find(|d| d.key == entry.key) else {
        return Ok(None);
    };
    let id = Uuid::parse_str(&d.entity_id).ok();
    Ok(match (d.entity_type.as_str(), id) {
        (ITEM, Some(id)) => {
            let Some(row) = row_json(conn, Table::Item, id).await? else {
                // Not there to delete: nothing to bring back.
                return Ok(Some(
                    json!({ "change": "deleted", "entity": ITEM, "gone": true }),
                ));
            };
            let revisions: Vec<Value> = sqlx::query_scalar(
                "SELECT to_jsonb(r) FROM item_revision r WHERE r.item_id = $1 ORDER BY r.created, r.id",
            )
            .bind(id)
            .fetch_all(&mut *conn)
            .await
            .context("failed to keep the deleted item's revisions")?;
            let published: Vec<Value> = sqlx::query_scalar(
                "SELECT to_jsonb(p) FROM stage_published_revision p WHERE p.item_id = $1",
            )
            .bind(id)
            .fetch_all(&mut *conn)
            .await
            .context("failed to keep the deleted item's published revisions")?;
            // Translations are a plugin's table, kept when it is installed.
            let has_translations: bool =
                sqlx::query_scalar("SELECT to_regclass('item_translation') IS NOT NULL")
                    .fetch_one(&mut *conn)
                    .await
                    .context("failed to look for translations")?;
            let translations: Vec<Value> = if has_translations {
                sqlx::query_scalar(
                    "SELECT to_jsonb(t) FROM item_translation t WHERE t.item_id = $1 \
                     ORDER BY t.language",
                )
                .bind(id)
                .fetch_all(&mut *conn)
                .await
                .context("failed to keep the deleted item's translations")?
            } else {
                Vec::new()
            };
            let alias_ids: Vec<Uuid> = d.takes_with_aliases.iter().map(|a| a.id).collect();
            let aliases: Vec<Value> = sqlx::query_scalar(
                "SELECT to_jsonb(t) FROM url_alias t WHERE t.id = ANY($1) AND t.stage_id = $2 \
                 ORDER BY t.id",
            )
            .bind(&alias_ids)
            .bind(LIVE_STAGE_ID)
            .fetch_all(&mut *conn)
            .await
            .context("failed to keep the deleted item's aliases")?;
            let link_ids: Vec<Uuid> = d.takes_with_menu_links.iter().map(|l| l.id).collect();
            let menu_links: Vec<Value> = sqlx::query_scalar(
                "SELECT to_jsonb(t) FROM menu_link t WHERE t.id = ANY($1) AND t.stage_id = $2 \
                 ORDER BY t.id",
            )
            .bind(&link_ids)
            .bind(LIVE_STAGE_ID)
            .fetch_all(&mut *conn)
            .await
            .context("failed to keep the deleted item's menu links")?;
            Some(json!({
                "change": "deleted",
                "entity": ITEM,
                "title": d.label,
                "row": row,
                "revisions": revisions,
                "published": published,
                "translations": translations,
                "aliases": aliases,
                "menu_links": menu_links,
            }))
        }
        (URL_ALIAS, Some(id)) => {
            let row = row_json(conn, Table::UrlAlias, id).await?;
            Some(json!({ "change": "deleted", "entity": URL_ALIAS, "title": d.label, "row": row }))
        }
        (MENU_LINK, Some(id)) => {
            let row = row_json(conn, Table::MenuLink, id).await?;
            Some(json!({ "change": "deleted", "entity": MENU_LINK, "title": d.label, "row": row }))
        }
        // A record of a kind the publish only discards changed nothing on
        // Live: there is nothing to put back.
        _ => Some(json!({ "change": "deleted", "entity": d.entity_type, "discarded": true })),
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// The kernel kinds' restores
// ─────────────────────────────────────────────────────────────────────────────

/// `entry.before`, or the refusal.
fn before(entry: &UndoEntry) -> Result<&Value> {
    entry
        .before
        .as_ref()
        .ok_or_else(|| refused(format!("nothing was kept of {}", entry.key)))
}

/// A UUID field of `value`.
fn uuid_at(value: &Value, field: &str) -> Option<Uuid> {
    value
        .get(field)
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
}

/// Record in `target`'s stage the deletion of `entity_type` `id`, against
/// Live revision `base` when one is known.
async fn record_deletion(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    entity_type: &str,
    id: Uuid,
    base: Option<Uuid>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at, deleted_by, \
         base_revision_id) VALUES ($1, $2, $3, $4, \
         (SELECT id FROM users WHERE id = $5), $6) ON CONFLICT DO NOTHING",
    )
    .bind(target.stage_id)
    .bind(entity_type)
    .bind(id.to_string())
    .bind(target.now)
    .bind(target.user_id)
    .bind(base)
    .execute(&mut *conn)
    .await
    .with_context(|| format!("failed to record the undo's deletion of {entity_type} {id}"))?;
    Ok(())
}

/// Put back an item entry: delete a new item (against the revision the
/// publish left current), or stage a revision of a changed one carrying
/// the values of the revision it replaced, based on the one it made
/// current, so a Live save since is a `live_modified` conflict.
pub(crate) async fn restore_item(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    entry: &UndoEntry,
) -> Result<()> {
    let before = before(entry)?;
    let item = uuid_at(before, "item").ok_or_else(|| refused("an item entry names no item"))?;
    let after = uuid_at(before, "after_revision");
    match before.get("change").and_then(Value::as_str) {
        Some("new") => record_deletion(conn, target, ITEM, item, after).await,
        Some("changed") => {
            let revision = uuid_at(before, "revision")
                .ok_or_else(|| refused("a changed item entry names no revision"))?;
            restore_revision(conn, target, item, revision, after).await
        }
        _ => Err(refused(format!("{} is not an item entry", entry.key))),
    }
}

/// Stage, in `target`, a revision of Live item `item` carrying the values of
/// its revision `revision`, based on `after`.
async fn restore_revision(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    item: Uuid,
    revision: Uuid,
    after: Option<Uuid>,
) -> Result<()> {
    // The item row first, as every stage save of an item locks it.
    let live: Option<(String, Value)> =
        sqlx::query_as("SELECT type, fields FROM item WHERE id = $1 AND stage_id = $2 FOR UPDATE")
            .bind(item)
            .bind(LIVE_STAGE_ID)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to lock the item an undo puts back")?;
    let Some((item_type, live_fields)) = live else {
        // Deleted from Live since: there is no item to give its old
        // revision back to, and nothing on Live to overwrite.
        return Ok(());
    };
    let old: Option<(Uuid, Value)> = sqlx::query_as(
        "SELECT author_id, fields FROM item_revision WHERE id = $1 AND item_id = $2",
    )
    .bind(revision)
    .bind(item)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the revision an undo puts back")?;
    let Some((old_author, fields)) = old else {
        return Err(refused(format!(
            "The revision of item {item} this publish replaced has been deleted since, so the \
             publish cannot be undone. Nothing was changed."
        )));
    };
    let author = match target.user_id {
        Some(user) => sqlx::query_scalar::<_, Uuid>("SELECT id FROM users WHERE id = $1")
            .bind(user)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to read the undoing user")?
            .unwrap_or(old_author),
        None => old_author,
    };
    let new_revision = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, \
         moderation_state, tenant_id, stage_id, retention_days) \
         SELECT $1, i.id, $3, r.title, r.status, r.fields, $4, $5, r.moderation_state, \
         i.tenant_id, $6, i.retention_days \
         FROM item i JOIN item_revision r ON r.id = $7 AND r.item_id = i.id WHERE i.id = $2",
    )
    .bind(new_revision)
    .bind(item)
    .bind(author)
    .bind(target.now)
    .bind(format!("Undo of publish {}", target.publish_id))
    .bind(target.stage_id)
    .bind(revision)
    .execute(&mut *conn)
    .await
    .context("failed to stage the revision an undo puts back")?;
    crate::models::Item::point_stage_at(
        conn,
        target.stage_id,
        item,
        new_revision,
        after,
        author,
        target.now,
    )
    .await?;
    crate::content::item_write::apply_row_effects(
        conn,
        Some(crate::content::item_write::ItemRow {
            id: item,
            item_type: &item_type,
            fields: &live_fields,
        }),
        Some(crate::content::item_write::ItemRow {
            id: item,
            item_type: &item_type,
            fields: &fields,
        }),
        crate::content::item_write::WriteStage::Pending(target.stage_id),
    )
    .await
}

/// Put back an alias or menu link the publish moved to Live: delete it.
pub(crate) async fn restore_new_row(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    entry: &UndoEntry,
    entity_type: &str,
) -> Result<()> {
    let id = uuid_at(before(entry)?, "id")
        .ok_or_else(|| refused(format!("{} names no row", entry.key)))?;
    record_deletion(conn, target, entity_type, id, None).await
}

/// `row` placed on stage `stage`.
fn on_stage(row: &Value, stage: Uuid) -> Value {
    let mut row = row.clone();
    if let Some(object) = row.as_object_mut() {
        object.insert("stage_id".to_string(), json!(stage));
    }
    row
}

/// Insert `row` into `table` on `target`'s stage, with its original id.
async fn insert_row(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    table: Table,
    row: &Value,
) -> Result<()> {
    sqlx::query(table.insert())
        .bind(on_stage(row, target.stage_id))
        .execute(&mut *conn)
        .await
        .with_context(|| {
            format!(
                "failed to put a {} row back on the undo stage",
                table.name()
            )
        })?;
    Ok(())
}

/// Insert menu link rows on `target`'s stage, parents before children; a
/// parent that is nowhere any more leaves the link at the top level.
async fn insert_links(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    links: &[Value],
) -> Result<()> {
    let ids: Vec<Uuid> = links.iter().filter_map(|l| uuid_at(l, "id")).collect();
    let mut pending: Vec<Value> = links.to_vec();
    let mut inserted: Vec<Uuid> = Vec::new();
    for _ in 0..=links.len() {
        if pending.is_empty() {
            break;
        }
        let mut rest = Vec::new();
        for mut link in pending {
            let parent = uuid_at(&link, "parent_id");
            let waits = parent.is_some_and(|p| ids.contains(&p) && !inserted.contains(&p));
            if waits {
                rest.push(link);
                continue;
            }
            if let Some(p) = parent
                && !ids.contains(&p)
            {
                let exists: bool =
                    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM menu_link WHERE id = $1)")
                        .bind(p)
                        .fetch_one(&mut *conn)
                        .await
                        .context("failed to find a restored menu link's parent")?;
                if !exists && let Some(object) = link.as_object_mut() {
                    object.insert("parent_id".to_string(), Value::Null);
                }
            }
            insert_row(conn, target, Table::MenuLink, &link).await?;
            if let Some(id) = uuid_at(&link, "id") {
                inserted.push(id);
            }
        }
        pending = rest;
    }
    Ok(())
}

/// Put back what a deletion took from Live, with original ids, on the undo
/// stage: an item with its revisions (its translations are never deleted by
/// a publish, so they are still there), and the aliases and menu links its
/// delete removed; or the alias or menu link row.
pub(crate) async fn restore_deletion(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    entry: &UndoEntry,
) -> Result<()> {
    let before = before(entry)?;
    if before.get("discarded").is_some() || before.get("gone").is_some() {
        return Ok(());
    }
    let row = before.get("row").filter(|r| !r.is_null());
    match (before.get("entity").and_then(Value::as_str), row) {
        (Some(ITEM), Some(row)) => restore_item_row(conn, target, before, row).await,
        (Some(URL_ALIAS), Some(row)) => insert_row(conn, target, Table::UrlAlias, row).await,
        (Some(MENU_LINK), Some(row)) => insert_links(conn, target, std::slice::from_ref(row)).await,
        _ => Ok(()),
    }
}

/// Bring a deleted item back onto `target`'s stage with its original id, its
/// revisions and the aliases and menu links that went with it.
async fn restore_item_row(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    before: &Value,
    row: &Value,
) -> Result<()> {
    let id = uuid_at(row, "id").ok_or_else(|| refused("a deleted item's row has no id"))?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE id = $1)")
        .bind(id)
        .fetch_one(&mut *conn)
        .await
        .context("failed to look for the deleted item")?;
    if exists {
        return Err(refused(format!(
            "The deleted item \u{201c}{}\u{201d} exists again, so this publish cannot be undone. \
             Nothing was changed.",
            before
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
        )));
    }
    let current = uuid_at(row, "current_revision_id");
    let mut first = row.clone();
    if let Some(object) = first.as_object_mut() {
        object.insert("current_revision_id".to_string(), Value::Null);
    }
    insert_row(conn, target, Table::Item, &first).await?;
    for revision in before
        .get("revisions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        sqlx::query(
            "INSERT INTO item_revision SELECT * FROM jsonb_populate_record(NULL::item_revision, $1)",
        )
        .bind(revision)
        .execute(&mut *conn)
        .await
        .context("failed to put a deleted item's revision back")?;
    }
    if current.is_some() {
        sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2 AND stage_id = $3")
            .bind(current)
            .bind(id)
            .bind(target.stage_id)
            .execute(&mut *conn)
            .await
            .context("failed to restore the deleted item's current revision")?;
    }
    for published in before
        .get("published")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        sqlx::query(
            "INSERT INTO stage_published_revision SELECT * FROM \
             jsonb_populate_record(NULL::stage_published_revision, $1) ON CONFLICT DO NOTHING",
        )
        .bind(published)
        .execute(&mut *conn)
        .await
        .context("failed to put a deleted item's publish history back")?;
    }
    // What the row holds claims its unique values and writes its
    // references, on the undo stage, as a new item made there does.
    let item_type = row
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let fields = row.get("fields").cloned().unwrap_or_else(|| json!({}));
    crate::content::item_write::apply_row_effects(
        conn,
        None,
        Some(crate::content::item_write::ItemRow {
            id,
            item_type: &item_type,
            fields: &fields,
        }),
        crate::content::item_write::WriteStage::Row,
    )
    .await?;
    crate::content::file_refs::sync_item_file_references_for(conn, id, &item_type, &fields).await?;
    for alias in before
        .get("aliases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        insert_row(conn, target, Table::UrlAlias, alias).await?;
    }
    let links: Vec<Value> = before
        .get("menu_links")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    insert_links(conn, target, &links).await
}

// ─────────────────────────────────────────────────────────────────────────────
// In words
// ─────────────────────────────────────────────────────────────────────────────

/// What an undo of `entries` puts back, counted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UndoCounts {
    /// Items that return to their earlier version.
    pub items_returned: usize,
    /// New items removed.
    pub items_removed: usize,
    /// Deleted items that come back.
    pub items_restored: usize,
    /// Aliases that come back with them.
    pub item_aliases_restored: usize,
    /// Menu links that come back with them.
    pub item_links_restored: usize,
    /// New aliases removed.
    pub aliases_removed: usize,
    /// New menu links removed.
    pub links_removed: usize,
    /// Deleted aliases that come back.
    pub aliases_restored: usize,
    /// Deleted menu links that come back.
    pub links_restored: usize,
    /// Entries of kinds beyond the kernel's.
    pub other: usize,
}

impl UndoCounts {
    /// Count `entries`.
    pub fn of(entries: &[UndoEntry]) -> Self {
        let mut c = Self::default();
        for e in entries {
            let Some(before) = &e.before else {
                c.other += 1;
                continue;
            };
            let change = before.get("change").and_then(Value::as_str);
            let entity = before.get("entity").and_then(Value::as_str);
            let count = |field: &str| {
                before
                    .get(field)
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len)
            };
            match (e.kind.as_str(), change, entity) {
                ("items", Some("changed"), _) => c.items_returned += 1,
                ("items", Some("new"), _) => c.items_removed += 1,
                ("url_aliases", _, _) => c.aliases_removed += 1,
                ("menu_links", _, _) => c.links_removed += 1,
                ("deletions", _, Some(ITEM)) if before.get("row").is_some() => {
                    c.items_restored += 1;
                    c.item_aliases_restored += count("aliases");
                    c.item_links_restored += count("menu_links");
                }
                ("deletions", _, Some(URL_ALIAS)) => c.aliases_restored += 1,
                ("deletions", _, Some(MENU_LINK)) => c.links_restored += 1,
                ("deletions", _, _) => {}
                _ => c.other += 1,
            }
        }
        c
    }

    /// What goes back, in one sentence: "3 items return to their earlier
    /// version, 1 new item is removed, 1 deleted item and its alias come
    /// back."
    pub fn sentence(&self) -> String {
        let n = |count: usize, one: &str, many: &str| {
            if count == 1 {
                format!("1 {one}")
            } else {
                format!("{count} {many}")
            }
        };
        let mut parts = Vec::new();
        if self.items_returned > 0 {
            parts.push(format!(
                "{} {} to {} earlier version",
                n(self.items_returned, "item", "items"),
                if self.items_returned == 1 {
                    "returns"
                } else {
                    "return"
                },
                if self.items_returned == 1 {
                    "its"
                } else {
                    "their"
                },
            ));
        }
        if self.items_removed > 0 {
            parts.push(format!(
                "{} {} removed",
                n(self.items_removed, "new item", "new items"),
                if self.items_removed == 1 { "is" } else { "are" }
            ));
        }
        if self.items_restored > 0 {
            let one = self.items_restored == 1;
            let mut with = Vec::new();
            if self.item_aliases_restored > 0 {
                with.push(if one && self.item_aliases_restored == 1 {
                    "its alias".to_string()
                } else {
                    format!(
                        "{} {}",
                        if one { "its" } else { "their" },
                        n(self.item_aliases_restored, "alias", "aliases")
                    )
                });
            }
            if self.item_links_restored > 0 {
                with.push(if one && self.item_links_restored == 1 {
                    "its menu link".to_string()
                } else {
                    format!(
                        "{} {}",
                        if one { "its" } else { "their" },
                        n(self.item_links_restored, "menu link", "menu links")
                    )
                });
            }
            let what = n(self.items_restored, "deleted item", "deleted items");
            parts.push(if with.is_empty() {
                format!("{what} {}", if one { "comes back" } else { "come back" })
            } else {
                format!("{what} and {} come back", with.join(" and "))
            });
        }
        if self.aliases_removed > 0 {
            parts.push(format!(
                "{} {} removed",
                n(self.aliases_removed, "new URL alias", "new URL aliases"),
                if self.aliases_removed == 1 {
                    "is"
                } else {
                    "are"
                }
            ));
        }
        if self.links_removed > 0 {
            parts.push(format!(
                "{} {} removed",
                n(self.links_removed, "new menu link", "new menu links"),
                if self.links_removed == 1 { "is" } else { "are" }
            ));
        }
        if self.aliases_restored > 0 {
            parts.push(format!(
                "{} {} back",
                n(
                    self.aliases_restored,
                    "deleted URL alias",
                    "deleted URL aliases"
                ),
                if self.aliases_restored == 1 {
                    "comes"
                } else {
                    "come"
                }
            ));
        }
        if self.links_restored > 0 {
            parts.push(format!(
                "{} {} back",
                n(
                    self.links_restored,
                    "deleted menu link",
                    "deleted menu links"
                ),
                if self.links_restored == 1 {
                    "comes"
                } else {
                    "come"
                }
            ));
        }
        if self.other > 0 {
            parts.push(format!(
                "{} {} back",
                n(self.other, "other change", "other changes"),
                if self.other == 1 { "goes" } else { "go" }
            ));
        }
        if parts.is_empty() {
            return "Nothing on Live changes.".to_string();
        }
        let mut sentence = parts.join(", ");
        if let Some(first) = sentence.get(..1) {
            sentence = format!("{}{}", first.to_uppercase(), &sentence[1..]);
        }
        sentence.push('.');
        sentence
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The service
// ─────────────────────────────────────────────────────────────────────────────

impl super::StageService {
    /// The generated stage holding the undo of publish `publish_id`, and its
    /// review with every conflict skipped: what [`Self::undo`] publishes.
    /// The stage is made the first time and reused after, so a review and
    /// the undo it leads to are of one stage. Live is not touched.
    pub async fn prepare_undo(
        &self,
        publish_id: Uuid,
        user: &crate::tap::UserContext,
    ) -> Result<(Uuid, StageReview)> {
        self.undo_review(
            publish_id,
            user,
            &super::review::resolution_from(&[], false),
        )
        .await
    }

    /// [`Self::prepare_undo`], reviewed with `resolution`.
    pub async fn undo_review(
        &self,
        publish_id: Uuid,
        user: &crate::tap::UserContext,
        resolution: &super::ConflictResolution,
    ) -> Result<(Uuid, StageReview)> {
        let stage_id = self.undo_stage(publish_id, user).await?;
        let review = self.review(stage_id, user, resolution).await?;
        Ok((stage_id, review))
    }

    /// Undo publish `publish_id` as reviewed: publish its generated stage
    /// with [`Self::publish_reviewed`]'s check of `fingerprint`, record the
    /// new publish as undoing it and mark it undone, in the publish's own
    /// transaction. The generated stage is deleted when it published
    /// whole; with a conflict skipped it stays, holding what did not go.
    pub async fn undo(
        &self,
        publish_id: Uuid,
        user: &crate::tap::UserContext,
        resolution: &super::ConflictResolution,
        fingerprint: &str,
    ) -> Result<super::review::PublishOutcome> {
        let stage_id = self.undo_stage(publish_id, user).await?;
        let outcome = self
            .run_publish_undoing(
                stage_id,
                resolution,
                Some(user),
                Some(fingerprint),
                Some(publish_id),
            )
            .await?;
        if outcome.publish_id.is_some()
            && !self.has_changes(stage_id).await?
            && let Err(e) = self.delete_stage(stage_id).await
        {
            tracing::warn!(error = %e, stage_id = %stage_id, "the undo's stage was kept");
        }
        Ok(outcome)
    }

    /// Delete every publish record that finished more than `days` days ago.
    /// Returns how many went. A record so removed can no longer be undone.
    pub async fn prune_publishes(&self, days: u32) -> Result<u64> {
        let before = chrono::Utc::now().timestamp() - i64::from(days) * 86_400;
        let deleted = sqlx::query("DELETE FROM stage_publish WHERE finished < $1")
            .bind(before)
            .execute(&self.pool)
            .await
            .context("failed to prune publish records")?;
        Ok(deleted.rows_affected())
    }

    /// The generated stage of publish `publish_id`'s undo, made now when it
    /// has none: one transaction puts every entry's inverse on it, or none.
    async fn undo_stage(&self, publish_id: Uuid, user: &crate::tap::UserContext) -> Result<Uuid> {
        super::service::refuse_site_host("undo")?;
        let record = self.publish_record(publish_id).await?.ok_or_else(|| {
            anyhow::Error::from(StageRequestError::NotFound(format!(
                "no publish '{publish_id}'"
            )))
        })?;
        if let Some(by) = record.undone_by {
            return Err(refused(format!(
                "This publish was undone already, by publish {by}."
            )));
        }
        if let Some(stage) = record.undo_stage_id
            && crate::models::stage::Stage::find_by_id(&self.pool, stage)
                .await?
                .is_some()
        {
            return Ok(stage);
        }
        let wrote = record.counts.items_published
            + record.counts.items_deleted
            + record.counts.dependents_published;
        if record.undo.is_empty() && (wrote > 0 || !record.groups.is_empty()) {
            return Err(refused(
                "This publish was recorded before publishes kept what they replaced, so it \
                 cannot be undone. Nothing was changed.",
            ));
        }
        undoable(&record.undo)?;

        let when = chrono::DateTime::from_timestamp(record.finished, 0)
            .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_default();
        let attempt = Uuid::now_v7().simple().to_string();
        let stage = self
            .create_stage(crate::models::stage::CreateStage {
                label: format!("Undo: {}, {when}", record.stage_label),
                machine_name: format!(
                    "undo_{}_{}",
                    &publish_id.simple().to_string()[..12],
                    &attempt[24..]
                ),
                description: Some(format!(
                    "Generated to undo publish {publish_id}. Publishing it returns Live to \
                     what it was before that publish."
                )),
                visibility: None,
                is_default: Some(false),
                weight: None,
            })
            .await?;
        let target = RestoreTarget {
            stage_id: stage.id,
            user_id: Some(user.id).filter(|id| !id.is_nil()),
            publish_id,
            now: chrono::Utc::now().timestamp(),
        };
        let built: Result<Option<Uuid>> = async {
            let mut tx = self
                .pool
                .begin()
                .await
                .context("failed to start building the undo")?;
            // The record, locked: two reviews at once build one stage.
            let other: Option<Uuid> = sqlx::query_scalar(
                "SELECT undo_stage_id FROM stage_publish WHERE id = $1 FOR UPDATE",
            )
            .bind(publish_id)
            .fetch_one(&mut *tx)
            .await
            .context("failed to lock the publish record")?;
            if let Some(other) = other
                && crate::models::stage::Stage::find_by_id(&self.pool, other)
                    .await?
                    .is_some()
            {
                tx.rollback()
                    .await
                    .context("failed to end the undo build")?;
                return Ok(Some(other));
            }
            restore_entries(&mut tx, &target, &record.undo).await?;
            sqlx::query("UPDATE stage_publish SET undo_stage_id = $1 WHERE id = $2")
                .bind(stage.id)
                .bind(publish_id)
                .execute(&mut *tx)
                .await
                .context("failed to record the undo's stage")?;
            tx.commit()
                .await
                .context("failed to commit the undo build")?;
            Ok(None)
        }
        .await;
        match built {
            Ok(None) => {
                self.cache.invalidate_stage(stage.id).await;
                Ok(stage.id)
            }
            Ok(Some(other)) => {
                self.delete_stage(stage.id).await.ok();
                Ok(other)
            }
            Err(e) => {
                // Nothing was put on it: the stage goes too.
                if let Err(gone) = self.delete_stage(stage.id).await {
                    tracing::warn!(error = %gone, "an unused undo stage was kept");
                }
                Err(e)
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn entry(kind: &str, before: Value) -> UndoEntry {
        UndoEntry {
            kind: kind.to_string(),
            key: "k".to_string(),
            before: Some(before),
        }
    }

    #[test]
    fn the_sentence_says_what_goes_back() {
        let mut entries: Vec<UndoEntry> = (0..3)
            .map(|_| entry("items", json!({ "change": "changed" })))
            .collect();
        entries.push(entry("items", json!({ "change": "new" })));
        entries.push(entry(
            "deletions",
            json!({ "change": "deleted", "entity": "item", "row": {}, "aliases": [{}], "menu_links": [] }),
        ));
        assert_eq!(
            UndoCounts::of(&entries).sentence(),
            "3 items return to their earlier version, 1 new item is removed, 1 deleted item and its alias come back."
        );
        assert_eq!(UndoCounts::of(&[]).sentence(), "Nothing on Live changes.");
    }

    #[test]
    fn an_unknown_kind_or_an_entry_with_nothing_kept_is_refused() {
        let unknown = entry("gadgets", json!({}));
        let err = undoable(&[unknown]).unwrap_err();
        assert!(err.to_string().contains("gadgets"), "{err}");
        let nothing = UndoEntry {
            kind: "items".into(),
            key: "item:x".into(),
            before: None,
        };
        assert!(undoable(&[nothing]).is_err());
        assert!(undoable(&[entry("items", json!({ "change": "new" }))]).is_ok());
    }
}
