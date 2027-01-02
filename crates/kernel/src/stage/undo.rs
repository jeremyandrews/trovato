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
use crate::models::MenuLink;
use crate::models::menu_link_store::{self, Checks, LeadsTo, links};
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
#[derive(Debug, Clone)]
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
    /// Menu links put back before their parent, which another entry puts
    /// back later: `(link, parent)`, joined once every entry is restored.
    pub(crate) parents: std::sync::Arc<std::sync::Mutex<Vec<(Uuid, Uuid)>>>,
}

/// The menu links as the rows of the `menu_link` table there was, to select
/// from: an undo keeps a link so, and its version is a digest of that row, so
/// that what a publish kept before links were items still matches.
macro_rules! link_rows {
    () => {
        concat!(
            "(SELECT id, menu_name, written_path AS path, title, parent_id, weight, hidden, \
              plugin, stage_id, created, changed, tenant_id FROM ",
            links!(),
            " l)"
        )
    };
}

/// A menu link as an undo keeps it: its row (`link_rows!`), and beside it, in no
/// version, the item it leads to and whether its path was written.
macro_rules! kept_link {
    () => {
        concat!(
            "to_jsonb(t) || (SELECT jsonb_build_object('target_id', m.target_id, \
              'path_written', m.target_id IS NULL OR m.fields ? '_path') FROM ",
            links!(),
            " m WHERE m.id = t.id)"
        )
    };
}

/// The version of a menu link row `t`: a digest of its columns other than
/// its stage and times. A publish moves a row by changing its stage, so the
/// version of the row it published is the version it has on Live until it
/// is edited.
macro_rules! row_version {
    () => {
        "md5((to_jsonb(t) - 'stage_id' - 'changed' - 'created')::text)"
    };
}

/// The version of a menu link row `t`: [`row_version!`], then, when it has translations,
/// each of them with its current version. Deleting the link deletes them, so the undo of
/// the publish that made it asks when one was added or published since. A draft over
/// published words is no current version and is not asked about, as for an item. The version
/// of a link without any is what it was before they were added to it.
macro_rules! link_version {
    () => {
        concat!(
            row_version!(),
            " || COALESCE((SELECT string_agg(' ' || h.id || ':' || \
                 COALESCE(h.current_revision_id::text, ''), '' ORDER BY h.id) \
               FROM item h WHERE h.kind = 8 AND h.host_id = t.id), '')"
        )
    };
}

/// Whether Live holds something the version `base` of a row does not: another row, or a
/// translation that was added or saved since. One taken away since is no change, as
/// nothing is lost.
pub(crate) fn version_changed(live: &str, base: &str) -> bool {
    live.split(' ')
        .any(|part| !base.split(' ').any(|b| b == part))
}

/// Locks the links `$1` and their translations, for the delete of a stage that a link's
/// version decides on: read in a statement after this one, which sees what was saved while
/// it waited. The originals first, as everywhere.
pub(crate) const LOCK_LINKS_AND_WORDS: &str = "SELECT 1 FROM item WHERE id = ANY($1) OR (kind = 8 AND host_id = ANY($1)) \
     ORDER BY kind = 8, id FOR UPDATE";

/// [`row_version!`] of a URL alias row: also without the item it names and the
/// revision it indexes (BG15x), which follow from its `source` and from the
/// item's saves. A row's version is what it was before they were added, so a
/// deletion record or publish record made before the upgrade still matches.
macro_rules! alias_row_version {
    () => {
        "md5((to_jsonb(t) - 'stage_id' - 'changed' - 'created' - 'item_id' - 'revision_id')::text)"
    };
}

/// The Live URL alias rows `$2` of site stage `$1`, with their versions.
pub(crate) const LIVE_ALIAS_VERSIONS: &str = concat!(
    "SELECT t.id, ",
    alias_row_version!(),
    " AS version, t.alias AS label, t.changed, t.tenant_id, t.item_id AS item FROM url_alias t \
     WHERE t.stage_id = $1 AND t.id = ANY($2)"
);

/// The Live menu link rows `$2` of site stage `$1`, with their versions.
pub(crate) const LIVE_LINK_VERSIONS: &str = concat!(
    "SELECT t.id, ",
    link_version!(),
    " AS version, t.title AS label, GREATEST(t.changed, (SELECT max(h.changed) FROM item h \
     WHERE h.kind = 8 AND h.host_id = t.id)) AS changed, t.tenant_id, NULL::uuid AS item FROM ",
    link_rows!(),
    " t WHERE t.stage_id = $1 AND t.id = ANY($2)"
);

