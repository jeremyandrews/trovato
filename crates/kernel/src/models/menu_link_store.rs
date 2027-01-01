//! How a [`MenuLink`] is stored (BG15 part 20): an item of kind `menu_link`
//! ([`crate::content::menu_link_kind`]) under the link's id.
//!
//! The link's text is the item's title, a hidden link is an item that is not
//! published, and its place is in the item's fields: `link`, `parent` and
//! `weight`. Three keys the type does not declare, which no form shows and no
//! write of the item changes (`keep_own_keys`), hold the rest:
//!
//! - `WRITTEN`: how a link to a page was written, `/about` or `/item/{id}`.
//!   The link leads where that address leads, whichever page has it, and is drawn
//!   so. Only when it leads nowhere does the link follow the page it led to last,
//!   and is drawn by that page's address. A link to a page without it is drawn by
//!   the page's address.
//! - `UNDER`: the link of another menu it is under, from before links were
//!   items. Such a link is drawn at the top of its own menu, and goes when that
//!   one is hidden or closed to the viewer.
//! - `OWNER`: the plugin that owns it, when that is not the core.
//!
//! `links!` gives every reader the rows the `menu_link` table had, with the
//! same names. It names no site: every statement keeps its own filter on
//! `tenant_id`. `20270102120505_incompatible_menu_links_into_items.sql` made the
//! items of the links there were; `menu_move_test` holds the two together.
//!
//! `menu_link_page(site, fields)` is the page a link leads to. The page its
//! fields name follows it: a trigger on `url_alias` points the links again in the
//! transaction that changes a Live address (`menu_links_lead`). A link that is saved
//! while its address changes hands may name the page that had it until the address
//! or the link is written again, so nothing that must be right asks the fields: a
//! menu is drawn by the address, and a delete of a page asks the function
//! (`leading_to`).
//!
//! Every write locks the menus it touches first ([`crate::content::menu_tree`]).
//! So does every write of an address and of a page that changes links with it,
//! before the address and the page (`hold_menus_of_links_to`).

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::item::RevisionChanged;
use super::menu_link::{MenuLink, ParentProblem};
use super::stage::LIVE_STAGE_ID;
use crate::content::item_write::{self, ItemRow, WriteStage};
use crate::content::menu_link_kind::{LINK, MENU_LINK_TYPE, PARENT, WEIGHT};
use crate::content::menu_tree;

/// The key holding how a link to a page was written.
pub(crate) const WRITTEN: &str = "_path";
/// The key holding the link of another menu this one is under.
pub(crate) const UNDER: &str = "_under";
/// The key holding the plugin that owns the link.
pub(crate) const OWNER: &str = "_plugin";
/// The keys only this module writes.
pub(crate) const OWN_KEYS: [&str; 3] = [WRITTEN, UNDER, OWNER];

/// The longest path and plugin name a link has.
const PATH_MAX: usize = 512;
const PLUGIN_MAX: usize = 64;

/// The menu links as rows of the columns the `menu_link` table had, to select
/// from: `path` is the address a link is drawn with, `written_path` the one it
/// was written with, `target_id` the item it leads to, and `fields` the item's.
macro_rules! links {
    () => {
        "(SELECT l.id, l.menu_name, \
           CASE WHEN l.target_id IS NULL THEN COALESCE(l.uri, l.own_path, '') \
                WHEN l.own_path = '/item/' || l.target_id \
                  OR EXISTS (SELECT 1 FROM url_alias a \
                             WHERE a.tenant_id = l.tenant_id AND a.alias = l.own_path \
                               AND a.stage_id = '0193a5a0-0000-7000-8000-000000000001') THEN l.own_path \
                ELSE COALESCE((SELECT a.alias FROM url_alias a \
                               WHERE a.source = '/item/' || l.target_id \
                                 AND a.tenant_id = l.tenant_id \
                                 AND a.stage_id = '0193a5a0-0000-7000-8000-000000000001' \
                               ORDER BY (a.language = (SELECT g.id FROM language g WHERE g.is_default)) DESC, \
                                        a.created DESC, a.id DESC LIMIT 1), \
                              '/item/' || l.target_id) END AS path, \
           l.title, l.parent_id, l.weight, l.hidden, l.plugin, l.stage_id, l.created, l.changed, \
           l.tenant_id, COALESCE(l.own_path, l.uri, '/item/' || l.target_id, '') AS written_path, \
           l.target_id, l.fields \
         FROM (SELECT i.id, i.menu_name, i.title, i.stage_id, i.created, i.changed, i.tenant_id, \
                 i.fields, i.status <> 1 AS hidden, i.fields->>'_path' AS own_path, \
                 i.fields->'link'->>'uri' AS uri, \
                 COALESCE(i.fields->>'_plugin', 'core') AS plugin, \
                 CASE WHEN i.fields->'link'->>'target_item' ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' \
                      THEN (i.fields->'link'->>'target_item')::uuid END AS target_id, \
                 CASE WHEN COALESCE(i.fields->>'parent', i.fields->>'_under') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' \
                      THEN COALESCE(i.fields->>'parent', i.fields->>'_under')::uuid END AS parent_id, \
                 COALESCE(LEAST(GREATEST(trunc(trovato_field_numeric(COALESCE(i.fields->'weight'->'value', i.fields->'weight'))), \
                                         -2147483648), 2147483647), 0)::int AS weight \
               FROM item i WHERE i.kind = 7) l)"
    };
}
pub(crate) use links;

/// The column `follows_page` of a row of `links!`: whether the link follows the item
/// it leads to, written with no address. Apart, for the statements that ask: those of a
/// visitor's page do not.
macro_rules! follows_page {
    () => {
        "(target_id IS NOT NULL AND fields->>'_path' IS NULL) AS follows_page"
    };
}
pub(crate) use follows_page;

/// `links!`, for a statement of a test or a tool of the workspace.
pub const LINK_ROWS: &str = links!();

/// The links of the site `$4` that may be drawn with the path `$1`, which leads to
/// the item `$2`: written so, or to that item, by the indexes of both.
macro_rules! leading_to {
    () => {
        "(SELECT i.id FROM item i \
           WHERE i.kind = 7 AND i.tenant_id = $4 \
           AND md5(COALESCE(i.fields->>'_path', i.fields->'link'->>'uri')) = md5($1) \
          UNION SELECT r.source_id FROM item_reference r \
           WHERE r.target_id = $2 AND r.field = 'link' AND r.tenant_id = $4)"
    };
}

/// A link of the menu, on its stage, has the path already.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a link with this path is already in this menu")]
pub struct PathTaken;

/// The id is an item's that is no menu link, or a link's of another site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("menu link '{0}' is stored on another site or the network")]
pub(crate) struct HeldElsewhere(pub(crate) Uuid);

