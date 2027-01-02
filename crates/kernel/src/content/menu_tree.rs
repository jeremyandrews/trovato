//! The tree of a menu's links, kept whole under a lock on the menu (BG15 part
//! 19): no link is its own ancestor, none is deeper than its menu's
//! `max_depth`, and no menu holds more than [`MAX_LINKS`] links, however the
//! writes that change them overlap.
//!
//! # The lock
//!
//! Every writer of a menu link item locks the `menu` row of each menu the write
//! touches ([`lock_menus`], `lock_menu_of_link`), two in name order, as the
//! first thing its transaction does, before any item row: `ItemService`'s
//! create, update and delete (`Item::create_with_file_refs`,
//! `Item::update_with_file_refs`, `Item::delete_in`, whose delete is also
//! `trovato import`'s and config import's), and `trovato generate`. The lock is
//! `FOR NO KEY UPDATE`: two writes of one menu's links wait for each other, and
//! neither waits for a tile naming the menu, whose trigger takes a key share.
//!
//! A write of a link then checks, in [`crate::content::item_write::apply_row_effects`],
//! which every writer calls, what it leaves (`check_link_write`), taking the
//! lock again first: one more statement, which waits for nothing when the lock
//! is held. A writer that did not take it first takes it after its item row
//! without waiting (`NOWAIT`): `Item::update_with_file_refs` then starts again
//! with the menu locked first, and any other writer fails, storing nothing.
//!
//! `trovato import` writes its whole file in one transaction and locks each
//! record's rows as it comes to it, menus included; two imports that delete
//! links of two menus in opposite orders may wait on each other, as two that
//! write the same two items in opposite orders may, and the database then
//! ends one of them, which stores nothing.
//!
//! # The checks
//!
//! They run for a link written with a parent other than it had, a new link,
//! and a link in another menu than it was; for nothing else. A menu is as deep
//! as its `max_depth` allows, and never deeper than [`DEPTH_LIMIT`]. (Pages draw
//! one level more, which only an import or SQL can store.)
//!
//! - **Parent**: a link's parent is the id of another link of the same menu,
//!   written as a hyphenated lower case UUID string (`parent_in`), which the
//!   checks' SQL reads as Rust does.
//! - **Loop**: one recursive read up from the new parent (and from the old one),
//!   one row per level by the primary key of `item`; the link may not be
//!   among them.
//! - **Depth**: the new parent's depth (a top link is at 1) plus the height of
//!   the link with the links under it, from one recursive read down over the
//!   menu's links (by `idx_item_menu_links`), at most the menu's depth.
//! - **Count**: a new link is refused when its menu then holds more than
//!   [`MAX_LINKS`], counted by the menu's index and never past one more.
//!
//! A menu that holds a loop or links deeper than it allows, written past these
//! checks, is never stuck: a write is refused only when it makes either worse
//! than it was. A link that was in a loop may stay in one of no link that was
//! not in it before; a branch that was too deep may go where it is no deeper.
//! Only then are the chains up read to their ends, at most [`MAX_LINKS`] rows
//! each. Every read stops at a link it has seen, or at a bound.
//!
//! # Deleting a link
//!
//! The links under a deleted link move to its parent, each with a revision, in
//! the delete's transaction, under the lock (`move_children`).

use std::collections::HashSet;

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

use super::constraints;
use super::field_values::{FieldValueError, InvalidFieldValues};
use super::kind::MENU_LINK_CODE;
use super::menu_link_kind::PARENT;
use crate::models::menu_link_store::UNDER;

/// The most links one menu holds.
pub const MAX_LINKS: i64 = 10_000;

/// The most levels a menu holds, whatever its `max_depth`; `menu::navigation` draws
/// one more.
pub const DEPTH_LIMIT: i32 = 16;

/// The link `{alias}.fields` names as its parent, in SQL, as [`parent_in`]
/// reads it: a string that is a hyphenated lower case UUID, or `NULL`.
fn parent_sql(alias: &str) -> String {
    format!(
        "CASE WHEN jsonb_typeof({alias}.fields -> '{PARENT}') = 'string' \
         AND ({alias}.fields ->> '{PARENT}') ~ \
         '^[0-9a-f]{{8}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{12}}$' \
         THEN ({alias}.fields ->> '{PARENT}')::uuid END"
    )
}

/// A parent value that is neither empty nor a link's id as [`parent_in`]
/// takes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NoParentId;