/// What a generated undo stage holds, as one digest: its pending
/// revisions, deletion records, items (with their current revision),
/// aliases, menu links and config. An edit, a discard or an addition
/// changes it; an undo publishes the stage only while it is what was built.
pub(crate) const UNDO_STAGE_DIGEST: &str = concat!(
    "SELECT md5(COALESCE(string_agg(x, ',' ORDER BY x), '')) FROM ( \
     SELECT 'r:' || p.item_id || ':' || p.revision_id AS x FROM stage_item_revision p \
       WHERE p.stage_id = $1 \
     UNION ALL SELECT 'd:' || d.entity_type || ':' || d.entity_id FROM stage_deletion d \
       WHERE d.stage_id = $1 \
     UNION ALL SELECT 'i:' || i.id || ':' || COALESCE(i.current_revision_id::text, '') \
       FROM item i WHERE i.stage_id = $1 AND i.kind <> 7 \
     UNION ALL SELECT 'a:' || a.id || ':' || a.alias || ':' || a.source FROM url_alias a \
       WHERE a.stage_id = $1 \
     UNION ALL SELECT 'm:' || m.id || ':' || m.path || ':' || m.title || ':' || \
       COALESCE(m.parent_id::text, '') FROM ",
    link_rows!(),
    " m WHERE m.stage_id = $1 \
     UNION ALL SELECT 'c:' || c.entity_type || ':' || c.entity_id \
       FROM config_stage_association c WHERE c.stage_id = $1) s"
);

/// The digest ([`UNDO_STAGE_DIGEST`]) of what stage `stage` holds.
pub(crate) async fn stage_digest(conn: &mut PgConnection, stage: Uuid) -> Result<String> {
    sqlx::query_scalar(UNDO_STAGE_DIGEST)
        .bind(stage)
        .fetch_one(&mut *conn)
        .await
        .context("failed to read what the undo's stage holds")
}

/// Whether `stage` holds the undo of a publish not yet undone: it is
/// published only by that undo, and its entries are not discarded one by
/// one.
pub(crate) async fn is_pending_undo_stage(conn: &mut PgConnection, stage: Uuid) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM stage_publish WHERE undo_stage_id = $1 \
         AND undone_by IS NULL)",
    )
    .bind(stage)
    .fetch_one(&mut *conn)
    .await
    .context("failed to look for the publish a stage undoes")
}

/// The label of the generated stage undoing a publish of `label` at
/// `when`, cut to fit a stage label (255 characters) however long `label`
/// is: a long label, or an undo of an undo of an undo, loses its end.
pub(crate) fn undo_label(label: &str, when: &str) -> String {
    const MAX: usize = 255;
    const PREFIX: &str = "Undo: ";
    let suffix = format!(", {when}");
    let room = MAX.saturating_sub(PREFIX.chars().count() + suffix.chars().count());
    let name: String = if label.chars().count() > room {
        let mut cut: String = label.chars().take(room.saturating_sub(1)).collect();
        cut.push('\u{2026}');
        cut
    } else {
        label.to_string()
    };
    format!("{PREFIX}{name}{suffix}")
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

/// Lock the menus of the menu links `entries` put back, before the first item is
/// (`content::menu_tree`).
async fn hold_menus(conn: &mut PgConnection, entries: &[UndoEntry]) -> Result<()> {
    let mut menus: std::collections::BTreeMap<Uuid, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    for before in entries.iter().filter_map(|entry| entry.before.as_ref()) {
        let own = before
            .get("row")
            .filter(|_| before.get("entity").and_then(Value::as_str) == Some(MENU_LINK));
        let taken = before
            .get("menu_links")
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        for link in own.into_iter().chain(taken) {
            if let (Some(site), Some(menu)) = (
                uuid_at(link, "tenant_id"),
                link.get("menu_name").and_then(Value::as_str),
            ) {
                menus.entry(site).or_default().insert(menu.to_string());
            }
        }
    }
    for (site, names) in menus {
        let mut held = std::collections::BTreeSet::new();
        for name in names {
            held.insert(menu_of_today(&mut *conn, site, name).await?);
        }
        let held: Vec<&str> = held.iter().map(String::as_str).collect();
        menu_link_store::hold_menus(&mut *conn, site, &held).await?;
    }
    Ok(())
}

/// The menu of `site` a link kept in `menu` goes back to: one kept before the
/// `user` menu became `account` goes back under the new name.
async fn menu_of_today(conn: &mut PgConnection, site: Uuid, menu: String) -> Result<String> {
    if menu != "user" {
        return Ok(menu);
    }
    let there: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM menu m WHERE m.name = 'user' AND m.tenant_id = $1)",
    )
    .bind(site)
    .fetch_one(&mut *conn)
    .await
    .context("failed to look for a kept menu link's menu")?;
    Ok(if there { menu } else { "account".to_string() })
}