/// A link as it is stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct StoredLink {
    #[sqlx(flatten)]
    pub(crate) link: MenuLink,
    pub(crate) tenant_id: Uuid,
    fields: Value,
}

impl StoredLink {
    /// The page it leads to.
    pub(crate) fn target(&self) -> Option<Uuid> {
        target_in(&self.fields)
    }
}

/// Where a link leads: what its `link` field and its [`WRITTEN`] key hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeadsTo {
    /// The item it leads to.
    pub(crate) target: Option<Uuid>,
    /// The path it was written with. A link with neither leads nowhere.
    pub(crate) written: Option<String>,
}

/// Where a person asks a link to lead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leads {
    /// To this address, and to whatever page has it.
    Written(String),
    /// To this page, at whatever address it has.
    Page(Uuid),
}

impl Leads {
    /// The value of the link's field that says so, until the link is stored.
    pub fn value(&self) -> Value {
        match self {
            Self::Written(address) => json!({ "uri": address }),
            Self::Page(id) => json!({ "target_item": id }),
        }
    }
}

/// What a person's save of a link asks for that the item's fields cannot say.
#[derive(Debug, Clone, Default)]
pub struct LinkWrite {
    /// Where the link is to lead. `None` leads it where its fields say.
    pub leads: Option<Leads>,
    /// Whether an address the link has already is stored all the same.
    pub as_written: bool,
    /// Whether the save says what the link is under: no link of another menu
    /// then, whatever it was under.
    pub placed: bool,
    /// Whether a new link's menu is given its record when it has none.
    pub make_menu: bool,
}

impl LinkWrite {
    /// Put what this asks for in the `fields` that are about to be stored: of a new
    /// link, or of the link `id`, which holds `before` now. The caller holds the
    /// link's menu, and its row. Says whether the link leads elsewhere than it did,
    /// so that its path has to be free ([`refuse_drawn_path`]).
    pub(crate) async fn settle(
        &self,
        conn: &mut PgConnection,
        before: Option<(Uuid, &Value)>,
        fields: &mut Value,
    ) -> Result<bool> {
        if self.placed {
            set_or_remove(fields, UNDER, None);
        }
        let leads = match &self.leads {
            None => return Ok(false),
            Some(Leads::Page(id)) => LeadsTo {
                target: Some(*id),
                written: None,
            },
            Some(Leads::Written(address)) => {
                if let Some((id, stored)) = before.filter(|_| !self.as_written)
                    && (stored.get(WRITTEN).and_then(Value::as_str) == Some(address)
                        || drawn(&mut *conn, id)
                            .await?
                            .is_some_and(|l| l.link.path == *address))
                {
                    // An address as it is drawn now, or as it was written, leaves where
                    // the link leads as it is.
                    for key in [LINK, WRITTEN] {
                        set_or_remove(fields, key, stored.get(key).cloned());
                    }
                    return Ok(false);
                }
                leads_to(conn, crate::tenant_scope::write_tenant(), address).await?
            }
        };
        leads.put(fields);
        Ok(before.is_none_or(|(_, stored)| {
            [LINK, WRITTEN]
                .iter()
                .any(|key| stored.get(key) != fields.get(key))
        }))
    }
}

/// The link `id` of the request's site as it is drawn.
async fn drawn(conn: &mut PgConnection, id: Uuid) -> Result<Option<StoredLink>> {
    sqlx::query_as(concat!(
        "SELECT * FROM ",
        links!(),
        " menu_link WHERE id = $1 AND ($2::uuid IS NULL OR tenant_id = $2)"
    ))
    .bind(id)
    .bind(crate::tenant_scope::tenant())
    .fetch_optional(conn)
    .await
    .context("failed to read a menu link")
}

/// Refuse the link `id`, just stored, when another of its menu, on its stage, is
/// drawn with its path: one that `checks` lets have the same does not count.
///
/// # Errors
///
/// [`PathTaken`], or a statement's failure.
pub(crate) async fn refuse_drawn_path(
    conn: &mut PgConnection,
    id: Uuid,
    checks: Checks<'_>,
) -> Result<()> {
    if let Some(stored) = drawn(&mut *conn, id).await?
        && path_is_taken(
            conn,
            stored.tenant_id,
            &stored.link,
            target_in(&stored.fields),
            checks,
        )
        .await?
    {
        return Err(PathTaken.into());
    }
    Ok(())
}

/// `fields` without the keys only this module writes, which no plugin and no
/// person is shown.
pub(crate) fn without_own_keys(fields: &Value) -> std::borrow::Cow<'_, Value> {
    if OWN_KEYS.iter().all(|key| fields.get(key).is_none()) {
        return std::borrow::Cow::Borrowed(fields);
    }
    let mut shown = fields.clone();
    for key in OWN_KEYS {
        set_or_remove(&mut shown, key, None);
    }
    std::borrow::Cow::Owned(shown)
}

/// How much of a write is checked with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Checks<'a> {
    /// Everything a person's write must keep.
    All,
    /// None: what a publish deleted is put back as it was.
    Restoring,
    /// A path that a link outside the `set` has: the tree of a whole set of links is
    /// judged when all of them are stored ([`settle_menus`]), and their references are
    /// written then ([`write_references`]). Two of the set may be drawn with one path
    /// ([`drawn_alike`]), as two links to one page can come to be.
    OfASet {
        set: &'a HashSet<Uuid>,
        /// The menu of the link's parent, on the link's site, when the caller has
        /// read it.
        parent_menu: Option<&'a str>,
    },
}

impl Checks<'_> {
    /// Whether the link is one of a set, whose references and tree come after it.
    fn of_a_set(self) -> bool {
        matches!(self, Self::OfASet { .. })
    }

    /// Whether a link `id` may have the path of one that is stored.
    fn may_share(self, id: Uuid) -> bool {
        matches!(self, Self::OfASet { set, .. } if set.contains(&id))
    }

    fn parent_menu(&self) -> Option<&str> {
        match self {
            Self::OfASet { parent_menu, .. } => *parent_menu,
            _ => None,
        }
    }
}

/// A write of a link of `tenant`, run in that site's scope whatever the
/// caller's is.
async fn on_site<F: Future>(tenant: Uuid, write: F) -> F::Output {
    let site = crate::tenant_scope::Scope {
        tenant,
        network_host: crate::tenant_scope::current().is_some_and(|s| s.network_host),
    };
    // Boxed: the caller's future is deep already.
    crate::tenant_scope::scope(site, Box::pin(write)).await
}