/// The link `fields` name as their parent: `Ok(None)` for none (an empty
/// value), the id for a string that is one, hyphenated and lower case, as a
/// link is written ([`crate::content::menu_link_kind::NewMenuLink`]), and
/// [`NoParentId`] for any other value, which names no link.
pub(crate) fn parent_in(fields: &Value) -> std::result::Result<Option<Uuid>, NoParentId> {
    let value = fields.get(PARENT);
    if constraints::is_empty(value) {
        return Ok(None);
    }
    match value {
        Some(Value::String(s)) => match Uuid::parse_str(s) {
            Ok(id) if id.hyphenated().to_string() == *s => Ok(Some(id)),
            _ => Err(NoParentId),
        },
        _ => Err(NoParentId),
    }
}

/// How a statement over `menu` alone locks the menus it finds.
pub(crate) fn menu_lock() -> &'static str {
    if super::item_checks::test_hooks::menu_lock_disabled() {
        ""
    } else {
        " FOR NO KEY UPDATE"
    }
}

/// Lock the menus `names` of the site written now until the transaction on
/// `conn` ends, in name order: the first statement of a writer of menu links.
///
/// # Errors
///
/// [`InvalidFieldValues`] on the parent field when the site has no such menu
/// (none is made by naming it), or the statement's failure.
pub async fn lock_menus(conn: &mut PgConnection, names: &[&str]) -> Result<()> {
    locked_menus(conn, names).await.map(|_| ())
}

/// [`lock_menus`], saying each menu's `max_depth`, in name order.
pub(crate) async fn locked_menus(
    conn: &mut PgConnection,
    names: &[&str],
) -> Result<Vec<(String, i32)>> {
    let mut names = names.to_vec();
    names.sort_unstable();
    names.dedup();
    let lock = menu_lock();
    let found: Vec<(String, i32)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT name, max_depth FROM menu WHERE tenant_id = $1 AND name = ANY($2) \
         ORDER BY name{lock}"
    )))
    .bind(crate::tenant_scope::write_tenant())
    .bind(&names)
    .fetch_all(conn)
    .await
    .context("failed to lock the menus")?;
    if found.len() < names.len() {
        return Err(no_menu());
    }
    Ok(found)
}

/// A menu link's row was locked before its menu, whose lock another write
/// holds: the writer starts again, locking the menu first. It carries what the
/// writer needs to.
#[derive(Debug)]
pub(crate) struct MenuNotHeld<T>(pub T);

impl<T> std::fmt::Display for MenuNotHeld<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a menu link's menu is locked by another write")
    }
}

impl<T: std::fmt::Debug> std::error::Error for MenuNotHeld<T> {}

/// Lock the menu link `id` is in, as [`lock_menus`] does, saying which it is:
/// `None` for an item that is no link of the request's site. With `nowait`,
/// for a writer that holds the link's row already, a lock another write holds
/// is `Ok(Err(()))`, never waited for.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn lock_menu_of_link(
    conn: &mut PgConnection,
    id: Uuid,
    nowait: bool,
) -> Result<std::result::Result<Option<String>, ()>> {
    let lock = match (super::item_checks::test_hooks::menu_lock_disabled(), nowait) {
        (true, _) => "",
        (false, false) => " FOR NO KEY UPDATE OF m",
        (false, true) => " FOR NO KEY UPDATE OF m NOWAIT",
    };
    let found = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT m.name FROM item i JOIN menu m ON m.tenant_id = i.tenant_id AND m.name = i.menu_name \
         WHERE i.id = $1 AND i.kind = {MENU_LINK_CODE}{}{lock}",
        crate::tenant_scope::sql_filter("i.tenant_id")
    )))
    .bind(id)
    .fetch_optional(conn)
    .await;
    match found {
        Ok(menu) => Ok(Ok(menu)),
        // `lock_not_available`.
        Err(sqlx::Error::Database(e)) if nowait && e.code().as_deref() == Some("55P03") => {
            Ok(Err(()))
        }
        Err(e) => Err(e).context("failed to lock the link's menu"),
    }
}

