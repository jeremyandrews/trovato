//! The tree of a menu's links, kept whole under a lock on the menu (BG15 part
//! 19): no link is its own ancestor, none is deeper than its menu's
//! `max_depth`, and no menu holds more than [`MAX_LINKS`] links, however the
//! writes that change them overlap.
//!
//! # The lock
//!
//! Every writer of a menu link item locks the `menu` row of each menu the write
//! touches ([`lock_menus`], [`lock_menu_of_link`]), two in name order, as the
//! first thing its transaction does, before any item row: `ItemService`'s
//! create, update and delete (`Item::create_with_file_refs`,
//! `Item::update_with_file_refs`, `Item::delete_in`, whose delete is also
//! `trovato import`'s and config import's), and `trovato generate`. The lock is
//! `FOR NO KEY UPDATE`: two writes of one menu's links wait for each other, and
//! neither waits for a tile naming the menu, whose trigger takes a key share.
//!
//! A write of a link then checks, in [`crate::content::item_write::apply_row_effects`],
//! which every writer calls, what it leaves ([`check_link_write`]), taking the
//! lock again first: free when it is held. A writer that forgot it is checked
//! under it all the same, having taken it after its item row; it may then wait
//! on another writer, and the database ends one of the two with a deadlock
//! error, which stores nothing. The checks read the rows as the write left them, each
//! against every write to the menu committed before it.
//!
//! # The checks
//!
//! They run for a link written with a parent other than it had, a new link,
//! and a link in another menu than it was; for nothing else.
//!
//! - **Loop**: one recursive read up from the new parent (and from the old one),
//!   at most `max_depth + 1` rows by the primary key of `item`; the link may
//!   not be among them.
//! - **Depth**: the new parent's depth (a top link is at 1) plus the height of
//!   the link with the links under it, from one recursive read down over the
//!   menu's links (by `idx_item_menu_links`), at most `max_depth`.
//! - **Count**: a new link is refused when its menu then holds more than
//!   [`MAX_LINKS`], counted by the menu's index and never past one more.
//!
//! A menu that holds a loop or links deeper than it allows, written past these
//! checks, is never stuck: a write is refused only when it makes either worse
//! than it was (a link that was in a loop may stay in one, a branch that was
//! too deep may be moved to where it is less so), and every read stops at a
//! link it has seen.
//!
//! # Deleting a link
//!
//! The links under a deleted link move to its parent, each with a revision, in
//! the delete's transaction, under the lock ([`move_children`]).

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

use super::constraints;
use super::field_values::{FieldValueError, InvalidFieldValues};
use super::kind::MENU_LINK_CODE;
use super::menu_link_kind::PARENT;

/// The most links one menu holds.
pub const MAX_LINKS: i64 = 10_000;

/// The link `{alias}.fields` names as its parent, in SQL: the first id in the
/// value, as [`crate::content::references::ids_in`] reads one, or `NULL`.
fn parent_sql(alias: &str) -> String {
    format!(
        "substring(({alias}.fields -> '{PARENT}')::text from \
         '[0-9a-fA-F]{{8}}-[0-9a-fA-F]{{4}}-[0-9a-fA-F]{{4}}-[0-9a-fA-F]{{4}}-[0-9a-fA-F]{{12}}')::uuid"
    )
}

/// Lock the menus `names` of the site written now until the transaction on
/// `conn` ends, in name order: the first statement of a writer of menu links.
///
/// # Errors
///
/// [`InvalidFieldValues`] on the parent field when the site has no such menu
/// (none is made by naming it), or the statement's failure.
pub async fn lock_menus(conn: &mut PgConnection, names: &[&str]) -> Result<()> {
    if super::item_checks::test_hooks::menu_lock_disabled() {
        return Ok(());
    }
    let mut names = names.to_vec();
    names.sort_unstable();
    names.dedup();
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM menu WHERE tenant_id = $1 AND name = ANY($2) \
         ORDER BY name FOR NO KEY UPDATE",
    )
    .bind(crate::tenant_scope::write_tenant())
    .bind(&names)
    .fetch_all(conn)
    .await
    .context("failed to lock the menus")?;
    if found.len() < names.len() {
        return Err(no_menu());
    }
    Ok(())
}