/// Give each of the menus `names` of `tenant` its record when it has none, and
/// lock them until the transaction ends, in name order: the first statements of
/// every writer of links.
pub(crate) async fn hold_menus(
    conn: &mut PgConnection,
    tenant: Uuid,
    names: &[&str],
) -> Result<()> {
    let names: BTreeSet<&str> = names.iter().copied().collect();
    let names: Vec<&str> = names.into_iter().collect();
    if names.is_empty() {
        return Ok(());
    }
    sqlx::query("SELECT keep_menu($1, n.name) FROM unnest($2::text[]) WITH ORDINALITY AS n(name, at) ORDER BY n.at")
        .bind(tenant)
        .bind(&names)
        .execute(&mut *conn)
        .await
        .context("failed to give a link's menu its record")?;
    on_site(tenant, menu_tree::lock_menus(conn, &names)).await
}

/// The link `id`, of `tenant` or of any site, held until the transaction ends:
/// its menu, with `beside` (menus the write needs too), then its row.
pub(crate) async fn lock(
    conn: &mut PgConnection,
    id: Uuid,
    tenant: Option<Uuid>,
    beside: &[&str],
) -> Result<Option<StoredLink>> {
    loop {
        let found: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT tenant_id, menu_name FROM item \
             WHERE id = $1 AND kind = 7 AND ($2::uuid IS NULL OR tenant_id = $2)",
        )
        .bind(id)
        .bind(tenant)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to look up a menu link")?;
        let Some((site, menu)) = found else {
            return Ok(None);
        };
        let mut menus = beside.to_vec();
        menus.push(&menu);
        hold_menus(&mut *conn, site, &menus).await?;
        let stored: Option<StoredLink> = sqlx::query_as(concat!(
            "SELECT *, ",
            follows_page!(),
            " FROM ",
            links!(),
            " menu_link WHERE id = $1 AND tenant_id = $2 FOR UPDATE"
        ))
        .bind(id)
        .bind(site)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to hold a menu link")?;
        match stored {
            // It went to another menu before this one was held.
            Some(stored) if stored.link.menu_name != menu => {}
            stored => return Ok(stored),
        }
    }
}

/// A link as a form showed it to who saves it.
#[derive(Debug, Clone)]
pub(crate) struct SeenLink {
    pub(crate) id: Uuid,
    pub(crate) menu_name: String,
    pub(crate) revision: Option<Uuid>,
}

impl SeenLink {
    /// Hold the link as [`lock`] does and refuse when it is no more what was seen. A move
    /// to another menu is no revision, so the menu counts too. A caller that holds more
    /// menus has them before.
    ///
    /// # Errors
    ///
    /// [`RevisionChanged`], or a statement's failure.
    pub(crate) async fn hold(
        &self,
        conn: &mut PgConnection,
        tenant: Option<Uuid>,
        beside: &[&str],
    ) -> Result<()> {
        let stored = lock(&mut *conn, self.id, tenant, beside).await?;
        let stored = stored.ok_or(RevisionChanged)?;
        // The row is held, so this is its last word.
        let revision: Option<Uuid> = sqlx::query_scalar(
            "SELECT current_revision_id FROM item WHERE id = $1 AND tenant_id = $2",
        )
        .bind(self.id)
        .bind(stored.tenant_id)
        .fetch_one(conn)
        .await
        .context("failed to read the revision of a menu link")?;
        if stored.link.menu_name != self.menu_name || revision != self.revision {
            return Err(RevisionChanged.into());
        }
        Ok(())
    }
}

/// The items of `tenant` that `paths` lead to, by path: what
/// `menu_link_target` answers, in one statement.
pub(crate) async fn targets_of(
    conn: &mut PgConnection,
    tenant: Uuid,
    paths: &[&str],
) -> Result<HashMap<String, Uuid>> {
    let found: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT f.path, f.target FROM (SELECT DISTINCT p.path, menu_link_target($1, p.path) AS target \
         FROM unnest($2::text[]) AS p(path)) f WHERE f.target IS NOT NULL",
    )
    .bind(tenant)
    .bind(paths)
    .fetch_all(conn)
    .await
    .context("failed to read which pages the links lead to")?;
    Ok(found.into_iter().collect())
}

/// Where a link written `path` leads.
async fn leads_to(conn: &mut PgConnection, tenant: Uuid, path: &str) -> Result<LeadsTo> {
    Ok(LeadsTo {
        target: targets_of(conn, tenant, &[path]).await?.remove(path),
        written: Some(path.to_string()),
    })
}

/// Where a link written `written` leads that led to `target` last.
async fn page_of(
    conn: &mut PgConnection,
    tenant: Uuid,
    target: Option<Uuid>,
    written: String,
) -> Result<LeadsTo> {
    let mut leads = LeadsTo {
        target,
        written: Some(written),
    };
    let mut fields = json!({});
    leads.put(&mut fields);
    leads.target = sqlx::query_scalar("SELECT menu_link_page($1, $2)")
        .bind(tenant)
        .bind(&fields)
        .fetch_one(conn)
        .await
        .context("failed to read which page a link leads to")?;
    Ok(leads)
}

/// Lead the menu link with these `fields`, of an earlier version, where its written
/// address leads now.
pub(crate) async fn lead_as_written(
    conn: &mut PgConnection,
    tenant: Uuid,
    fields: &mut Value,
) -> Result<()> {
    if let Some(written) = fields.get(WRITTEN).and_then(Value::as_str) {
        let leads = page_of(conn, tenant, target_in(fields), written.to_string()).await?;
        leads.put(fields);
    }
    Ok(())
}

impl LeadsTo {
    /// Whether it is the page itself, at whatever address that has.
    fn follows(&self) -> bool {
        self.target.is_some() && self.written.is_none()
    }

    /// Put it in `fields`.
    fn put(&self, fields: &mut Value) {
        let (link, written) = match (self.target, &self.written) {
            (Some(target), written) => (json!({ "target_item": target }), written.as_deref()),
            (None, written) => (
                json!({ "uri": written.as_deref().unwrap_or_default() }),
                None,
            ),
        };
        fields[LINK] = link;
        set_or_remove(fields, WRITTEN, written.map(|w| json!(w)));
    }
}

fn set_or_remove(fields: &mut Value, key: &str, value: Option<Value>) {
    match (value, fields.as_object_mut()) {
        (Some(value), Some(fields)) => drop(fields.insert(key.to_string(), value)),
        (None, Some(fields)) => drop(fields.remove(key)),
        (_, None) => {}
    }
}