/// The statement that locks the menu of the menu link `$2` (none for any other
/// item) in [`crate::models::Item::delete_in`]'s first statement, before any
/// item row: a CTE named `held`, which the statement must read. With `tenant`,
/// an SQL expression, only a link of that site's.
pub(crate) fn hold_menu_of_deleted_cte(tenant: Option<&str>) -> String {
    let site = tenant.map_or(String::new(), |t| format!(" AND i.tenant_id = {t}"));
    format!(
        "held AS (SELECT m.name FROM item i \
         JOIN menu m ON m.tenant_id = i.tenant_id AND m.name = i.menu_name \
         WHERE i.id = $2 AND i.kind = {MENU_LINK_CODE}{site}{} FOR NO KEY UPDATE OF m)",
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

/// Whether `write` changes what the checks judge: a new link, a link in
/// another menu, or another parent, or a parent that names no link.
pub(crate) fn needs_check(write: &LinkWrite<'_>) -> bool {
    match write.old {
        None => true,
        Some((menu, fields)) => {
            let new = parent_in(write.new.1);
            menu != write.new.0 || new.is_err() || parent_in(fields) != new
        }
    }
}

/// A chain of links up from one, as one recursive read finds it.
#[derive(Debug, Clone, Default)]
struct Chain {
    /// Whether its first link is a link of the menu.
    found: bool,
    /// How many links it holds, up to the top, or one past the bound it was
    /// read to (a chain that loops or goes on).
    depth: i32,
    /// Its links, from the first.
    ids: Vec<Uuid>,
}

impl Chain {
    /// The links of the chain before the written link, when it is in it: the
    /// loop the link is in.
    fn loop_to(&self, link: Uuid) -> Option<&[Uuid]> {
        self.ids
            .iter()
            .position(|id| *id == link)
            .map(|at| &self.ids[..at])
    }
}

/// The refusal of a parent that is the link itself or a link under it.
pub(crate) fn cycle() -> anyhow::Error {
    refused(
        constraints::CYCLE,
        "Parent link: is this link or one of the links under it.".to_string(),
    )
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
    let Ok(new_parent) = parent_in(fields) else {
        return Err(not_of_the_menu());
    };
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
    // The menus of the link's own site, whichever the request is on.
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
    let limit = max_depth.clamp(1, DEPTH_LIMIT);
    let moved_in = write.old.is_none_or(|(old, _)| old != menu);
    if moved_in && count_links(conn, tenant, menu).await? > MAX_LINKS {
        return Err(refused(
            constraints::CARDINALITY,
            format!("This menu holds {MAX_LINKS} links, the most a menu may hold."),
        ));
    }
    // Where the link was, in its menu as it was: none for a new link or one
    // that came from another menu.
    let same_menu = write.old.is_some_and(|(old, _)| old == menu);
    let old_parent = write
        .old
        .filter(|_| same_menu)
        .and_then(|(_, f)| parent_in(f).ok().flatten());
    let up = Up {
        link: write.id,
        tenant,
        menu,
        new_parent,
        old_parent,
    };
    let (mut new_chain, mut old_chain) = up.read(conn, limit).await?;
    if new_parent.is_some() && !new_chain.found {
        return Err(not_of_the_menu());
    }
    // Both past the limit, in a menu already too deep or in a loop: read to
    // the ends, to know whether the write makes it worse.
    if new_chain.depth > limit && old_chain.depth > limit {
        let bound = i32::try_from(MAX_LINKS).unwrap_or(i32::MAX);
        (new_chain, old_chain) = up.read(conn, bound).await?;
    }
    if let Some(new_loop) = new_chain.loop_to(write.id) {
        // Only a loop of links that were in the link's loop already.
        let was: HashSet<&Uuid> = old_chain
            .loop_to(write.id)
            .map(|l| l.iter().collect())
            .unwrap_or_default();
        if old_chain.loop_to(write.id).is_none() || !new_loop.iter().all(|id| was.contains(id)) {
            return Err(cycle());
        }
    }
    let height = if write.old.is_some() {
        height_of(conn, write.id, tenant, menu, limit).await?
    } else {
        1
    };
    let deepest = new_chain.depth + height;
    let was = if same_menu {
        old_chain.depth + height
    } else {
        0
    };
    if deepest > limit && deepest > was {
        let mut message =
            format!("Parent link: would put links deeper than the {limit} levels this menu has.");
        if limit < DEPTH_LIMIT {
            message.push_str(&format!(
                " The menu's settings can allow more: Most levels, up to {DEPTH_LIMIT}."
            ));
        }
        return Err(refused(constraints::MAX_DEPTH, message));
    }
    super::item_checks::test_hooks::after_menu_check().await;
    Ok(())
}

/// A refusal on the parent field.
fn refused(code: &'static str, message: String) -> anyhow::Error {
    InvalidFieldValues(vec![FieldValueError::coded(PARENT, code, message)]).into()
}

/// The refusal of a parent that is no link of the menu.
fn not_of_the_menu() -> anyhow::Error {
    InvalidFieldValues(vec![FieldValueError::on_field(
        PARENT,
        "Parent link: is not a link of the same menu.",
    )])
    .into()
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
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn count_links(conn: &mut PgConnection, tenant: Uuid, menu: &str) -> Result<i64> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM (SELECT 1 FROM item WHERE tenant_id = $1 AND menu_name = $2 \
         AND kind = {MENU_LINK_CODE}{} LIMIT $3) l",
        crate::tenant_scope::sql_filter("tenant_id")
    )))
    .bind(tenant)
    .bind(menu)
    .bind(MAX_LINKS + 1)
    .fetch_one(conn)
    .await
    .context("failed to count the menu's links")
}