/// Lock the menu link `id` is in, as [`lock_menus`] does, saying which it is:
/// `None` for an item that is no link of the request's site.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn lock_menu_of_link(conn: &mut PgConnection, id: Uuid) -> Result<Option<String>> {
    let lock = if super::item_checks::test_hooks::menu_lock_disabled() {
        ""
    } else {
        " FOR NO KEY UPDATE OF m"
    };
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT m.name FROM item i JOIN menu m ON m.tenant_id = i.tenant_id AND m.name = i.menu_name \
         WHERE i.id = $1 AND i.kind = $2{}{lock}",
        crate::tenant_scope::sql_filter("i.tenant_id")
    )))
    .bind(id)
    .bind(MENU_LINK_CODE)
    .fetch_optional(conn)
    .await
    .context("failed to lock the link's menu")
}

/// The statement that locks the menu of the menu link `$2` (none for any other
/// item) in [`crate::models::Item::delete_in`]'s first statement, before any
/// item row: a CTE named `held`, which the statement must read.
pub(crate) fn hold_menu_of_deleted_cte() -> String {
    format!(
        "held AS (SELECT m.name FROM item i \
         JOIN menu m ON m.tenant_id = i.tenant_id AND m.name = i.menu_name \
         WHERE i.id = $2 AND i.kind = {MENU_LINK_CODE}{} FOR NO KEY UPDATE OF m)",
        crate::tenant_scope::sql_filter("i.tenant_id")
    )
}

/// A link write, as [`check_link_write`] judges it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkWrite<'a> {
    /// The link.
    pub id: Uuid,
    /// The menu it was in and its fields, `None` for a new link.
    pub old: Option<(&'a str, &'a Value)>,
    /// The menu it is in now and its fields.
    pub new: (&'a str, &'a Value),
}

/// The link `fields` name as their parent, as the SQL of [`parent_sql`] reads
/// it.
fn parent_in(fields: &Value) -> Option<Uuid> {
    let mut ids = std::collections::BTreeSet::new();
    super::references::ids_in(&fields[PARENT], &mut ids);
    ids.pop_first()
}

/// Whether `write` changes what the checks judge: a new link, a link in
/// another menu, or another parent.
pub(crate) fn needs_check(write: &LinkWrite<'_>) -> bool {
    match write.old {
        None => true,
        Some((menu, fields)) => menu != write.new.0 || parent_in(fields) != parent_in(write.new.1),
    }
}

/// How far up a chain of links goes, as one recursive read finds it.
#[derive(Debug, Clone, Copy)]
struct Chain {
    /// Whether its first link is a link of the menu.
    found: bool,
    /// How many links it holds, up to the top, or past `max_depth` (a chain
    /// that loops or goes on is `max_depth + 1`).
    depth: i32,
    /// Whether the written link is in it.
    holds_link: bool,
}