/// Put every entry's inverse into `target`'s stage, each by its kind.
pub(crate) async fn restore_entries(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    entries: &[UndoEntry],
) -> Result<()> {
    undoable(entries)?;
    hold_menus(&mut *conn, entries).await?;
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
    // A link put back before its parent, which a later entry put back,
    // hangs under it again.
    let parents: Vec<(Uuid, Uuid)> = target.parents.lock().map(|p| p.clone()).unwrap_or_default();
    for (link, parent) in parents {
        let there: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM item WHERE id = $1 AND kind = 7 AND stage_id = ANY($2))",
        )
        .bind(parent)
        .bind([target.stage_id, LIVE_STAGE_ID])
        .fetch_one(&mut *conn)
        .await
        .context("failed to look for a restored menu link's parent")?;
        if there {
            MenuLink::hang_in(&mut *conn, link, Some(parent), None).await?;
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
            // What it takes to Live with it: a translation added or saved on
            // Live since makes the undo's deletion of the item a conflict.
            "after_translations": super::hosted::versions(
                item.translations.iter().map(|t| (t.id, t.revision_id)),
            ),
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

/// The version of the row `id` (see [`alias_row_version!`] and [`link_version!`]) of `url_alias` or
/// `menu_link`, wherever it is.
async fn version_of(conn: &mut PgConnection, entity: &str, id: Uuid) -> Result<Option<String>> {
    let sql = if entity == URL_ALIAS {
        concat!(
            "SELECT ",
            alias_row_version!(),
            " FROM url_alias t WHERE t.id = $1"
        )
    } else {
        concat!(
            "SELECT ",
            link_version!(),
            " FROM ",
            link_rows!(),
            " t WHERE t.id = $1"
        )
    };
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .with_context(|| format!("failed to read the version of {entity} {id}"))
}

/// A staged alias moved to Live: Live had no such row. Keeps the version
/// the publish gives Live, so the undo's deletion of it is a conflict once
/// it is edited on Live.
pub(crate) async fn alias_before(
    conn: &mut PgConnection,
    review: &StageReview,
    entry: &ReviewEntry,
) -> Result<Option<Value>> {
    let Some(alias) = review.aliases.iter().find(|a| a.key == entry.key) else {
        return Ok(None);
    };
    let version = version_of(conn, URL_ALIAS, alias.id).await?;
    Ok(Some(json!({
        "change": "new", "id": alias.id, "path": alias.alias, "version": version,
    })))
}

/// A staged menu link moved to Live: as [`alias_before`].
pub(crate) async fn menu_link_before(
    conn: &mut PgConnection,
    review: &StageReview,
    entry: &ReviewEntry,
) -> Result<Option<Value>> {
    let Some(link) = review.menu_links.iter().find(|l| l.key == entry.key) else {
        return Ok(None);
    };
    let version = version_of(conn, MENU_LINK, link.id).await?;
    Ok(Some(json!({
        "change": "new", "id": link.id, "title": link.title, "version": version,
    })))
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
            Table::MenuLink => concat!(
                "SELECT ",
                kept_link!(),
                " FROM ",
                link_rows!(),
                " t WHERE t.id = $1"
            ),
        }
    }

    /// The statement that puts a row back; a menu link is put back by
    /// [`insert_link`].
    fn insert(self) -> Option<&'static str> {
        match self {
            // A row kept before statuses 2 and 3 were a comment's alone may hold
            // one: unpublished, as `content::kind::status_of_item` says.
            Table::Item => Some(
                "INSERT INTO item SELECT * FROM jsonb_populate_record(NULL::item, \
                 CASE WHEN $1::jsonb ->> 'status' IN ('2', '3') \
                           AND COALESCE($1::jsonb ->> 'kind', '0') <> '1' \
                      THEN jsonb_set($1::jsonb, '{status}', '0') ELSE $1::jsonb END)",
            ),
            Table::UrlAlias => Some(
                "INSERT INTO url_alias SELECT * FROM jsonb_populate_record(NULL::url_alias, $1)",
            ),
            Table::MenuLink => None,
        }
    }
}