/// Put `parent`, which is in the menu `of` when that is known, in the `fields` of a
/// link of `menu`: a link of the same menu in [`PARENT`], one of another menu of its
/// site in [`UNDER`].
async fn put_parent(
    conn: &mut PgConnection,
    fields: &mut Value,
    link: (Uuid, Uuid, &str),
    parent: Option<Uuid>,
    of: Option<&str>,
) -> Result<()> {
    let (id, tenant, menu) = link;
    let mut keys = (None, None);
    if let Some(parent) = parent {
        let of: Option<String> = match of {
            Some(of) => Some(of.to_string()),
            None => sqlx::query_scalar(
                "SELECT menu_name FROM item WHERE id = $1 AND kind = 7 AND tenant_id = $2",
            )
            .bind(parent)
            .bind(tenant)
            .fetch_optional(conn)
            .await
            .context("failed to look up a link's parent")?,
        };
        match of {
            Some(of) if of == menu => keys.0 = Some(json!(parent)),
            Some(_) => keys.1 = Some(json!(parent)),
            None => bail!("menu link {id}: its parent {parent} is no menu link of its site"),
        }
    }
    set_or_remove(fields, PARENT, keys.0);
    set_or_remove(fields, UNDER, keys.1);
    Ok(())
}

/// Whether another link of the menu of `link`, on its stage, is drawn with its path,
/// which leads to `target`: one that `checks` lets have the same does not count.
async fn path_is_taken(
    conn: &mut PgConnection,
    tenant: Uuid,
    link: &MenuLink,
    target: Option<Uuid>,
    checks: Checks<'_>,
) -> Result<bool> {
    let having: Vec<Uuid> = sqlx::query_scalar(concat!(
        "SELECT m.id FROM ",
        links!(),
        " m WHERE m.id IN ",
        leading_to!(),
        " AND m.id <> $3 AND m.tenant_id = $4 AND m.menu_name = $5 AND m.stage_id = $6 \
         AND m.path = $1"
    ))
    .bind(&link.path)
    .bind(target)
    .bind(link.id)
    .bind(tenant)
    .bind(&link.menu_name)
    .bind(link.stage_id)
    .fetch_all(conn)
    .await
    .context("failed to look for a link with this path")?;
    Ok(having.into_iter().any(|id| !checks.may_share(id)))
}

/// Say which of the menus `names` of `tenant` have links on one stage that are drawn
/// with one path, one of the `stored` among them.
pub(crate) async fn drawn_alike(
    conn: &mut PgConnection,
    tenant: Uuid,
    names: &[&str],
    stored: &[Uuid],
) -> Result<Vec<String>> {
    let alike: Vec<(String, String, Vec<Uuid>)> = sqlx::query_as(concat!(
        "SELECT menu_name, path, array_agg(id ORDER BY weight, id) FROM ",
        links!(),
        " l WHERE tenant_id = $1 AND menu_name = ANY($2) \
         GROUP BY menu_name, stage_id, path HAVING count(*) > 1 AND bool_or(id = ANY($3)) \
         ORDER BY menu_name, path"
    ))
    .bind(tenant)
    .bind(names)
    .bind(stored)
    .fetch_all(conn)
    .await
    .context("failed to look for links with one path")?;
    Ok(alike
        .into_iter()
        .map(|(menu, path, ids)| {
            let ids: Vec<String> = ids.iter().map(Uuid::to_string).collect();
            format!(
                "menu '{menu}': the links {} are all drawn with the path {path}; all are kept",
                ids.join(", ")
            )
        })
        .collect())
}

/// How many links a set stores before the planner is told of them.
pub(crate) const MANY: usize = 1_000;

/// Tell the planner of the `stored` links of a set, when they are many, for the
/// statements that follow: it plans for the few there were before otherwise.
///
/// Only a hint, so it never waits: `SKIP_LOCKED` leaves the statistics as they
/// are while another session holds the table's `ANALYZE` lock. The caller's
/// transaction is open, and a `DROP INDEX CONCURRENTLY` or `CREATE INDEX
/// CONCURRENTLY` of `item` holding that lock waits for it to end: waiting here
/// would be a deadlock.
pub(crate) async fn told_of(conn: &mut PgConnection, stored: usize) -> Result<()> {
    if stored >= MANY {
        sqlx::query("ANALYZE (SKIP_LOCKED) item")
            .execute(conn)
            .await
            .context("failed to count the links stored")?;
    }
    Ok(())
}

/// Refuse the links `ids`, gone to another stage, when one of them is written with
/// the path of another link of its menu there. Two written apart may come to be
/// drawn alike, when their page changes its address: that keeps no page from being
/// published.
pub(crate) async fn refuse_taken_paths(conn: &mut PgConnection, ids: &[Uuid]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let taken: bool = sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM ",
        links!(),
        " g JOIN item t ON t.kind = 7 AND t.tenant_id = g.tenant_id \
              AND t.menu_name = g.menu_name AND t.stage_id = g.stage_id AND t.id <> g.id \
              AND md5(COALESCE(t.fields->>'_path', t.fields->'link'->>'uri')) = md5(g.written_path) \
         WHERE g.id = ANY($1))"
    ))
    .bind(ids)
    .fetch_one(conn)
    .await
    .context("failed to look for links with these paths")?;
    if taken {
        return Err(PathTaken.into());
    }
    Ok(())
}

/// Refuse a link that is under itself, by links of any menu: `parent` leads up
/// to `id`. What is in one menu is refused by [`menu_tree`] too.
async fn refuse_loop(conn: &mut PgConnection, id: Uuid, parent: Uuid, tenant: Uuid) -> Result<()> {
    let looped: bool = sqlx::query_scalar(
        "WITH RECURSIVE above(id) AS ( \
             SELECT $2::uuid \
             UNION SELECT menu_link_above(i.fields) FROM above a \
             JOIN item i ON i.id = a.id AND i.kind = 7 AND i.tenant_id = $3 \
             WHERE a.id <> $1 AND menu_link_above(i.fields) IS NOT NULL) \
         SELECT EXISTS (SELECT 1 FROM above WHERE id = $1)",
    )
    .bind(id)
    .bind(parent)
    .bind(tenant)
    .fetch_one(conn)
    .await
    .context("failed to read the links above")?;
    if looped {
        return Err(ParentProblem::Loop.into());
    }
    Ok(())
}

/// Refuse what the table's columns could not hold.
fn refuse_too_long(link: &MenuLink) -> Result<()> {
    if link.path.chars().count() > PATH_MAX {
        bail!(
            "menu link {}: its path is longer than {PATH_MAX} characters",
            link.id
        );
    }
    if link.plugin.chars().count() > PLUGIN_MAX {
        bail!(
            "menu link {}: its plugin is longer than {PLUGIN_MAX} characters",
            link.id
        );
    }
    Ok(())
}