/// The chains up from a link's new parent and from its old one.
struct Up<'a> {
    link: Uuid,
    tenant: Uuid,
    menu: &'a str,
    new_parent: Option<Uuid>,
    old_parent: Option<Uuid>,
}

impl Up<'_> {
    /// Both chains in one recursive read by the primary key of `item`, one row
    /// a level: the first as the rows are, the second as they were, with the
    /// link under `old_parent`. Each stops at the top, at a parent that is no
    /// link of the menu, or one past `bound` links (a loop goes on until then).
    /// No parent is a chain of none.
    async fn read(&self, conn: &mut PgConnection, bound: i32) -> Result<(Chain, Chain)> {
        let (seeds, parents): (Vec<Uuid>, Vec<Option<Uuid>>) = [
            self.new_parent.map(|p| (p, self.new_parent)),
            self.old_parent.map(|p| (p, self.old_parent)),
        ]
        .into_iter()
        .flatten()
        .unzip();
        if seeds.is_empty() {
            return Ok(Default::default());
        }
        let which: Vec<i32> = [self.new_parent.map(|_| 0), self.old_parent.map(|_| 1)]
            .into_iter()
            .flatten()
            .collect();
        let parent = parent_sql("l");
        let filter = crate::tenant_scope::sql_filter("l.tenant_id");
        let rows: Vec<(i32, i32, Vec<Uuid>)> = sqlx::query_as(AssertSqlSafe(format!(
            "WITH RECURSIVE up (seed, id, parent, depth, link_parent) AS ( \
                 SELECT s.seed, l.id, CASE WHEN l.id = $1 THEN s.link_parent ELSE {parent} END, \
                        1, s.link_parent \
                 FROM unnest($2::uuid[], $3::uuid[], $4::int[]) AS s (id, link_parent, seed) \
                 JOIN item l ON l.id = s.id AND l.tenant_id = $5 AND l.menu_name = $6 \
                      AND l.kind = {MENU_LINK_CODE}{filter} \
               UNION ALL \
                 SELECT u.seed, l.id, CASE WHEN l.id = $1 THEN u.link_parent ELSE {parent} END, \
                        u.depth + 1, u.link_parent \
                 FROM up u JOIN item l ON l.id = u.parent AND l.tenant_id = $5 \
                      AND l.menu_name = $6 AND l.kind = {MENU_LINK_CODE}{filter} \
                 WHERE u.depth <= $7) \
             SELECT seed, max(depth), array_agg(id ORDER BY depth) FROM up GROUP BY seed"
        )))
        .bind(self.link)
        .bind(&seeds)
        .bind(&parents)
        .bind(&which)
        .bind(self.tenant)
        .bind(self.menu)
        .bind(bound)
        .fetch_all(conn)
        .await
        .context("failed to read the links above")?;
        let mut chains: (Chain, Chain) = Default::default();
        for (seed, depth, ids) in rows {
            let chain = Chain {
                found: true,
                depth,
                ids,
            };
            if seed == 0 {
                chains.0 = chain;
            } else {
                chains.1 = chain;
            }
        }
        Ok(chains)
    }
}