/// A deletion entry: the whole row of what went, and for an item what went
/// with it (its revisions, the record of which were published from a stage,
/// its translations with all of theirs, and the Live aliases and menu links its
/// delete took). A record from before translations were items has their rows
/// under `translations` instead of `translation_items`.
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
            // An alias or menu link this publish also deletes by its own
            // record is kept by that record, not twice.
            let explicit = |entity: &str| -> Vec<Uuid> {
                review
                    .deletions
                    .iter()
                    .filter(|x| x.entity_type == entity)
                    .filter_map(|x| Uuid::parse_str(&x.entity_id).ok())
                    .collect()
            };
            let (own_aliases, own_links) = (explicit(URL_ALIAS), explicit(MENU_LINK));
            let alias_ids: Vec<Uuid> = d
                .takes_with_aliases
                .iter()
                .map(|a| a.id)
                .filter(|id| !own_aliases.contains(id))
                .collect();
            let aliases: Vec<Value> = sqlx::query_scalar(
                "SELECT to_jsonb(t) FROM url_alias t WHERE t.id = ANY($1) AND t.stage_id = $2 \
                 ORDER BY t.id",
            )
            .bind(&alias_ids)
            .bind(LIVE_STAGE_ID)
            .fetch_all(&mut *conn)
            .await
            .context("failed to keep the deleted item's aliases")?;
            let link_ids: Vec<Uuid> = d
                .takes_with_menu_links
                .iter()
                .map(|l| l.id)
                .filter(|id| !own_links.contains(id))
                .collect();
            let menu_links: Vec<Value> = sqlx::query_scalar(concat!(
                "SELECT ",
                kept_link!(),
                " FROM ",
                link_rows!(),
                " t WHERE t.id = ANY($1) AND t.stage_id = $2 ORDER BY t.id"
            ))
            .bind(&link_ids)
            .bind(LIVE_STAGE_ID)
            .fetch_all(&mut *conn)
            .await
            .context("failed to keep the deleted item's menu links")?;
            // Its translations, and those of these links, which go with them.
            let mut originals = link_ids;
            originals.push(id);
            let (translation_items, menu_link_translations): (Vec<Value>, Vec<Value>) =
                super::hosted::keep(conn, &originals)
                    .await?
                    .into_iter()
                    .partition(|kept| {
                        kept.get("row").and_then(|row| uuid_at(row, "host_id")) == Some(id)
                    });
            // The items whose references to it go with it: their rows are
            // written again when it comes back.
            let referenced_by: Vec<Uuid> = sqlx::query_scalar(
                "SELECT DISTINCT source_id FROM item_reference \
                 WHERE target_id = $1 AND source_id <> $1 ORDER BY source_id",
            )
            .bind(id)
            .fetch_all(&mut *conn)
            .await
            .context("failed to keep what refers to the deleted item")?;
            Some(json!({
                "change": "deleted",
                "entity": ITEM,
                "title": d.label,
                "row": row,
                "revisions": revisions,
                "published": published,
                "translation_items": translation_items,
                "aliases": aliases,
                "menu_links": menu_links,
                "menu_link_translations": menu_link_translations,
                "referenced_by": referenced_by,
            }))
        }
        (URL_ALIAS, Some(id)) => {
            let row = row_json(conn, Table::UrlAlias, id).await?;
            Some(json!({ "change": "deleted", "entity": URL_ALIAS, "title": d.label, "row": row }))
        }
        (MENU_LINK, Some(id)) => {
            let row = row_json(conn, Table::MenuLink, id).await?;
            let translation_items = super::hosted::keep(conn, &[id]).await?;
            Some(json!({
                "change": "deleted",
                "entity": MENU_LINK,
                "title": d.label,
                "row": row,
                "translation_items": translation_items,
            }))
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
/// Live revision `base` (an item) or row version `version` (an alias or
/// menu link) when one is known. For an item, `version` is its translations'
/// (`super::hosted::versions`).
async fn record_deletion(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    entity_type: &str,
    id: Uuid,
    base: Option<Uuid>,
    version: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at, deleted_by, \
         base_revision_id, base_version) VALUES ($1, $2, $3, $4, \
         (SELECT id FROM users WHERE id = $5), $6, $7) ON CONFLICT DO NOTHING",
    )
    .bind(target.stage_id)
    .bind(entity_type)
    .bind(id.to_string())
    .bind(target.now)
    .bind(target.user_id)
    .bind(base)
    .bind(version)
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
        Some("new") => {
            let translations = before.get("after_translations").and_then(Value::as_str);
            record_deletion(conn, target, ITEM, item, after, translations).await
        }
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
         moderation_state, tenant_id, stage_id, retention_days, alias) \
         SELECT $1, i.id, $3, r.title, r.status, r.fields, $4, $5, r.moderation_state, \
         i.tenant_id, $6, i.retention_days, r.alias \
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
            menu: None,
        }),
        Some(crate::content::item_write::ItemRow {
            id: item,
            item_type: &item_type,
            fields: &fields,
            menu: None,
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
    let before = before(entry)?;
    let id = uuid_at(before, "id").ok_or_else(|| refused(format!("{} names no row", entry.key)))?;
    let version = before.get("version").and_then(Value::as_str);
    record_deletion(conn, target, entity_type, id, None, version).await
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
    let insert = table
        .insert()
        .with_context(|| format!("a {} is not put back as a row", table.name()))?;
    sqlx::query(insert)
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

/// The nearest link from `parent` upwards that a link of `stage` may hang
/// under: one on Live or on `stage` itself. `None` when there is none, or
/// `parent` is gone.
async fn nearest_parent(
    conn: &mut PgConnection,
    parent: Uuid,
    stage: Uuid,
) -> Result<Option<Uuid>> {
    let mut seen = std::collections::BTreeSet::new();
    let mut at = Some(parent);
    while let Some(id) = at.filter(|id| seen.insert(*id)) {
        let row: Option<(Option<Uuid>, Uuid)> = sqlx::query_as(
            "SELECT menu_link_above(fields), stage_id FROM item WHERE id = $1 AND kind = 7",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to find a restored menu link's parent")?;
        let Some((above, on)) = row else {
            return Ok(None);
        };
        if crate::models::menu_link::may_hang_under(stage, on) {
            return Ok(Some(id));
        }
        at = above;
    }
    Ok(None)
}

/// Put the kept menu link `row` back on `target`'s stage as an item, with its id
/// and as it was: even an address no new link may have. It leads where the row
/// says, or, kept before links were items, to `page`, the item it went with, or
/// where its path does.
async fn insert_link(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    row: &Value,
    page: Option<Uuid>,
) -> Result<()> {
    let mut link: MenuLink = serde_json::from_value(on_stage(row, target.stage_id))
        .context("a kept menu link is not one")?;
    let tenant =
        uuid_at(row, "tenant_id").ok_or_else(|| refused("a kept menu link names no site"))?;
    link.menu_name = menu_of_today(&mut *conn, tenant, link.menu_name).await?;
    // Whether the address may be written is not asked of it
    // (`item_menu_link_address`).
    sqlx::query("SELECT set_config('trovato.restoring_menu_link', 'on', TRUE)")
        .execute(&mut *conn)
        .await
        .context("failed to start putting a menu link back")?;
    let leads = match (row.get("path_written").and_then(Value::as_bool), page) {
        (Some(written), _) => Some(LeadsTo {
            target: uuid_at(row, "target_id"),
            written: written.then(|| link.path.clone()),
        }),
        (None, Some(page)) => Some(LeadsTo {
            target: Some(page),
            written: Some(link.path.clone()),
        }),
        (None, None) => None,
    };
    menu_link_store::hold_menus(&mut *conn, tenant, &[&link.menu_name]).await?;
    menu_link_store::insert(conn, tenant, &link, leads, Checks::Restoring)
        .await
        .context("failed to put a menu link back on the undo stage")
}

/// Insert menu link rows on `target`'s stage, parents before children.
/// `page` is the item they went with, if one. A
/// parent that is nowhere any more leaves the link at the top level, and one on
/// another stage leaves it under that link's nearest ancestor on Live or the
/// target ([`nearest_parent`]).
async fn insert_links(
    conn: &mut PgConnection,
    target: &RestoreTarget,
    links: &[Value],
    page: Option<Uuid>,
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
                let hangs = nearest_parent(conn, p, target.stage_id).await?;
                let own = uuid_at(&link, "id");
                if hangs != Some(p)
                    && let Some(object) = link.as_object_mut()
                {
                    // Under this one for now: another entry may put the
                    // parent back, and then it hangs under it again.
                    object.insert("parent_id".to_string(), json!(hangs));
                    if let (Some(own), Ok(mut parents)) = (own, target.parents.lock()) {
                        parents.push((own, p));
                    }
                }
            }
            insert_link(conn, target, &link, page).await?;
            if let Some(id) = uuid_at(&link, "id") {
                inserted.push(id);
            }
        }
        pending = rest;
    }
    Ok(())
}