/// Store the new link `link` of `tenant`, whose menu the caller holds
/// ([`hold_menus`]). It leads where its path does, or, when `leads` says so, where
/// it did. The path of one of a set that follows its page is judged by the caller, once
/// it is drawn ([`refuse_drawn_path`]).
///
/// # Errors
///
/// [`PathTaken`], [`HeldElsewhere`], a refusal of [`menu_tree`], or a statement's
/// failure.
pub(crate) async fn insert(
    conn: &mut PgConnection,
    tenant: Uuid,
    link: &MenuLink,
    leads: Option<LeadsTo>,
    checks: Checks<'_>,
) -> Result<()> {
    refuse_too_long(link)?;
    let held: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE id = $1)")
        .bind(link.id)
        .fetch_one(&mut *conn)
        .await
        .context("failed to look for the link's id")?;
    if held {
        return Err(HeldElsewhere(link.id).into());
    }
    let leads = match leads {
        // Its address may lead to another page by now.
        Some(LeadsTo {
            target,
            written: Some(written),
        }) => page_of(&mut *conn, tenant, target, written).await?,
        Some(leads) => leads,
        None => leads_to(&mut *conn, tenant, &link.path).await?,
    };
    if checks != Checks::Restoring
        && !(checks.of_a_set() && leads.follows())
        && path_is_taken(&mut *conn, tenant, link, leads.target, checks).await?
    {
        return Err(PathTaken.into());
    }
    let mut fields = json!({ WEIGHT: link.weight });
    leads.put(&mut fields);
    put_parent(
        &mut *conn,
        &mut fields,
        (link.id, tenant, &link.menu_name),
        link.parent_id,
        checks.parent_menu(),
    )
    .await?;
    put_owner(&mut fields, &link.plugin);
    sqlx::query(
        "WITH made AS ( \
             INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                               stage_id, language, item_group_id, tenant_id, menu_name, \
                               current_revision_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, \
                     COALESCE((SELECT id FROM language WHERE is_default), 'en'), $1, $10, $11, \
                     $12) \
             RETURNING *) \
         INSERT INTO item_revision \
             (id, item_id, author_id, title, status, fields, created, log, tenant_id, \
              retention_days) \
         SELECT current_revision_id, id, author_id, title, status, fields, changed, \
                'Initial revision', tenant_id, retention_days FROM made",
    )
    .bind(link.id)
    .bind(MENU_LINK_TYPE)
    .bind(&link.title)
    .bind(Uuid::nil())
    .bind(i16::from(!link.hidden))
    .bind(link.created)
    .bind(link.changed)
    .bind(&fields)
    .bind(link.stage_id)
    .bind(tenant)
    .bind(&link.menu_name)
    .bind(Uuid::now_v7())
    .execute(&mut *conn)
    .await
    .context("failed to store a menu link")?;
    if !checks.of_a_set() {
        let menu = (checks == Checks::All).then_some(link.menu_name.as_str());
        on_site(
            tenant,
            item_write::apply_row_effects(
                conn,
                None,
                Some(ItemRow {
                    id: link.id,
                    item_type: MENU_LINK_TYPE,
                    fields: &fields,
                    menu,
                }),
                WriteStage::Row,
            ),
        )
        .await?;
    }
    Ok(())
}

/// Put the plugin that owns a link in its `fields`.
fn put_owner(fields: &mut Value, plugin: &str) {
    let owner = (plugin != crate::plugin::names::CORE).then(|| json!(plugin));
    set_or_remove(fields, OWNER, owner);
}

