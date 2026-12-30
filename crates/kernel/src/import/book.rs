//! Book outlines: the `book_page` record (`trovato_book`).
//!
//! An item's place in an outline lives in `trovato_book`'s own table,
//! `book_page`, one row per page keyed by the item. The statements here are
//! the plugin's own (its create and place screens write the same upsert, its
//! remove screen the same reparent and delete), run on the import's
//! transaction so an outline commits or rolls back with the items it names.
//! The outline rules are the plugin's: a book is identified by its root, which
//! is its own `book` and has no parent; a page's parent is a page of the same
//! book; a book has no cycle.
//!
//! A record is checked when it is read (the items exist, the plugin runs on
//! the site, a root and a parent say what they are) and the outline as a whole
//! once the file has been read ([`verify`]): a parent may be written on a later
//! line than its child, so whether the parent is a page of the same book, the
//! book has a root and the tree has no cycle can only be answered at the end.
//! A refusal names the line of the record that broke the rule, and since the
//! import is one transaction, nothing is written.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use uuid::Uuid;

use super::record::BookPageRecord;
use super::{ImportFailed, Outcome, Run, SiteTable, refuse_other_site, require_id};

/// The plugin whose table this is.
const PLUGIN: &str = crate::plugin::names::BOOK;

/// Refuse a run on a site where the plugin does not run: its table holds one
/// site's outline only where the plugin is enabled, and a record would put a
/// page into an outline nobody can see.
async fn require_plugin(run: &mut Run<'_>) -> Result<()> {
    if !run.state.is_plugin_enabled(PLUGIN) {
        anyhow::bail!("{PLUGIN} is not enabled on this site, so it holds no book outlines");
    }
    if !table_exists(run).await? {
        anyhow::bail!("{PLUGIN} has not created its table on this install");
    }
    Ok(())
}

/// Whether the plugin's table exists (its migration has run). Asked once per
/// run; when the table exists the run also takes the outline lock, held to the
/// end of the transaction, so two imports never move pages of one book against
/// each other's view of the tree and commit a cycle.
async fn table_exists(run: &mut Run<'_>) -> Result<bool> {
    if let Some(found) = run.book_table {
        return Ok(found);
    }
    let found: bool = sqlx::query_scalar("SELECT to_regclass('book_page') IS NOT NULL")
        .fetch_one(&mut *run.tx)
        .await
        .context("failed to look for the book_page table")?;
    if found {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('trovato_book.outline'))")
            .execute(&mut *run.tx)
            .await
            .context("failed to take the outline lock")?;
    }
    run.book_table = Some(found);
    Ok(found)
}

/// Refuse an id that is not an item of the run's site (stored, or written by
/// an earlier line).
async fn require_item(run: &mut Run<'_>, id: Uuid, what: &str) -> Result<()> {
    require_id(id, what)?;
    let translation: Option<bool> =
        sqlx::query_scalar("SELECT kind = 8 FROM item WHERE id = $1 AND tenant_id = $2")
            .bind(id)
            .bind(run.tenant)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to look up an item")?;
    if translation == Some(true) {
        anyhow::bail!("{what} {id} is a translation: an outline holds the item it is of");
    }
    if translation.is_none() {
        refuse_other_site(run, SiteTable::Item, id).await?;
        anyhow::bail!("{what} {id} is not an item of this site (stored, or on an earlier line)");
    }
    Ok(())
}

/// A stored place in an outline.
#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct Place {
    book_id: Uuid,
    parent_item_id: Option<Uuid>,
    weight: i32,
}