/// Check, under the menu's lock, what `write` leaves: the link is not its own
/// ancestor, it and the links under it are no deeper than its menu allows, and
/// a new link is not one more than [`MAX_LINKS`]. Run after the write's own
/// statements, in its transaction; takes the lock on the menus first, which
/// the writer holds already.
///
/// # Errors
///
/// [`InvalidFieldValues`] on the parent field, code `cycle`, `max_depth`,
/// `cardinality` or `shape` (a parent that is not a link of the menu), or a
/// statement's failure.
pub(crate) async fn check_link_write(conn: &mut PgConnection, write: LinkWrite<'_>) -> Result<()> {
    let (menu, fields) = write.new;
    let mut menus = vec![menu];
    if let Some((old, _)) = write.old {
        menus.push(old);
    }
    menus.sort_unstable();
    menus.dedup();
    let lock = if super::item_checks::test_hooks::menu_lock_disabled() {
        ""
    } else {
        " FOR NO KEY UPDATE OF m"
    };
    let held: Vec<(String, i32, Uuid)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT m.name, m.max_depth, m.tenant_id FROM item i \
         JOIN menu m ON m.tenant_id = i.tenant_id AND m.name = ANY($2) \
         WHERE i.id = $1{} ORDER BY m.name{lock}",
        crate::tenant_scope::sql_filter("i.tenant_id")
    )))
    .bind(write.id)
    .bind(&menus)
    .fetch_all(&mut *conn)
    .await
    .context("failed to lock the link's menu")?;
    let Some(&(_, max_depth, tenant)) = held.iter().find(|(name, _, _)| name == menu) else {
        return Err(no_menu());
    };
    let moved_in = write.old.is_none_or(|(old, _)| old != menu);
    if moved_in && count_links(conn, tenant, menu).await? > MAX_LINKS {
        return Err(refused(
            constraints::CARDINALITY,
            format!("This menu holds {MAX_LINKS} links, the most a menu may hold."),
        ));
    }
    let new_parent = parent_in(fields);
    // Where the link was, in its menu as it was: none for a new link or one
    // that came from another menu.
    let old_parent = write
        .old
        .filter(|(old, _)| *old == menu)
        .and_then(|(_, f)| parent_in(f));
    let chains = chains_up(
        conn, write.id, tenant, menu, max_depth, new_parent, old_parent,
    )
    .await?;
    let (new_chain, old_chain) = chains;
    if new_parent.is_some() && !new_chain.found {
        return Err(InvalidFieldValues(vec![FieldValueError::on_field(
            PARENT,
            "Parent link: is not a link of the same menu.",
        )])
        .into());
    }
    let was_in_a_loop = old_chain.holds_link;
    if new_chain.holds_link && !was_in_a_loop {
        return Err(refused(
            constraints::CYCLE,
            "Parent link: is this link or one of the links under it.".to_string(),
        ));
    }
    let height = if write.old.is_some() {
        height_of(conn, write.id, tenant, menu, max_depth).await?
    } else {
        1
    };
    let deepest = new_chain.depth + height;
    let was = if write.old.is_some_and(|(old, _)| old == menu) {
        old_chain.depth + height
    } else {
        0
    };
    if deepest > max_depth && deepest > was {
        return Err(refused(
            constraints::MAX_DEPTH,
            format!(
                "Parent link: would put links deeper than the {max_depth} levels this menu has."
            ),
        ));
    }
    super::item_checks::test_hooks::after_menu_check().await;
    Ok(())
}

/// A refusal on the parent field.
fn refused(code: &'static str, message: String) -> anyhow::Error {
    InvalidFieldValues(vec![FieldValueError::coded(PARENT, code, message)]).into()
}

/// The refusal of a link in a menu the site does not have.
fn no_menu() -> anyhow::Error {
    InvalidFieldValues(vec![FieldValueError::coded(
        PARENT,
        constraints::SHAPE,
        "This site has no such menu.",
    )])
    .into()
}

/// How many links `menu` of `tenant` holds, counted no further than one more
/// than [`MAX_LINKS`]: an index only read of `idx_item_menu_links`.
async fn count_links(conn: &mut PgConnection, tenant: Uuid, menu: &str) -> Result<i64> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM (SELECT 1 FROM item WHERE tenant_id = $1 AND menu_name = $2 \
         AND kind = $3{} LIMIT $4) l",
        crate::tenant_scope::sql_filter("tenant_id")
    )))
    .bind(tenant)
    .bind(menu)
    .bind(MENU_LINK_CODE)
    .bind(MAX_LINKS + 1)
    .fetch_one(conn)
    .await
    .context("failed to count the menu's links")
}