/// The title `before` says the deleted thing had.
fn title_of(before: &Value) -> &str {
    before
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// The list `field` of `before`, empty in a record made before there was one.
fn kept_list<'a>(before: &'a Value, field: &str) -> &'a [Value] {
    before
        .get(field)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Put back what a deletion took from Live, with original ids, on the undo
/// stage: an item with its revisions and its translations with theirs, and the
/// aliases and menu links its delete removed; or the alias or menu link row, with the
/// translations of each link.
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
        (Some(MENU_LINK), Some(row)) => {
            let translations = kept_list(before, "translation_items");
            super::hosted::refuse_unless_restorable(conn, title_of(before), translations, &[])
                .await?;
            insert_links(conn, target, std::slice::from_ref(row), None).await?;
            super::hosted::restore(conn, target, MENU_LINK, translations).await
        }
        _ => Ok(()),
    }
}

/// The versions of a deleted item, or of a translation of it, that its undo puts
/// back: all of `record`'s but the past ones whose kept time has run out by `now`.
/// Those stay gone, as the retention sweep would have removed them
/// (`Item::expired_revisions`). It spares the version that was `current` and the
/// latest one, a draft that waits, and so does this.
pub(crate) fn kept_versions(record: &Value, current: Option<Uuid>, now: i64) -> Vec<&Value> {
    let list = |field: &str| {
        record
            .get(field)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
    };
    let latest = crate::models::item::latest_kept_version(list("revisions"), list("published"));
    list("revisions")
        .iter()
        .filter(|revision| {
            let id = uuid_at(revision, "id");
            let days = revision.get("retention_days").and_then(Value::as_i64);
            let created = revision.get("created").and_then(Value::as_i64).unwrap_or(0);
            id == current
                || id == latest
                || days.is_none_or(|d| created.saturating_add(d.saturating_mul(86_400)) > now)
        })
        .collect()
}