/// Import one `book_page` record: place the item in its book, or move it, or
/// find it already there.
pub(crate) async fn import_book_page(run: &mut Run<'_>, r: BookPageRecord) -> Result<Outcome> {
    require_plugin(run).await?;
    require_item(run, r.item, "item").await?;
    require_item(run, r.book, "book").await?;
    if let Some(parent) = r.parent {
        require_item(run, parent, "parent").await?;
        if parent == r.item {
            anyhow::bail!("item {} is its own parent: that is a cycle", r.item);
        }
    }
    // A page with no parent in a book it does not root is a top level page, as
    // the plugin's place screen writes for a blank parent.
    if r.item == r.book && r.parent.is_some() {
        anyhow::bail!("the root of a book has no parent");
    }

    let wanted = Place {
        book_id: r.book,
        parent_item_id: r.parent,
        weight: r.weight,
    };
    let stored: Option<Place> = sqlx::query_as(
        "SELECT book_id, parent_item_id, weight FROM book_page WHERE item_id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(r.item)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the page")?;
    if stored.as_ref() == Some(&wanted) {
        return Ok(Outcome::Unchanged);
    }
    sqlx::query(
        "INSERT INTO book_page (item_id, book_id, parent_item_id, weight) \
         VALUES ($1::uuid, $2::uuid, $3::uuid, $4) \
         ON CONFLICT (item_id) DO UPDATE SET \
         book_id = EXCLUDED.book_id, parent_item_id = EXCLUDED.parent_item_id, \
         weight = EXCLUDED.weight",
    )
    .bind(r.item)
    .bind(r.book)
    .bind(r.parent)
    .bind(r.weight)
    .execute(&mut *run.tx)
    .await
    .context("failed to write the page")?;
    Ok(if stored.is_some() {
        Outcome::Updated
    } else {
        Outcome::Created
    })
}

/// Import one `delete` record naming a page's place in an outline, by item:
/// remove it as the plugin's remove screen does. The item stays. An item
/// that is in no outline is unchanged, so a rerun is idempotent.
pub(crate) async fn delete_book_page(run: &mut Run<'_>, item: Uuid) -> Result<Outcome> {
    require_id(item, "id")?;
    require_plugin(run).await?;
    let stored: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM item WHERE id = $1 AND tenant_id = $2")
            .bind(item)
            .bind(run.tenant)
            .fetch_optional(&mut *run.tx)
            .await
            .context("failed to look up the item")?;
    if stored.is_none() {
        refuse_other_site(run, SiteTable::Item, item).await?;
        return Ok(Outcome::Unchanged);
    }
    if remove_page(run, item).await? {
        Ok(Outcome::Deleted)
    } else {
        Ok(Outcome::Unchanged)
    }
}

/// Take `item` out of its outline, when it is in one, before the item itself
/// is deleted: `trovato_book` leaves a deleted item's row behind, and its
/// children would read as roots. Nothing when the plugin's table does not
/// exist, or the item is in no outline.
pub(crate) async fn forget_item(run: &mut Run<'_>, item: Uuid) -> Result<()> {
    if table_exists(run).await? {
        remove_page(run, item).await?;
    }
    Ok(())
}

/// Remove the place of `item`, as the plugin's remove screen does: the root
/// of a book takes the whole book with it (every page's `book_id` names it),
/// any other page's children go to its own parent. Whether `item` was in an
/// outline.
async fn remove_page(run: &mut Run<'_>, item: Uuid) -> Result<bool> {
    let place: Option<Place> = sqlx::query_as(
        "SELECT book_id, parent_item_id, weight FROM book_page WHERE item_id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(item)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the page")?;
    let Some(place) = place else {
        return Ok(false);
    };
    match place.parent_item_id {
        None => {
            sqlx::query("DELETE FROM book_page WHERE book_id = $1::uuid AND tenant_id = $2")
                .bind(place.book_id)
                .bind(run.tenant)
                .execute(&mut *run.tx)
                .await
                .context("failed to remove the book")?;
        }
        Some(parent) => {
            sqlx::query(
                "UPDATE book_page SET parent_item_id = $1::uuid WHERE parent_item_id = $2::uuid AND tenant_id = $3",
            )
            .bind(parent)
            .bind(item)
            .bind(run.tenant)
            .execute(&mut *run.tx)
            .await
            .context("failed to reparent the page's children")?;
            sqlx::query("DELETE FROM book_page WHERE item_id = $1::uuid AND tenant_id = $2")
                .bind(item)
                .bind(run.tenant)
                .execute(&mut *run.tx)
                .await
                .context("failed to remove the page")?;
        }
    }
    Ok(true)
}