/// The chains up from `new_parent` and from `old_parent` in one recursive read
/// by the primary key of `item`: the first as the rows are, the second as they
/// were, with `link` under `old_parent`. Each stops at the top, at a link it
/// has seen, or past `max_depth` links. No parent is a chain of none.
#[allow(clippy::too_many_arguments)] // One read's every bound; a struct would only rename them.
async fn chains_up(
    conn: &mut PgConnection,
    link: Uuid,
    tenant: Uuid,
    menu: &str,
    max_depth: i32,
    new_parent: Option<Uuid>,
    old_parent: Option<Uuid>,
) -> Result<(Chain, Chain)> {
    let none = Chain {
        found: false,
        depth: 0,
        holds_link: false,
    };
    let (seeds, parents): (Vec<Uuid>, Vec<Option<Uuid>>) = [
        new_parent.map(|p| (p, new_parent)),
        old_parent.map(|p| (p, old_parent)),
    ]
    .into_iter()
    .flatten()
    .unzip();
    if seeds.is_empty() {
        return Ok((none, none));
    }
    let which: Vec<i32> = [new_parent.map(|_| 0), old_parent.map(|_| 1)]
        .into_iter()
        .flatten()
        .collect();
    let parent = parent_sql("l");
    let filter = crate::tenant_scope::sql_filter("l.tenant_id");
    let rows: Vec<(i32, i32, Option<Uuid>, bool, bool)> = sqlx::query_as(AssertSqlSafe(format!(
        "WITH RECURSIVE up (seed, id, parent, depth, path, holds_link, link_parent) AS ( \
             SELECT s.seed, l.id, CASE WHEN l.id = $1 THEN s.link_parent ELSE {parent} END, 1, \
                    ARRAY[l.id], l.id = $1, s.link_parent \
             FROM unnest($2::uuid[], $3::uuid[], $4::int[]) AS s (id, link_parent, seed) \
             JOIN item l ON l.id = s.id AND l.tenant_id = $5 AND l.menu_name = $6 \
                  AND l.kind = $7{filter} \
           UNION ALL \
             SELECT u.seed, l.id, CASE WHEN l.id = $1 THEN u.link_parent ELSE {parent} END, \
                    u.depth + 1, u.path || l.id, u.holds_link OR l.id = $1, u.link_parent \
             FROM up u JOIN item l ON l.id = u.parent AND l.tenant_id = $5 \
                  AND l.menu_name = $6 AND l.kind = $7{filter} \
             WHERE u.depth <= $8 AND NOT l.id = ANY(u.path)) \
         SELECT DISTINCT ON (seed) seed, depth, parent, COALESCE(parent = ANY(path), FALSE), holds_link \
         FROM up ORDER BY seed, depth DESC"
    )))
    .bind(link)
    .bind(&seeds)
    .bind(&parents)
    .bind(&which)
    .bind(tenant)
    .bind(menu)
    .bind(MENU_LINK_CODE)
    .bind(max_depth)
    .fetch_all(conn)
    .await
    .context("failed to read the links above")?;
    let mut chains = (none, none);
    for (seed, depth, parent, looped, holds_link) in rows {
        // The top, or a parent that is no link of the menu, ends a chain; a
        // link seen before, or one past the menu's depth, leaves it unended.
        let ended = parent.is_none() || (!looped && depth <= max_depth);
        let chain = Chain {
            found: true,
            depth: if ended { depth } else { max_depth + 1 },
            holds_link,
        };
        if seed == 0 {
            chains.0 = chain;
        } else {
            chains.1 = chain;
        }
    }
    Ok(chains)
}

/// How many links high `link` is with the links under it (1 for none), up to
/// `max_depth + 1`: one recursive read down over the menu's links, read once by
/// `idx_item_menu_links`, stopping at a link it has seen.
async fn height_of(
    conn: &mut PgConnection,
    link: Uuid,
    tenant: Uuid,
    menu: &str,
    max_depth: i32,
) -> Result<i32> {
    let parent = parent_sql("l");
    let height: Option<i32> = sqlx::query_scalar(AssertSqlSafe(format!(
        "WITH RECURSIVE links AS MATERIALIZED ( \
             SELECT l.id, {parent} AS parent FROM item l \
             WHERE l.tenant_id = $2 AND l.menu_name = $3 AND l.kind = $4{}), \
         down (id, height, path) AS ( \
             SELECT $1::uuid, 1, ARRAY[$1::uuid] \
           UNION ALL \
             SELECT c.id, d.height + 1, d.path || c.id FROM down d \
             JOIN links c ON c.parent = d.id \
             WHERE d.height <= $5 AND NOT c.id = ANY(d.path)) \
         SELECT max(height) FROM down",
        crate::tenant_scope::sql_filter("l.tenant_id")
    )))
    .bind(link)
    .bind(tenant)
    .bind(menu)
    .bind(MENU_LINK_CODE)
    .bind(max_depth)
    .fetch_one(conn)
    .await
    .context("failed to read the links below")?;
    Ok(height.unwrap_or(1))
}