/// Store `link` over `before`, a link held by [`lock`], with the menu it goes to
/// held too. It gets a revision when its text, its place or what it leads to
/// changes. The links under one that goes to another menu stay under it. It leads where
/// its path does, or where `leads` says ([`insert`]). Answers whether anything was
/// written.
///
/// # Errors
///
/// As [`insert`].
pub(crate) async fn store(
    conn: &mut PgConnection,
    before: &StoredLink,
    link: &MenuLink,
    leads: Option<LeadsTo>,
    checks: Checks<'_>,
) -> Result<bool> {
    let was = &before.link;
    let tenant = before.tenant_id;
    let moved = was.menu_name != link.menu_name;
    let mut fields = before.fields.clone();
    if !fields.is_object() {
        fields = json!({});
    }
    let placed =
        (&link.path, &link.menu_name, link.stage_id) != (&was.path, &was.menu_name, was.stage_id);
    let follows = leads.as_ref().is_some_and(LeadsTo::follows);
    let target = if let Some(leads) = leads {
        leads.put(&mut fields);
        leads.target
    } else if link.path == was.path {
        // An address as it is drawn now leaves where the link leads as it is.
        target_in(&fields)
    } else {
        refuse_too_long(link)?;
        let leads = leads_to(&mut *conn, tenant, &link.path).await?;
        leads.put(&mut fields);
        leads.target
    };
    if placed && !follows && path_is_taken(&mut *conn, tenant, link, target, checks).await? {
        return Err(PathTaken.into());
    }
    if link.weight != was.weight {
        fields[WEIGHT] = json!(link.weight);
    }
    if link.plugin != was.plugin {
        put_owner(&mut fields, &link.plugin);
    }
    let hung = link.parent_id != was.parent_id;
    if hung || (moved && link.parent_id.is_some()) {
        put_parent(
            &mut *conn,
            &mut fields,
            (link.id, tenant, &link.menu_name),
            link.parent_id,
            checks.parent_menu(),
        )
        .await?;
    }
    let revised = fields != before.fields || (&link.title, link.hidden) != (&was.title, was.hidden);
    if !revised && !moved && (link.stage_id, link.changed) == (was.stage_id, was.changed) {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE item SET title = $3, fields = $4, menu_name = $5, stage_id = $6, changed = $7, \
                status = CASE WHEN (status <> 1) = $8 THEN status WHEN $8 THEN 0 ELSE 1 END \
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(link.id)
    .bind(tenant)
    .bind(&link.title)
    .bind(&fields)
    .bind(&link.menu_name)
    .bind(link.stage_id)
    .bind(link.changed)
    .bind(link.hidden)
    .execute(&mut *conn)
    .await
    .context("failed to change a menu link")?;
    if revised {
        revise(&mut *conn, link.id).await?;
    }
    if link.stage_id != was.stage_id {
        crate::content::references::move_rows(&mut *conn, &[link.id], was.stage_id, link.stage_id)
            .await?;
        crate::stage::hosted::move_with(&mut *conn, &[link.id], was.stage_id, link.stage_id)
            .await?;
    }
    if checks == Checks::All
        && hung
        && let Some(parent) = link.parent_id
    {
        refuse_loop(&mut *conn, link.id, parent, tenant).await?;
    }
    if !checks.of_a_set() {
        let judged = checks == Checks::All;
        on_site(
            tenant,
            item_write::apply_row_effects(
                &mut *conn,
                Some(ItemRow {
                    id: link.id,
                    item_type: MENU_LINK_TYPE,
                    fields: &before.fields,
                    menu: judged.then_some(was.menu_name.as_str()),
                }),
                Some(ItemRow {
                    id: link.id,
                    item_type: MENU_LINK_TYPE,
                    fields: &fields,
                    menu: judged.then_some(link.menu_name.as_str()),
                }),
                WriteStage::Row,
            ),
        )
        .await?;
    }
    if moved {
        keep_under(&mut *conn, tenant, &[link.id]).await?;
    }
    Ok(true)
}

/// The item the `link` of `fields` names.
pub(crate) fn target_in(fields: &Value) -> Option<Uuid> {
    crate::content::field_value::link_target(fields.get(LINK)?)
}

/// Give the item `id` a revision of what it is now.
async fn revise(conn: &mut PgConnection, id: Uuid) -> Result<()> {
    sqlx::query(
        "WITH made AS (INSERT INTO item_revision \
             (id, item_id, author_id, title, status, fields, created, tenant_id, retention_days) \
             SELECT $2, i.id, i.author_id, i.title, i.status, i.fields, i.changed, \
                    i.tenant_id, i.retention_days \
             FROM item i WHERE i.id = $1 RETURNING id) \
         UPDATE item SET current_revision_id = made.id FROM made WHERE item.id = $1",
    )
    .bind(id)
    .bind(Uuid::now_v7())
    .execute(conn)
    .await
    .context("failed to store a revision of a menu link")?;
    Ok(())
}

/// Keep the links under `ids`, which have gone to another menu, under them: a
/// link names one of its own menu in [`PARENT`] and one of another in [`UNDER`].
async fn keep_under(conn: &mut PgConnection, tenant: Uuid, ids: &[Uuid]) -> Result<()> {
    let below: Vec<StoredLink> = sqlx::query_as(concat!(
        "SELECT * FROM ",
        links!(),
        " menu_link WHERE tenant_id = $1 AND parent_id = ANY($2) ORDER BY id FOR UPDATE"
    ))
    .bind(tenant)
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
    .context("failed to read the links under a link")?;
    for one in below {
        let mut fields = one.fields.clone();
        put_parent(
            &mut *conn,
            &mut fields,
            (one.link.id, tenant, &one.link.menu_name),
            one.link.parent_id,
            None,
        )
        .await?;
        if fields == one.fields {
            continue;
        }
        sqlx::query("UPDATE item SET fields = $3 WHERE id = $1 AND tenant_id = $2")
            .bind(one.link.id)
            .bind(tenant)
            .bind(&fields)
            .execute(&mut *conn)
            .await
            .context("failed to keep a link under another")?;
        revise(&mut *conn, one.link.id).await?;
        write_references(&mut *conn, &[one.link.id]).await?;
    }
    Ok(())
}

/// Write the references of the links `ids` by their `link` and `parent` fields,
/// as [`crate::content::references`] writes them one at a time: the items they
/// name, and the media item whose file an address is. One statement for links
/// whose address holds no file address; a link that may name a file
/// (`/files/...`, `local://...`) has it read by the one rule for addresses
/// ([`crate::file::address`]) and its row written by a second.
pub(crate) async fn write_references(conn: &mut PgConnection, ids: &[Uuid]) -> Result<()> {
    let addressed: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "WITH links AS MATERIALIZED ( \
             SELECT i.id, i.tenant_id, i.stage_id, i.fields->'link'->>'uri' AS uri, \
                    i.stage_id = $2 AND i.status = 1 AS published, \
                    CASE WHEN i.fields->'link'->>'target_item' ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' \
                         THEN (i.fields->'link'->>'target_item')::uuid END AS target, \
                    CASE WHEN i.fields->>'parent' ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' \
                         THEN (i.fields->>'parent')::uuid END AS parent \
             FROM item i WHERE i.id = ANY($1) AND i.kind = 7), \
         wanted AS ( \
             SELECT t.id AS target_id, l.id AS source_id, held.field, l.stage_id, l.published, \
                    l.tenant_id \
             FROM links l CROSS JOIN LATERAL \
                  (VALUES ('link', l.target), ('parent', l.parent)) AS held(field, target_id) \
             JOIN item t ON t.id = held.target_id AND t.tenant_id = l.tenant_id AND t.id <> l.id), \
         gone AS ( \
             DELETE FROM item_reference r USING links l \
             WHERE r.source_id = l.id AND r.stage_id = l.stage_id AND r.field IN ('link', 'parent') \
               AND NOT EXISTS (SELECT 1 FROM wanted w WHERE w.source_id = r.source_id \
                               AND w.field = r.field AND w.target_id = r.target_id)), \
         put AS ( \
             INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                         source_live_published, tenant_id) \
             SELECT target_id, source_id, field, stage_id, published, tenant_id FROM wanted \
             ON CONFLICT (target_id, source_id, field, stage_id) DO UPDATE \
                 SET source_live_published = EXCLUDED.source_live_published) \
         SELECT l.id, l.tenant_id, l.uri FROM links l \
         WHERE strpos(l.uri, $3) > 0 OR strpos(l.uri, $4) > 0 ORDER BY l.id",
    )
    .bind(ids)
    .bind(LIVE_STAGE_ID)
    .bind(crate::file::address::FILES_PATH)
    .bind(crate::file::address::KEY_SCHEME)
    .fetch_all(&mut *conn)
    .await
    .context("failed to write the links' references")?;
    if addressed.is_empty() {
        return Ok(());
    }
    let (mut links, mut files) = (Vec::new(), Vec::new());
    for (id, site, uri) in &addressed {
        let named = crate::file::address::Named::in_text(uri);
        for (file, _) in crate::file::address::resolve(&mut *conn, *site, &named)
            .await?
            .into_values()
        {
            links.push(*id);
            files.push(file);
        }
    }
    sqlx::query(
        "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                     source_live_published, tenant_id) \
         SELECT DISTINCT t.id, l.id, 'link', l.stage_id, l.stage_id = $3 AND l.status = 1, \
                l.tenant_id \
         FROM unnest($1::uuid[], $2::uuid[]) AS v(link, file) \
         JOIN item l ON l.id = v.link \
         JOIN file_managed f ON f.id = v.file AND f.tenant_id = l.tenant_id \
         JOIN item t ON t.id = f.media_id AND t.tenant_id = l.tenant_id AND t.id <> l.id \
         ON CONFLICT (target_id, source_id, field, stage_id) DO UPDATE \
             SET source_live_published = EXCLUDED.source_live_published",
    )
    .bind(&links)
    .bind(&files)
    .bind(LIVE_STAGE_ID)
    .execute(&mut *conn)
    .await
    .context("failed to write the links' file references")?;
    Ok(())
}