/// Bring a deleted item back onto `target`'s stage with its original id, its
/// revisions, its translations with theirs, and the aliases and menu links that
/// went with it.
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
            title_of(before)
        )));
    }
    let translations = kept_list(before, "translation_items");
    let of_links = kept_list(before, "menu_link_translations");
    let rows = super::hosted::rows_of_an_older_record(before, translations);
    super::hosted::refuse_unless_restorable(
        conn,
        title_of(before),
        &[translations, of_links].concat(),
        &rows,
    )
    .await?;
    let current = uuid_at(row, "current_revision_id");
    let mut first = row.clone();
    if let Some(object) = first.as_object_mut() {
        object.insert("current_revision_id".to_string(), Value::Null);
    }
    insert_row(conn, target, Table::Item, &first).await?;
    for revision in kept_versions(before, current, target.now) {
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
    // A publish of an earlier release may have deleted an item whose words no
    // version held: they have one from here on.
    crate::models::Item::keep_words(
        conn,
        id,
        "These words had no version. Recorded when the item was put back.",
    )
    .await?;
    // What the row holds gives its files their media items, claims its unique
    // values and writes its
    // references, on the undo stage, as a new item made there does.
    let item_type = row
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let fields = row.get("fields").cloned().unwrap_or_else(|| json!({}));
    let restored = crate::content::item_write::ItemRow {
        id,
        item_type: &item_type,
        fields: &fields,
        menu: None,
    };
    let refs = crate::content::file_refs::references_of(conn, id, &item_type, &fields).await?;
    crate::content::media::adopt_files(conn, restored, &refs.ids, &refs.uris, None, None).await?;
    crate::content::item_write::apply_row_effects(
        conn,
        None,
        Some(restored),
        crate::content::item_write::WriteStage::Row,
    )
    .await?;
    // Its translations, now that it is there: one of them may be among the
    // items that refer to it.
    super::hosted::restore(conn, target, &item_type, translations).await?;
    super::hosted::restore_rows(conn, id, &item_type, &rows).await?;
    // The items that referred to it write those references again.
    let referred: Vec<Uuid> = before
        .get("referenced_by")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|s| Uuid::parse_str(s).ok())
        .collect();
    if !referred.is_empty() {
        // An entry after this one may lock the original of one of these.
        super::hosted::lock_originals_of(conn, &referred).await?;
        crate::content::references::rewrite(conn, &referred, false).await?;
    }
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
    insert_links(conn, target, &links, Some(id)).await?;
    super::hosted::restore(conn, target, MENU_LINK, of_links).await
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
    /// Translations that come back with them.
    pub item_translations_restored: usize,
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
                    c.item_translations_restored +=
                        count("translation_items").max(count("translations"));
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
            if self.item_translations_restored > 0 {
                with.push(if one && self.item_translations_restored == 1 {
                    "its translation".to_string()
                } else {
                    format!(
                        "{} {}",
                        if one { "its" } else { "their" },
                        n(
                            self.item_translations_restored,
                            "translation",
                            "translations"
                        )
                    )
                });
            }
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

    /// [`Self::prepare_undo`], reviewed with `resolution`. Makes the
    /// generated stage when there is none: a write, for a write's callers.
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

    /// The review of publish `publish_id`'s undo when its generated stage
    /// has been made, reviewed with `resolution`; `None` when it has not.
    /// Writes nothing: a reader asking before anyone prepared the undo
    /// learns what goes back from the record ([`UndoCounts`]) instead.
    pub async fn prepared_undo_review(
        &self,
        publish_id: Uuid,
        user: &crate::tap::UserContext,
        resolution: &super::ConflictResolution,
    ) -> Result<Option<(Uuid, StageReview)>> {
        let record = self.undo_record(publish_id).await?;
        undoable(&record.undo)?;
        let Some(stage) = record.undo_stage_id else {
            return Ok(None);
        };
        if crate::models::stage::Stage::find_by_id(&self.pool, stage)
            .await?
            .is_none()
        {
            return Ok(None);
        }
        let review = self.review(stage, user, resolution).await?;
        Ok(Some((stage, review)))
    }

    /// What an undo of `record` cannot put back, each in a sentence: an item
    /// the publish changed that was deleted from Live since, so there is no
    /// item to give its earlier version back to. The rest of the undo goes
    /// ahead; these are said before the button, not found out after.
    pub async fn undo_gaps(
        &self,
        record: &super::review::StagePublishRecord,
    ) -> Result<Vec<String>> {
        Ok(self
            .undo_gap_titles(record)
            .await?
            .into_iter()
            .map(|title| {
                format!(
                    "\u{201c}{title}\u{201d} was deleted from Live after this publish, so its \
                     earlier version cannot come back."
                )
            })
            .collect())
    }

    /// The titles [`Self::undo_gaps`] names, for a page that says the
    /// sentence in the viewer's language.
    pub async fn undo_gap_titles(
        &self,
        record: &super::review::StagePublishRecord,
    ) -> Result<Vec<String>> {
        let changed: Vec<(Uuid, String)> = record
            .undo
            .iter()
            .filter(|e| e.kind == "items")
            .filter_map(|e| e.before.as_ref())
            .filter(|b| b.get("change").and_then(Value::as_str) == Some("changed"))
            .filter_map(|b| {
                let title = b.get("title").and_then(Value::as_str).unwrap_or_default();
                uuid_at(b, "item").map(|id| (id, title.to_string()))
            })
            .collect();
        if changed.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<Uuid> = changed.iter().map(|(id, _)| *id).collect();
        let on_live: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM item WHERE id = ANY($1) AND stage_id = $2")
                .bind(&ids)
                .bind(LIVE_STAGE_ID)
                .fetch_all(&self.pool)
                .await
                .context("failed to look for the items the publish changed")?;
        Ok(changed
            .into_iter()
            .filter(|(id, _)| !on_live.contains(id))
            .map(|(_, title)| title)
            .collect())
    }

    /// Undo publish `publish_id` as reviewed: publish its generated stage
    /// with [`Self::publish_reviewed`]'s check of `fingerprint`, record the
    /// new publish as undoing it and mark it undone, in the publish's own
    /// transaction. The generated stage is deleted when it published
    /// whole; with a conflict skipped it stays, holding what did not go.
    /// The stage must still hold what was built for the undo.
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
        // The undo is committed: tidying up after it never turns it into
        // an error.
        if outcome.publish_id.is_some() {
            match self.has_changes(stage_id).await {
                Ok(false) => {
                    if let Err(e) = self.delete_stage(stage_id).await {
                        tracing::warn!(error = %e, stage_id = %stage_id, "the undo's stage was kept");
                    }
                }
                Ok(true) => {}
                Err(e) => {
                    tracing::warn!(error = %e, stage_id = %stage_id, "the undo's stage was kept");
                }
            }
        }
        Ok(outcome)
    }

    /// Delete every publish record that finished more than `days` days ago: of the site in
    /// scope, or of every site when none is.
    /// Returns how many went. A record so removed can no longer be undone.
    pub async fn prune_publishes(&self, days: u32) -> Result<u64> {
        let before = chrono::Utc::now().timestamp() - i64::from(days) * 86_400;
        let deleted = sqlx::query(
            "DELETE FROM stage_publish \
                 WHERE finished < $1 AND ($2::uuid IS NULL OR tenant_id = $2)",
        )
        .bind(before)
        .bind(crate::tenant_scope::tenant())
        .execute(&self.pool)
        .await
        .context("failed to prune publish records")?;
        Ok(deleted.rows_affected())
    }

    /// Publish record `publish_id`, refused when it is unknown or undone.
    async fn undo_record(&self, publish_id: Uuid) -> Result<super::review::StagePublishRecord> {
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
        Ok(record)
    }

    /// The generated stage of publish `publish_id`'s undo, made now when it
    /// has none: one transaction puts every entry's inverse on it, or none.
    async fn undo_stage(&self, publish_id: Uuid, user: &crate::tap::UserContext) -> Result<Uuid> {
        let record = self.undo_record(publish_id).await?;
        undoable(&record.undo)?;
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

        let when = chrono::DateTime::from_timestamp(record.finished, 0)
            .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_default();
        let attempt = Uuid::now_v7().simple().to_string();
        let stage = self
            .create_stage(crate::models::stage::CreateStage {
                label: undo_label(&record.stage_label, &when),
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
            parents: std::sync::Arc::default(),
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
            // On the transaction's own connection: one more from the pool
            // while the record is locked could wait on this very build.
            let other_exists = match other {
                Some(other) => sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM stage_config WHERE tag_id = $1)",
                )
                .bind(other)
                .fetch_one(&mut *tx)
                .await
                .context("failed to look for the undo's stage")?,
                None => false,
            };
            if let Some(other) = other.filter(|_| other_exists) {
                tx.rollback()
                    .await
                    .context("failed to end the undo build")?;
                return Ok(Some(other));
            }
            restore_entries(&mut tx, &target, &record.undo).await?;
            let digest = stage_digest(&mut tx, stage.id).await?;
            sqlx::query(
                "UPDATE stage_publish SET undo_stage_id = $1, undo_stage_digest = $3 WHERE id = $2",
            )
            .bind(stage.id)
            .bind(publish_id)
            .bind(digest)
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

/// Take user `user`'s content out of every publish record's undo, as an
/// account erasure takes it out of Live: a deleted item of theirs is no
/// longer kept to come back, and a kept revision they wrote names
/// `replacement` as its author, as Live's revisions now do.
pub(crate) async fn erase_user(
    conn: &mut PgConnection,
    user: Uuid,
    replacement: Uuid,
) -> Result<()> {
    let rows: Vec<(Uuid, Value)> = sqlx::query_as(
        "SELECT id, undo FROM stage_publish WHERE strpos(undo::text, $1) > 0 FOR UPDATE",
    )
    .bind(user.to_string())
    .fetch_all(&mut *conn)
    .await
    .context("failed to find publish records keeping the account's content")?;
    for (id, mut undo) in rows {
        scrub_user(&mut undo, user, replacement);
        sqlx::query("UPDATE stage_publish SET undo = $2 WHERE id = $1")
            .bind(id)
            .bind(&undo)
            .execute(&mut *conn)
            .await
            .context("failed to erase the account from a publish record")?;
    }
    Ok(())
}

/// [`erase_user`] on one record's undo list.
fn scrub_user(undo: &mut Value, user: Uuid, replacement: Uuid) {
    let user_text = user.to_string();
    let theirs = |v: &Value| v.get("author_id").and_then(Value::as_str) == Some(user_text.as_str());
    for entry in undo.as_array_mut().into_iter().flatten() {
        let Some(before) = entry.get_mut("before").filter(|b| b.is_object()) else {
            continue;
        };
        if before.get("row").is_some_and(&theirs)
            && before.get("entity").and_then(Value::as_str) == Some(ITEM)
        {
            *before = json!({ "change": "deleted", "entity": ITEM, "gone": true, "erased": true });
            continue;
        }
        for revision in before
            .get_mut("revisions")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if theirs(revision)
                && let Some(object) = revision.as_object_mut()
            {
                object.insert("author_id".to_string(), json!(replacement));
            }
        }
        for translations in ["translation_items", "menu_link_translations"] {
            if let Some(kept) = before.get_mut(translations) {
                super::hosted::scrub_user(kept, &user_text, replacement);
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
    fn the_sentence_names_the_translations_that_come_back() {
        let deleted = |translations: usize, aliases: usize| {
            entry(
                "deletions",
                json!({ "change": "deleted", "entity": "item", "row": {},
                    "translation_items": vec![json!({}); translations],
                    "aliases": vec![json!({}); aliases], "menu_links": [] }),
            )
        };
        let said = |entries: &[UndoEntry]| UndoCounts::of(entries).sentence();
        assert_eq!(
            said(&[deleted(1, 0)]),
            "1 deleted item and its translation come back."
        );
        assert_eq!(
            said(&[deleted(2, 1)]),
            "1 deleted item and its 2 translations and its alias come back."
        );
        assert_eq!(
            said(&[deleted(1, 0), deleted(0, 0)]),
            "2 deleted items and their 1 translation come back."
        );
    }

    /// Someone who translated another person's item leaves its record as they
    /// leave Live: the words stay, their name does not.
    #[test]
    fn an_erased_translator_leaves_the_words_and_not_the_name() {
        let (user, other) = (Uuid::from_u128(7), Uuid::from_u128(8));
        let kept = |row: Uuid, first: Uuid| {
            let words = json!([{
                    "row": { "title": "Il casale", "author_id": row },
                    "revisions": [{ "title": "Casale", "author_id": first },
                                  { "title": "Il casale", "author_id": other }],
                    "published": [] }]);
            json!([{ "kind": "deletions", "key": "a", "before": {
                "change": "deleted", "entity": "item",
                "row": { "id": Uuid::from_u128(1), "author_id": other },
                "revisions": [{ "author_id": other }],
                "translation_items": words.clone(),
                "menu_link_translations": words } }])
        };
        let mut undo = kept(user, user);
        scrub_user(&mut undo, user, Uuid::nil());
        assert_eq!(undo, kept(Uuid::nil(), Uuid::nil()));
    }

    #[test]
    fn a_long_label_is_cut_to_fit_a_stage_label() {
        let when = "2026-12-17 10:44 UTC";
        let long = "x".repeat(255);
        let label = undo_label(&long, when);
        assert_eq!(label.chars().count(), 255);
        assert!(label.starts_with("Undo: x"));
        assert!(label.ends_with(&format!("\u{2026}, {when}")));
        // An undo of an undo of an undo still fits.
        let mut chain = "Spring campaign".to_string();
        for _ in 0..40 {
            chain = undo_label(&chain, when);
            assert!(chain.chars().count() <= 255, "{chain}");
        }
        assert_eq!(undo_label("Spring", when), format!("Undo: Spring, {when}"));
    }

    #[test]
    fn an_erased_account_leaves_no_content_to_come_back() {
        let user = Uuid::from_u128(7);
        let other = Uuid::from_u128(8);
        let mut undo = json!([
            { "kind": "deletions", "key": "a", "before": {
                "change": "deleted", "entity": "item",
                "row": { "id": Uuid::from_u128(1), "author_id": user },
                "revisions": [{ "author_id": user }] } },
            { "kind": "deletions", "key": "b", "before": {
                "change": "deleted", "entity": "item",
                "row": { "id": Uuid::from_u128(2), "author_id": other },
                "revisions": [{ "author_id": user }, { "author_id": other }] } },
        ]);
        scrub_user(&mut undo, user, Uuid::nil());
        assert_eq!(undo[0]["before"]["gone"], json!(true));
        assert!(undo[0]["before"].get("row").is_none());
        assert_eq!(
            undo[1]["before"]["revisions"][0]["author_id"],
            json!(Uuid::nil())
        );
        assert_eq!(undo[1]["before"]["revisions"][1]["author_id"], json!(other));
        let entries: Vec<UndoEntry> = serde_json::from_value(undo).unwrap();
        assert_eq!(UndoCounts::of(&entries).items_restored, 1);
    }

    #[test]
    fn past_versions_run_out_and_the_current_and_the_latest_do_not() {
        const DAY: i64 = 86_400;
        let id = |n: u128| Uuid::from_u128(n).to_string();
        let version = |n: u128, created: i64, days: Option<i64>, stage: Option<u128>| {
            json!({ "id": id(n), "created": created, "retention_days": days,
                    "stage_id": stage.map(id) })
        };
        let kept = |record: &Value, now: i64| -> Vec<u128> {
            kept_versions(record, Some(Uuid::from_u128(2)), now)
                .into_iter()
                .filter_map(|v| uuid_at(v, "id"))
                .map(|id| id.as_u128())
                .collect()
        };
        // 1 is past, 2 current, 3 a draft gone over by 4 within the same second,
        // 5 a stage's own, newer than any, and 6 is kept for good.
        let mut record = json!({ "revisions": [
            version(1, 1, Some(1), None), version(2, 2, Some(1), None),
            version(4, 3, Some(1), None), version(3, 3, Some(1), None),
            version(5, 9, Some(1), Some(77)), version(6, 1, None, None),
        ], "published": [] });
        assert_eq!(kept(&record, 10 * DAY), [2, 4, 6]);
        assert_eq!(kept(&record, 5), [1, 2, 4, 3, 5, 6], "none ran out");
        // Published after the draft was made, it is the latest there is.
        record["published"] = json!([{ "revision_id": id(5), "published_at": 20,
                                       "publish_order": id(1) }]);
        assert_eq!(kept(&record, 10 * DAY), [2, 5, 6]);
        // Published before it, it is a past one.
        record["published"][0]["published_at"] = json!(1);
        assert_eq!(kept(&record, 10 * DAY), [2, 4, 6]);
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