/// Move the links under the menu link `id`, in `menu`, to its parent (to the
/// top when it has none, or when the parent is the link itself, in a loop
/// stored past the checks), each with a revision saying so, before `id` is
/// deleted in the same transaction; their references to it go to the parent.
/// The caller holds the lock on the menu ([`lock_menus`]) and the row of `id`.
/// Returns the links it moved.
///
/// One statement to find and lock them, and one more to move them when there
/// are any.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn move_children(
    conn: &mut PgConnection,
    id: Uuid,
    menu: &str,
) -> Result<Vec<Uuid>> {
    let parent = parent_sql("c");
    let children: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT c.id FROM item c \
         WHERE c.tenant_id = (SELECT t.tenant_id FROM item t WHERE t.id = $1{}) AND c.menu_name = $2 \
         AND c.kind = $3 AND c.id <> $1 AND {parent} = $1{} ORDER BY c.id FOR UPDATE",
        crate::tenant_scope::sql_filter("t.tenant_id"),
        crate::tenant_scope::sql_filter("c.tenant_id")
    )))
    .bind(id)
    .bind(menu)
    .bind(MENU_LINK_CODE)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the links under a deleted link")?;
    if children.is_empty() {
        return Ok(children);
    }
    let revisions: Vec<Uuid> = children.iter().map(|_| Uuid::now_v7()).collect();
    let gone_parent = parent_sql("g");
    sqlx::query(AssertSqlSafe(format!(
        "WITH gone AS ( \
             SELECT g.fields -> '{PARENT}' AS value, {gone_parent} AS id FROM item g WHERE g.id = $1{gone_filter}), \
         moving AS ( \
             SELECT c.id, r.rev, c.author_id, c.title, c.status, c.tenant_id, c.retention_days, \
                    CASE WHEN gone.id IS NULL OR gone.id = c.id THEN c.fields - '{PARENT}' \
                         ELSE jsonb_set(c.fields, '{{{PARENT}}}', gone.value) END AS fields, \
                    NULLIF(gone.id, c.id) AS parent \
             FROM unnest($2::uuid[], $3::uuid[]) AS r (id, rev) \
             JOIN item c ON c.id = r.id{filter} CROSS JOIN gone), \
         revisions AS ( \
             INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                        log, tenant_id, retention_days) \
             SELECT rev, id, author_id, title, status, fields, $4, $5, tenant_id, retention_days \
             FROM moving), \
         rows AS ( \
             UPDATE item c SET fields = m.fields, current_revision_id = m.rev, changed = $4 \
             FROM moving m WHERE c.id = m.id) \
         UPDATE item_reference r SET target_id = m.parent FROM moving m \
         WHERE r.source_id = m.id AND r.target_id = $1 AND r.field = '{PARENT}' \
           AND m.parent IS NOT NULL",
        filter = crate::tenant_scope::sql_filter("c.tenant_id"),
        gone_filter = crate::tenant_scope::sql_filter("g.tenant_id"),
    )))
    .bind(id)
    .bind(&children)
    .bind(&revisions)
    .bind(chrono::Utc::now().timestamp())
    .bind("Moved up: the link it was under was deleted")
    .execute(&mut *conn)
    .await
    .context("failed to move the links under a deleted link")?;
    Ok(children)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_write_is_checked_when_it_moves_a_link_or_makes_one() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let under_a = json!({ "parent": a, "weight": 1 });
        let under_a_heavier = json!({ "parent": a.to_string(), "weight": 2 });
        let under_b = json!({ "parent": b });
        let top = json!({ "weight": 1 });
        let write = |old: Option<(&'static str, &'static Value)>, new| LinkWrite {
            id: Uuid::nil(),
            old,
            new,
        };
        let leak = |v: Value| -> &'static Value { Box::leak(Box::new(v)) };
        let (under_a, under_a_heavier, under_b, top) = (
            leak(under_a),
            leak(under_a_heavier),
            leak(under_b),
            leak(top),
        );
        assert!(needs_check(&write(None, ("main", top))));
        assert!(!needs_check(&write(
            Some(("main", under_a)),
            ("main", under_a_heavier)
        )));
        assert!(needs_check(&write(
            Some(("main", under_a)),
            ("main", under_b)
        )));
        assert!(needs_check(&write(Some(("main", under_a)), ("main", top))));
        assert!(needs_check(&write(Some(("main", top)), ("side", top))));
    }
}