/// After a set of links is stored in the menus `names` of `tenant`, which the
/// caller holds: refuse the set when it leaves a loop, give each menu the levels
/// its links need, and say what a person is told of it.
///
/// # Errors
///
/// [`ParentProblem::Loop`], or a statement's failure.
pub(crate) async fn settle_menus(
    conn: &mut PgConnection,
    tenant: Uuid,
    names: &[&str],
) -> Result<Vec<String>> {
    let mut said = Vec::new();
    for name in names {
        let links: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, CASE WHEN fields ? 'parent' THEN menu_link_above(fields) END FROM item \
             WHERE tenant_id = $1 AND menu_name = $2 AND kind = 7",
        )
        .bind(tenant)
        .bind(name)
        .fetch_all(&mut *conn)
        .await
        .context("failed to read a menu's links")?;
        let deepest = depth_of(&links).ok_or(ParentProblem::Loop)?;
        let limit = i32::try_from(deepest)
            .unwrap_or(i32::MAX)
            .min(menu_tree::DEPTH_LIMIT);
        let raised = sqlx::query(
            "UPDATE menu SET max_depth = $3 WHERE tenant_id = $1 AND name = $2 AND max_depth < $3",
        )
        .bind(tenant)
        .bind(name)
        .bind(limit)
        .execute(&mut *conn)
        .await
        .context("failed to give a menu the levels its links need")?
        .rows_affected();
        if raised > 0 {
            said.push(format!(
                "menu '{name}': its links are {deepest} levels deep, so its max_depth is {limit} now"
            ));
        }
        if deepest > menu_tree::DEPTH_LIMIT.unsigned_abs() as usize {
            said.push(format!(
                "menu '{name}': its links are {deepest} levels deep, more than the {} a menu may \
                 have; all are kept, and those deeper than {} are not drawn",
                menu_tree::DEPTH_LIMIT,
                menu_tree::DEPTH_LIMIT + 1
            ));
        }
        if i64::try_from(links.len()).unwrap_or(i64::MAX) > menu_tree::MAX_LINKS {
            said.push(format!(
                "menu '{name}': it has {} links, more than the {} a menu may hold; all are kept, \
                 and no more can be added",
                links.len(),
                menu_tree::MAX_LINKS
            ));
        }
    }
    Ok(said)
}

/// Store the new `links` of the menu `name` of `tenant`, each after the one it is
/// under, together or not at all.
///
/// # Errors
///
/// As [`insert`] and [`settle_menus`].
pub(crate) async fn add_set(
    pool: &sqlx::PgPool,
    tenant: Uuid,
    name: &str,
    links: &[MenuLink],
) -> Result<()> {
    let mut tx = pool
        .begin()
        .await
        .context("failed to start storing links")?;
    hold_menus(&mut tx, tenant, &[name]).await?;
    let checks = Checks::OfASet {
        set: &HashSet::new(),
        parent_menu: None,
    };
    for link in links {
        insert(&mut tx, tenant, link, None, checks).await?;
    }
    told_of(&mut tx, links.len()).await?;
    let ids: Vec<Uuid> = links.iter().map(|link| link.id).collect();
    write_references(&mut tx, &ids).await?;
    settle_menus(&mut tx, tenant, &[name]).await?;
    tx.commit().await.context("failed to store links")
}

/// How many levels the `links` of a menu, each with its parent, have, or `None`
/// when some of them are in a loop. A parent that is not among them is none.
fn depth_of(links: &[(Uuid, Option<Uuid>)]) -> Option<usize> {
    let ids: std::collections::HashSet<Uuid> = links.iter().map(|(id, _)| *id).collect();
    let mut below: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    let mut level = Vec::new();
    for (id, parent) in links {
        match parent.filter(|p| ids.contains(p)) {
            Some(parent) => below.entry(parent).or_default().push(*id),
            None => level.push(*id),
        }
    }
    let (mut depth, mut reached) = (0, 0);
    while !level.is_empty() {
        depth += 1;
        reached += level.len();
        level = level
            .iter()
            .filter_map(|id| below.remove(id))
            .flatten()
            .collect();
    }
    (reached == links.len()).then_some(depth)
}

/// Delete the link `id`, of `tenant` or of any site: the links under it go to
/// the one it was under. Answers the site it was on, or `None` when there is none.
pub(crate) async fn delete(
    conn: &mut PgConnection,
    id: Uuid,
    tenant: Option<Uuid>,
) -> Result<Option<Uuid>> {
    let Some(stored) = lock(&mut *conn, id, tenant, &[]).await? else {
        return Ok(None);
    };
    let tenant = stored.tenant_id;
    on_site(
        tenant,
        menu_tree::move_children(&mut *conn, id, &stored.link.menu_name),
    )
    .await?;
    let gone = sqlx::query("DELETE FROM item WHERE id = $1 AND kind = 7 AND tenant_id = $2")
        .bind(id)
        .bind(tenant)
        .execute(conn)
        .await
        .context("failed to delete a menu link")?;
    Ok((gone.rows_affected() > 0).then_some(tenant))
}

/// A link that leads to a page, as `leading_to` finds it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct LinkTo {
    pub(crate) id: Uuid,
    /// The path it is drawn with.
    pub(crate) path: String,
    pub(crate) tenant_id: Uuid,
    /// The page it leads to (`menu_link_page`). `None` for one that only an
    /// address of a stage leads there.
    pub(crate) page: Option<Uuid>,
}

/// Which links `leading_to` looks among.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Among {
    /// Those of this site, else of every site that has one of the items.
    pub(crate) tenant: Option<Uuid>,
    /// Those on this stage, else on every one.
    pub(crate) stage: Option<Uuid>,
    /// Hold their rows until the transaction ends.
    pub(crate) lock: bool,
}