/// How many links high `link` is with the links under it (1 for none), up to
/// `limit + 1`: one recursive read down over the menu's links, read once by
/// `idx_item_menu_links`, stopping at a link it has seen.
async fn height_of(
    conn: &mut PgConnection,
    link: Uuid,
    tenant: Uuid,
    menu: &str,
    limit: i32,
) -> Result<i32> {
    let parent = parent_sql("l");
    let height: Option<i32> = sqlx::query_scalar(AssertSqlSafe(format!(
        "WITH RECURSIVE links AS MATERIALIZED ( \
             SELECT l.id, {parent} AS parent FROM item l \
             WHERE l.tenant_id = $2 AND l.menu_name = $3 AND l.kind = {MENU_LINK_CODE}{}), \
         down (id, height, path) AS ( \
             SELECT $1::uuid, 1, ARRAY[$1::uuid] \
           UNION ALL \
             SELECT c.id, d.height + 1, d.path || c.id FROM down d \
             JOIN links c ON c.parent = d.id \
             WHERE d.height <= $4 AND NOT c.id = ANY(d.path)) \
         SELECT max(height) FROM down",
        crate::tenant_scope::sql_filter("l.tenant_id")
    )))
    .bind(link)
    .bind(tenant)
    .bind(menu)
    .bind(limit)
    .fetch_one(conn)
    .await
    .context("failed to read the links below")?;
    Ok(height.unwrap_or(1))
}

/// How many levels the links of `menu` of the site written now have, counted no
/// further than one past `limit`; 0 for a menu without links: one recursive read down from its top links, over the menu's links,
/// read once by `idx_item_menu_links`, to `limit + 1` levels. A link in a loop
/// that no top link leads to is not counted.
///
/// # Errors
///
/// The statement's failure.
pub(crate) async fn levels(conn: &mut PgConnection, menu: &str, limit: i32) -> Result<i32> {
    let parent = parent_sql("l");
    sqlx::query_scalar(AssertSqlSafe(format!(
        "WITH RECURSIVE links AS MATERIALIZED ( \
             SELECT l.id, {parent} AS parent FROM item l \
             WHERE l.tenant_id = $1 AND l.menu_name = $2 AND l.kind = {MENU_LINK_CODE}{}), \
         down (id, depth) AS ( \
             SELECT l.id, 1 FROM links l \
             WHERE l.parent IS NULL OR NOT EXISTS (SELECT 1 FROM links p WHERE p.id = l.parent) \
           UNION ALL \
             SELECT c.id, d.depth + 1 FROM down d JOIN links c ON c.parent = d.id \
             WHERE d.depth <= $3) \
         SELECT COALESCE(max(depth), 0) FROM down",
        crate::tenant_scope::sql_filter("l.tenant_id")
    )))
    .bind(crate::tenant_scope::write_tenant())
    .bind(menu)
    .bind(limit)
    .fetch_one(conn)
    .await
    .context("failed to read the menu's depth")
}