/// Check the outlines the file wrote, once it has been read: for each page a
/// `book_page` record placed (its line and item), that its book has a root,
/// its parent is a page of the same book, no page of another book hangs under
/// it, and no cycle leads back to it.
pub(crate) async fn verify(
    run: &mut Run<'_>,
    pages: &[(usize, Uuid)],
) -> std::result::Result<(), ImportFailed> {
    if pages.is_empty() {
        return Ok(());
    }
    verify_inner(run, pages)
        .await
        .map_err(|(line, message)| ImportFailed { line, message })
}

/// [`verify`], failing with the line and the reason.
async fn verify_inner(
    run: &mut Run<'_>,
    pages: &[(usize, Uuid)],
) -> std::result::Result<(), (usize, String)> {
    let read = |e: sqlx::Error| (0, format!("failed to read the outline: {e}"));
    let items: Vec<Uuid> = pages.iter().map(|(_, item)| *item).collect();
    // Every page of every book the file touched, as the transaction holds
    // them now: the file's own records and what was stored already.
    let rows: Vec<(Uuid, Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT item_id, book_id, parent_item_id FROM book_page \
         WHERE tenant_id = $2 \
         AND book_id IN (SELECT book_id FROM book_page WHERE item_id = ANY($1))",
    )
    .bind(&items)
    .bind(run.tenant)
    .fetch_all(&mut *run.tx)
    .await
    .map_err(read)?;
    let by_item: HashMap<Uuid, (Uuid, Option<Uuid>)> = rows
        .iter()
        .map(|(item, book, parent)| (*item, (*book, *parent)))
        .collect();
    // A page of another book under a page the file moved or placed.
    let strays: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT c.parent_item_id, c.item_id FROM book_page c \
         JOIN book_page p ON p.item_id = c.parent_item_id \
         WHERE c.parent_item_id = ANY($1) AND c.book_id <> p.book_id",
    )
    .bind(&items)
    .fetch_all(&mut *run.tx)
    .await
    .map_err(read)?;

    let mut sound: HashSet<Uuid> = HashSet::new();
    for (line, item) in pages {
        let Some((book, parent)) = by_item.get(item).copied() else {
            return Err((
                *line,
                format!("item {item} is in no outline: a later record removed its place"),
            ));
        };
        let root_is_a_root = by_item
            .get(&book)
            .is_some_and(|(root_book, root_parent)| *root_book == book && root_parent.is_none());
        if !root_is_a_root {
            return Err((
                *line,
                format!("book {book} has no root: no record places it as its own book"),
            ));
        }
        if let Some(parent) = parent {
            match by_item.get(&parent) {
                Some((parent_book, _)) if *parent_book == book => {}
                Some(_) => {
                    return Err((
                        *line,
                        format!("parent {parent} is a page of another book, not of book {book}"),
                    ));
                }
                None => {
                    return Err((
                        *line,
                        format!("parent {parent} is not a page of any book (no record places it)"),
                    ));
                }
            }
        }
        if let Some((_, stray)) = strays.iter().find(|(parent, _)| parent == item) {
            return Err((
                *line,
                format!("page {stray} of another book is still under item {item}"),
            ));
        }
        // Up to the root, with every page seen on the way.
        let mut seen = HashSet::from([*item]);
        let mut at = parent;
        while let Some(page) = at {
            if sound.contains(&page) {
                break;
            }
            if !seen.insert(page) {
                return Err((
                    *line,
                    format!("item {item} is under itself: the outline has a cycle through {page}"),
                ));
            }
            at = by_item.get(&page).and_then(|(_, up)| *up);
        }
        sound.extend(seen);
    }
    Ok(())
}