/// The links that lead to one of `items`, in the order of their menus: those that
/// go when the items do. `paths` are the items' own paths and the addresses they
/// have on any stage: a link written so goes too when its address leads nowhere on
/// Live. One whose address leads to another page stays, whatever it was written
/// for.
pub(crate) async fn leading_to(
    conn: &mut PgConnection,
    items: &[Uuid],
    paths: &[String],
    among: Among,
) -> Result<Vec<LinkTo>> {
    // By the references to the items, and by the addresses on their sites.
    const FIND: &str = concat!(
        "SELECT l.id, l.path, l.tenant_id, to_page.page FROM ",
        links!(),
        " l CROSS JOIN LATERAL (SELECT menu_link_page(l.tenant_id, l.fields) AS page) to_page \
         WHERE l.id IN (SELECT r.source_id FROM item_reference r \
                        WHERE r.target_id = ANY($1) AND r.field = 'link' \
                        UNION \
                        SELECT i.id FROM (SELECT DISTINCT tenant_id FROM item WHERE id = ANY($1)) site \
                        JOIN item i ON i.tenant_id = site.tenant_id AND i.kind = 7 \
                         AND md5(COALESCE(i.fields->>'_path', i.fields->'link'->>'uri')) \
                             = ANY(ARRAY(SELECT md5(p) FROM unnest($2::text[]) p))) \
         AND ($3::uuid IS NULL OR l.tenant_id = $3) AND ($4::uuid IS NULL OR l.stage_id = $4) \
         AND (to_page.page = ANY($1) \
              OR (to_page.page IS NULL AND l.written_path = ANY($2) \
                  AND NOT EXISTS (SELECT 1 FROM url_alias a \
                                  WHERE a.tenant_id = l.tenant_id AND a.alias = l.written_path \
                                    AND a.stage_id = '0193a5a0-0000-7000-8000-000000000001' \
                                    AND a.source <> ALL($2)))) \
         ORDER BY l.tenant_id, l.menu_name, l.id"
    );
    const HOLD: &str = " FOR UPDATE OF l";
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{FIND}{}",
        if among.lock { HOLD } else { "" }
    )))
    .bind(items)
    .bind(paths)
    .bind(among.tenant)
    .bind(among.stage)
    .fetch_all(conn)
    .await
    .context("failed to find the menu links to an item")
}

/// Lock the menus of the links that a write of `items` can change, before it locks
/// any of them: those that lead to one of them, those written with an address one
/// of them has or with one of `addresses`, which it is given, the links among
/// the `items`, and those of a site written with the address beside it in `written`.
/// A save of a link holds its menu when it takes a share of its page's
/// row, so a writer that held the page and then asked for the menu would end one
/// of the two. Says whether there was one.
///
/// # Errors
///
/// A statement's failure.
pub(crate) async fn hold_menus_of_links_to(
    conn: &mut PgConnection,
    items: &[Uuid],
    addresses: &[&str],
    written: &[(Uuid, &str)],
) -> Result<bool> {
    let (sites, paths): (Vec<Uuid>, Vec<&str>) = written.iter().copied().unzip();
    let mut held: BTreeSet<(Uuid, String)> = BTreeSet::new();
    loop {
        let menus: Vec<(Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "WITH written AS ( \
                 SELECT i.tenant_id, p.path FROM item i CROSS JOIN LATERAL ( \
                     SELECT unnest($2::text[] || ('/item/' || i.id)) AS path \
                     UNION SELECT a.alias FROM url_alias a \
                     WHERE a.item_id = i.id AND a.tenant_id = i.tenant_id) p \
                 WHERE i.id = ANY($1) \
                 UNION SELECT w.site, w.path FROM unnest($3::uuid[], $4::text[]) AS w (site, path)), \
             links AS ( \
                 SELECT source_id AS id FROM item_reference \
                 WHERE target_id = ANY($1) AND field = 'link' \
                 UNION SELECT id FROM item WHERE id = ANY($1) AND kind = 7 \
                 UNION SELECT l.id FROM written w JOIN item l \
                     ON l.kind = 7 AND l.tenant_id = w.tenant_id \
                    AND md5(COALESCE(l.fields->>'_path', l.fields->'link'->>'uri')) = md5(w.path)) \
             SELECT m.tenant_id, m.name::text FROM menu m \
             WHERE (m.tenant_id, m.name) IN (SELECT l.tenant_id, l.menu_name FROM item l \
                                             WHERE l.id IN (SELECT id FROM links) AND l.kind = 7) \
             ORDER BY m.tenant_id, m.name{}",
            menu_tree::menu_lock()
        )))
        .bind(items)
        .bind(addresses)
        .bind(&sites)
        .bind(&paths)
        .fetch_all(&mut *conn)
        .await
        .context("failed to lock the menus of the links to an item")?;
        // A link that went to another menu while this waited for the one it was in.
        let found = held.len();
        held.extend(menus);
        if held.len() == found {
            return Ok(found > 0);
        }
    }
}

/// The `fields` a write of a stored menu link item leaves, with the keys only
/// this module writes as they were in `before`, whatever the writer sent. A link
/// that is given somewhere else to lead to is no longer written as it was.
pub(crate) fn keep_own_keys(before: Option<&Value>, fields: &mut Value) {
    for key in OWN_KEYS {
        let kept = before.and_then(|before| before.get(key)).cloned();
        set_or_remove(fields, key, kept);
    }
    if before.map(|before| before.get(LINK)) != Some(fields.get(LINK)) {
        set_or_remove(fields, WRITTEN, None);
    }
    // Under a link of its own menu, or under one of another.
    if menu_tree::parent_in(fields).is_ok_and(|parent| parent.is_some()) {
        set_or_remove(fields, UNDER, None);
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn what_a_writer_sends_changes_none_of_the_kernels_keys() {
        let before = json!({
            "link": { "target_item": Uuid::nil() }, "_path": "/about", "_plugin": "blog",
            "_under": Uuid::nil(),
        });
        // Left out, and forged.
        for sent in [
            json!({ "link": { "target_item": Uuid::nil() } }),
            json!({ "link": { "target_item": Uuid::nil() }, "_path": "/x", "_plugin": "core",
                    "_under": Uuid::max() }),
        ] {
            let mut fields = sent;
            keep_own_keys(Some(&before), &mut fields);
            assert_eq!(fields, before);
        }
        // Another place to lead to, and a parent of its own menu.
        let mut fields = json!({ "link": { "uri": "/b" }, "parent": Uuid::max(), "_path": "/x" });
        keep_own_keys(Some(&before), &mut fields);
        assert_eq!(
            fields,
            json!({ "link": { "uri": "/b" }, "parent": Uuid::max(), "_plugin": "blog" })
        );
        // A new link has none.
        let mut fields = json!({ "link": { "uri": "/b" }, "_plugin": "blog", "_path": "/x" });
        keep_own_keys(None, &mut fields);
        assert_eq!(fields, json!({ "link": { "uri": "/b" } }));
    }

    #[test]
    fn a_menu_is_as_deep_as_its_links_and_a_loop_has_no_depth() {
        let [a, b, c] = [1, 2, 3].map(Uuid::from_u128);
        assert_eq!(depth_of(&[]), Some(0));
        assert_eq!(depth_of(&[(a, None), (b, Some(a)), (c, Some(b))]), Some(3));
        assert_eq!(depth_of(&[(a, None), (b, Some(c))]), Some(1));
        assert_eq!(depth_of(&[(a, None), (b, Some(c)), (c, Some(b))]), None);
    }
}