/// Move the links under the menu link `id`, in `menu`, to its parent (to the
/// top when it has none, or when the parent is the link itself, or one of
/// them, in a loop stored past the checks), each with a revision saying so,
/// before `id` is deleted in the same transaction; their references to it go
/// to the parent. The caller holds the lock on the menu ([`lock_menus`]) and
/// the row of `id`. A link of another menu that is under it (`models::menu_link_store::UNDER`)
/// goes with them, its menu locked too. Returns the links it moved.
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
    let children: Vec<(Uuid, String)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT c.id, c.menu_name FROM item c \
         WHERE c.tenant_id = (SELECT t.tenant_id FROM item t WHERE t.id = $1{}) \
         AND c.kind = {MENU_LINK_CODE} AND c.id <> $1 AND menu_link_above(c.fields) = $1{} \
         ORDER BY c.id FOR UPDATE",
        crate::tenant_scope::sql_filter("t.tenant_id"),
        crate::tenant_scope::sql_filter("c.tenant_id")
    )))
    .bind(id)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the links under a deleted link")?;
    if children.is_empty() {
        return Ok(Vec::new());
    }
    let beside: Vec<&str> = children
        .iter()
        .map(|(_, of)| of.as_str())
        .filter(|of| *of != menu)
        .collect();
    if !beside.is_empty() {
        lock_menus(&mut *conn, &beside).await?;
    }
    let children: Vec<Uuid> = children.into_iter().map(|(id, _)| id).collect();
    let revisions: Vec<Uuid> = children.iter().map(|_| Uuid::now_v7()).collect();
    sqlx::query(AssertSqlSafe(format!(
        "WITH gone AS ( \
             SELECT p.id, p.menu_name FROM item g \
             JOIN item p ON p.id = menu_link_above(g.fields) AND p.id <> $1 \
                  AND p.kind = {MENU_LINK_CODE} AND p.tenant_id = g.tenant_id \
             WHERE g.id = $1{gone_filter}), \
         moving AS ( \
             SELECT c.id, r.rev, c.author_id, c.title, c.status, c.tenant_id, c.stage_id, \
                    c.retention_days, gone.id AS parent, gone.menu_name = c.menu_name AS beside, \
                    (c.fields - '{PARENT}' - '{UNDER}') || CASE \
                        WHEN gone.id IS NULL THEN '{{}}'::jsonb \
                        WHEN gone.menu_name = c.menu_name THEN jsonb_build_object('{PARENT}', gone.id) \
                        ELSE jsonb_build_object('{UNDER}', gone.id) END AS fields \
             FROM unnest($2::uuid[], $3::uuid[]) AS r (id, rev) \
             JOIN item c ON c.id = r.id{filter} LEFT JOIN gone ON gone.id <> c.id), \
         revisions AS ( \
             INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                        log, tenant_id, retention_days) \
             SELECT rev, id, author_id, title, status, fields, $4, $5, tenant_id, retention_days \
             FROM moving), \
         rows AS ( \
             UPDATE item c SET fields = m.fields, current_revision_id = m.rev, changed = $4 \
             FROM moving m WHERE c.id = m.id), \
         parted AS ( \
             DELETE FROM item_reference r USING moving m \
             WHERE r.source_id = m.id AND r.target_id = $1 AND r.field = '{PARENT}') \
         INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                     source_live_published, tenant_id) \
         SELECT m.parent, m.id, '{PARENT}', m.stage_id, m.stage_id = $6 AND m.status = 1, \
                m.tenant_id \
         FROM moving m WHERE m.beside ON CONFLICT DO NOTHING",
        filter = crate::tenant_scope::sql_filter("c.tenant_id"),
        gone_filter = crate::tenant_scope::sql_filter("g.tenant_id"),
    )))
    .bind(id)
    .bind(&children)
    .bind(&revisions)
    .bind(chrono::Utc::now().timestamp())
    .bind("Moved up: the link it was under was deleted")
    .bind(crate::models::stage::LIVE_STAGE_ID)
    .execute(&mut *conn)
    .await
    .context("failed to move the links under a deleted link")?;
    Ok(children)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write<'a>(old: Option<(&'a str, &'a Value)>, new: (&'a str, &'a Value)) -> LinkWrite<'a> {
        LinkWrite {
            id: Uuid::nil(),
            old,
            new,
        }
    }

    #[test]
    fn a_write_is_checked_when_it_moves_a_link_or_makes_one() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let under_a = json!({ "parent": a, "weight": 1 });
        let under_a_heavier = json!({ "parent": a.to_string(), "weight": 2 });
        let under_a_simple = json!({ "parent": a.simple().to_string() });
        let under_b = json!({ "parent": b });
        let top = json!({ "weight": 1 });
        assert!(needs_check(&write(None, ("main", &top))));
        assert!(!needs_check(&write(
            Some(("main", &under_a)),
            ("main", &under_a_heavier)
        )));
        assert!(needs_check(&write(
            Some(("main", &under_a)),
            ("main", &under_b)
        )));
        assert!(needs_check(&write(
            Some(("main", &under_a)),
            ("main", &top)
        )));
        assert!(needs_check(&write(Some(("main", &top)), ("side", &top))));
        // The same link written another way is checked, and refused.
        assert!(needs_check(&write(
            Some(("main", &under_a)),
            ("main", &under_a_simple)
        )));
    }

    #[test]
    fn a_parent_is_a_link_id_written_one_way() {
        let a = Uuid::now_v7();
        assert_eq!(parent_in(&json!({ "parent": a })), Ok(Some(a)));
        for none in [
            json!({}),
            json!({ "parent": null }),
            json!({ "parent": "" }),
        ] {
            assert_eq!(parent_in(&none), Ok(None), "{none}");
        }
        for other in [
            json!({ "parent": a.simple().to_string() }),
            json!({ "parent": a.to_string().to_uppercase() }),
            json!({ "parent": a.braced().to_string() }),
            json!({ "parent": format!(" {a}") }),
            json!({ "parent": { "target_id": a } }),
            json!({ "parent": [a] }),
            json!({ "parent": 7 }),
        ] {
            assert_eq!(parent_in(&other), Err(NoParentId), "{other}");
        }
    }
}
