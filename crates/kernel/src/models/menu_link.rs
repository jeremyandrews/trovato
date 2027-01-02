//! Menu link model for stage-aware menu items.
//!
//! Represents navigational links organized into named menus (e.g., "main", "footer").
//! Each link belongs to a menu, may have a parent for hierarchical structures,
//! and is scoped to a deployment stage. It is stored as an item
//! ([`super::menu_link_store`]).

use crate::tenant_scope::scoped_sql as scoped;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::menu_link_store::{self, Checks, LeadsTo, SeenLink, follows_page, links};
use super::stage::LIVE_STAGE_ID;

/// [`scoped`] for a statement that lists links, which outside a scope leaves
/// out what other sites were seeded with.
fn own_links(sql: &str) -> String {
    crate::services::site_menu::without_seeded_links(&scoped(sql))
}

/// What the menus of a stage are drawn from ([`MenuLink::find_by_stage`]).
#[derive(Debug, Default)]
pub struct StageMenus {
    /// Every link, ordered by menu name, weight and title.
    pub links: Vec<MenuLink>,
    /// What the site says of the entries plugins put in a menu, by the menu's name.
    pub overrides: std::collections::BTreeMap<String, crate::menu::entries::Overrides>,
    /// The published words of the links in the language asked for, by the link
    /// ([`MenuLink::find_by_stage_in`]).
    pub words: std::collections::HashMap<Uuid, String>,
}

/// Menu link record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct MenuLink {
    /// Unique identifier (UUIDv7).
    pub id: Uuid,

    /// Menu machine name (e.g., "main", "footer").
    pub menu_name: String,

    /// Link destination path.
    pub path: String,

    /// Display title.
    pub title: String,

    /// Optional parent link for hierarchy.
    pub parent_id: Option<Uuid>,

    /// Sort weight (lower = higher priority).
    pub weight: i32,

    /// Whether the link is hidden from rendering.
    pub hidden: bool,

    /// Plugin that owns this link.
    pub plugin: String,

    /// Stage UUID referencing category_tag(id) in the "stages" category.
    pub stage_id: Uuid,

    /// Whether it follows the page it leads to, whatever address that has, where a
    /// link without this leads by `path`. Said by the statements that ask for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[sqlx(default)]
    pub follows_page: bool,

    /// Unix timestamp when created.
    #[serde(default = "crate::models::unix_now")]
    pub created: i64,

    /// Unix timestamp when last changed.
    #[serde(default = "crate::models::unix_now")]
    pub changed: i64,
}

/// Input for creating a menu link.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateMenuLink {
    pub menu_name: Option<String>,
    pub path: String,
    pub title: String,
    pub parent_id: Option<Uuid>,
    pub weight: Option<i32>,
    pub hidden: Option<bool>,
    pub plugin: Option<String>,
    pub stage_id: Option<Uuid>,
}

/// Input for updating a menu link.
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateMenuLink {
    pub menu_name: Option<String>,
    pub path: Option<String>,
    pub title: Option<String>,
    pub parent_id: Option<Option<Uuid>>,
    pub weight: Option<i32>,
    pub hidden: Option<bool>,
    pub plugin: Option<String>,
    pub stage_id: Option<Uuid>,
}

/// Why a link may not hang under the parent chosen for it (B400f). A loop is
/// refused under the menu's lock ([`crate::content::menu_tree`]), a parent on
/// another stage by the database (the `item_menu_link_stage` trigger).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParentProblem {
    /// The link would be its own ancestor.
    #[error("a menu link would be its own ancestor")]
    Loop,
    /// The parent is on a stage that is neither Live nor the link's own.
    #[error("the parent of a menu link is on another stage than Live and the link's own")]
    OtherStage,
}

impl ParentProblem {
    /// The rule a failed write broke, when it was one of these two.
    pub fn of_error(error: &anyhow::Error) -> Option<Self> {
        if let Some(problem) = error.chain().find_map(|cause| cause.downcast_ref::<Self>()) {
            return Some(*problem);
        }
        if let Some(refused) = error.chain().find_map(|cause| {
            cause.downcast_ref::<crate::content::field_values::InvalidFieldValues>()
        }) {
            return refused
                .0
                .iter()
                .any(|e| e.code == crate::content::constraints::CYCLE)
                .then_some(Self::Loop);
        }
        let constraint = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<sqlx::Error>())
            .and_then(sqlx::Error::as_database_error)
            .and_then(sqlx::error::DatabaseError::constraint)?;
        match constraint {
            "menu_link_parent_stage" => Some(Self::OtherStage),
            _ => None,
        }
    }
}

/// Whether a link on `stage` may hang under one on `parent_stage`.
pub fn may_hang_under(stage: Uuid, parent_stage: Uuid) -> bool {
    parent_stage == LIVE_STAGE_ID || parent_stage == stage
}

/// The links of a stage, and which of them lead to one page.
#[derive(Debug, Default)]
pub(crate) struct LinksOfPage {
    /// Every link, by menu and then weight.
    pub(crate) links: Vec<MenuLink>,
    /// Those written with the page itself, each with its current revision.
    pub(crate) written: std::collections::HashMap<Uuid, Option<Uuid>>,
    /// Those written with an address the page has.
    pub(crate) by_address: std::collections::HashSet<Uuid>,
}

impl MenuLink {
    /// Create a new menu link. A menu it names that is not there is made.
    ///
    /// # Errors
    ///
    /// [`menu_link_store::PathTaken`] when its menu has a link with its path on
    /// its stage, a refusal of its parent, or a statement's failure.
    pub async fn create(pool: &PgPool, input: CreateMenuLink) -> Result<Self> {
        Self::create_leading(pool, input, None).await
    }

    /// [`Self::create`] for a link that leads to the page `page` at whatever address
    /// it has. `input.path` is the page's `/item/{id}`.
    pub(crate) async fn create_to_page(
        pool: &PgPool,
        input: CreateMenuLink,
        page: Uuid,
    ) -> Result<Self> {
        let leads = LeadsTo {
            target: Some(page),
            written: None,
        };
        Self::create_leading(pool, input, Some(leads)).await
    }

    async fn create_leading(
        pool: &PgPool,
        input: CreateMenuLink,
        leads: Option<LeadsTo>,
    ) -> Result<Self> {
        let now = chrono::Utc::now().timestamp();
        let link = Self {
            follows_page: leads.as_ref().is_some_and(|leads| leads.written.is_none()),
            id: Uuid::now_v7(),
            menu_name: input.menu_name.unwrap_or_else(|| "main".to_string()),
            path: input.path,
            title: input.title,
            parent_id: input.parent_id,
            weight: input.weight.unwrap_or(0),
            hidden: input.hidden.unwrap_or(false),
            plugin: input
                .plugin
                .unwrap_or_else(|| crate::plugin::names::CORE.to_string()),
            stage_id: input.stage_id.unwrap_or(LIVE_STAGE_ID),
            created: now,
            changed: now,
        };
        let tenant = crate::tenant_scope::write_tenant();
        let mut tx = pool
            .begin()
            .await
            .context("failed to start creating a menu link")?;
        menu_link_store::hold_menus(&mut tx, tenant, &[&link.menu_name]).await?;
        menu_link_store::insert(&mut tx, tenant, &link, leads, Checks::All)
            .await
            .context("failed to create menu link")?;
        tx.commit().await.context("failed to create menu link")?;
        Self::written(tenant);

        Ok(link)
    }

    /// What a write of a link of `tenant` clears on every server, once it has
    /// committed: the menus drawn, and the item it is.
    pub(crate) fn written(tenant: Uuid) {
        crate::menu::invalidate_config_menus();
        crate::cache::generation::bump_tenant(crate::cache::generation::CacheKind::Items, tenant);
    }

    /// What a write of an address clears on every server, once it has committed: the
    /// menus drawn, and the items of the site, since the link items written with that
    /// address may lead to another page now (`menu_links_lead`).
    pub(crate) fn led() {
        use crate::cache::generation::{CacheKind, bump, bump_tenant};
        crate::menu::invalidate_config_menus();
        match crate::tenant_scope::tenant() {
            Some(tenant) => bump_tenant(CacheKind::Items, tenant),
            None => bump(CacheKind::Items),
        }
    }

    /// Find a menu link by ID.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        let link = sqlx::query_as::<_, MenuLink>(AssertSqlSafe(scoped(concat!(
            "SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed FROM ",
            links!(),
            " menu_link WHERE id = $1 /*TENANT*/"
        ))))
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch menu link by id")?;

        Ok(link)
    }

    /// Find all menu links for a given menu and stage, ordered by weight.
    pub async fn find_by_menu_and_stage(
        pool: &PgPool,
        menu_name: &str,
        stage_id: Uuid,
    ) -> Result<Vec<Self>> {
        let links = sqlx::query_as::<_, MenuLink>(AssertSqlSafe(own_links(concat!(
            r#"
            SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed
            FROM "#,
            links!(),
            r#" menu_link
            WHERE menu_name = $1 AND stage_id = $2 /*TENANT*//*SEEDED*/
            ORDER BY weight ASC, title ASC, id ASC
            "#,
        ))))
        .bind(menu_name)
        .bind(stage_id)
        .fetch_all(pool)
        .await
        .context("failed to fetch menu links by menu and stage")?;

        Ok(links)
    }

    /// The links of the menu `menu_name` on `stage_id`, in the order of
    /// [`Self::find_by_menu_and_stage`], each with the page it leads to and whether it
    /// follows that.
    pub async fn find_led_by_menu(
        pool: &PgPool,
        menu_name: &str,
        stage_id: Uuid,
    ) -> Result<Vec<(Self, Option<Uuid>)>> {
        #[derive(sqlx::FromRow)]
        struct Row {
            #[sqlx(flatten)]
            link: MenuLink,
            target_id: Option<Uuid>,
        }
        let rows = sqlx::query_as::<_, Row>(AssertSqlSafe(own_links(concat!(
            r#"
            SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed,
                   target_id, "#,
            follows_page!(),
            r#"
            FROM "#,
            links!(),
            r#" menu_link
            WHERE menu_name = $1 AND stage_id = $2 /*TENANT*//*SEEDED*/
            ORDER BY weight ASC, title ASC, id ASC
            "#,
        ))))
        .bind(menu_name)
        .bind(stage_id)
        .fetch_all(pool)
        .await
        .context("failed to fetch a menu's links and their pages")?;

        Ok(rows
            .into_iter()
            .map(|row| (row.link, row.target_id))
            .collect())
    }

    /// Every menu link of a stage, in every menu, ordered by menu name, weight
    /// and title, and what the site says of the entries of plugins: what navigation is
    /// built from, in one query.
    ///
    /// Each half is ordered by itself, so that the links are read as they would be alone.
    pub async fn find_by_stage(pool: &PgPool, stage_id: Uuid) -> Result<StageMenus> {
        Self::read_stage(pool, stage_id, None).await
    }

    /// [`Self::find_by_stage`] with what each link says in `language`, in the same one
    /// query. The order is that of the links as written, in every language.
    pub async fn find_by_stage_in(
        pool: &PgPool,
        stage_id: Uuid,
        language: &str,
    ) -> Result<StageMenus> {
        Self::read_stage(pool, stage_id, Some(language)).await
    }

    async fn read_stage(
        pool: &PgPool,
        stage_id: Uuid,
        language: Option<&str>,
    ) -> Result<StageMenus> {
        /// A link, or with `of_menu` the overrides of the menu whose name is the link's.
        #[derive(sqlx::FromRow)]
        struct Row {
            #[sqlx(flatten)]
            link: MenuLink,
            of_menu: bool,
            overrides: Option<serde_json::Value>,
            #[sqlx(default)]
            words: Option<String>,
        }
        let sql = own_links(concat!(
            r#"
            (SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed,
                    FALSE AS of_menu, NULL::jsonb AS overrides/*WORDS*/
            FROM "#,
            links!(),
            r#" menu_link
            WHERE stage_id = $1 /*TENANT*//*SEEDED*/
            ORDER BY menu_name ASC, weight ASC, title ASC, id ASC)
            UNION ALL
            (SELECT '00000000-0000-0000-0000-000000000000'::uuid, name, '', '', NULL, 0, FALSE, '', $1, 0, 0,
                    TRUE, settings->'overrides'/*NONE*/
            FROM menu
            WHERE tenant_id = $2 AND name IN ('main', 'account')
              AND jsonb_typeof(settings->'overrides') = 'object')
            ORDER BY menu_name ASC, weight ASC, title ASC, id ASC
            "#,
        ));
        let (words, none) = match language {
            Some(_) => (
                ", (SELECT t.title::text FROM item t WHERE t.host_id = menu_link.id \
                    AND t.language = $3 AND t.kind = 8 AND t.status = 1) AS words",
                ", NULL::text",
            ),
            None => ("", ""),
        };
        let sql = sql.replace("/*WORDS*/", words).replace("/*NONE*/", none);
        let mut query = sqlx::query_as::<_, Row>(AssertSqlSafe(sql))
            .bind(stage_id)
            .bind(crate::tenant_scope::write_tenant());
        if let Some(language) = language {
            query = query.bind(language);
        }
        let rows = query
            .fetch_all(pool)
            .await
            .context("failed to fetch menu links by stage")?;

        let mut menus = StageMenus::default();
        for row in rows {
            if row.of_menu {
                let overrides = row.overrides.as_ref().map(crate::menu::entries::stored);
                menus
                    .overrides
                    .insert(row.link.menu_name, overrides.unwrap_or_default());
            } else {
                if let Some(words) = row.words {
                    menus.words.insert(row.link.id, words);
                }
                menus.links.push(row.link);
            }
        }
        Ok(menus)
    }

    /// [`Self::find_by_stage`], and which of them lead to `page`: those written with
    /// the page itself, as `/item/{id}` or by its id, and those written with an address
    /// of it.
    pub(crate) async fn find_by_stage_written(
        pool: &PgPool,
        stage_id: Uuid,
        page: Option<Uuid>,
    ) -> Result<LinksOfPage> {
        /// A link, whether it was written with the page itself, and whether it
        /// leads to it.
        #[derive(sqlx::FromRow)]
        struct Row {
            #[sqlx(flatten)]
            link: MenuLink,
            written: bool,
            leads: bool,
            revision_id: Option<Uuid>,
        }
        let rows = sqlx::query_as::<_, Row>(AssertSqlSafe(own_links(concat!(
            r#"
            SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed,
                   COALESCE(written_path = '/item/' || $2, FALSE) AS written,
                   COALESCE(target_id = $2, FALSE) AS leads,
                   CASE WHEN target_id = $2 OR written_path = '/item/' || $2
                        THEN (SELECT i.current_revision_id FROM item i
                        WHERE i.id = menu_link.id AND i.tenant_id = menu_link.tenant_id) END AS revision_id
            FROM "#,
            links!(),
            r#" menu_link
            WHERE stage_id = $1 /*TENANT*//*SEEDED*/
            ORDER BY menu_name ASC, weight ASC, title ASC, id ASC
            "#,
        ))))
        .bind(stage_id)
        .bind(page)
        .fetch_all(pool)
        .await
        .context("failed to fetch menu links by stage")?;
        let mut found = LinksOfPage::default();
        for row in rows {
            if row.written {
                found.written.insert(row.link.id, row.revision_id);
            } else if row.leads {
                found.by_address.insert(row.link.id);
            }
            found.links.push(row.link);
        }

        Ok(found)
    }

    /// Find a menu link by its exact path within a specific menu and stage.
    pub async fn find_by_path(
        pool: &PgPool,
        path: &str,
        menu_name: &str,
        stage_id: Uuid,
    ) -> Result<Option<Self>> {
        let link = sqlx::query_as::<_, MenuLink>(AssertSqlSafe(scoped(concat!(
            r#"
            SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed
            FROM "#,
            links!(),
            r#" menu_link
            WHERE path = $1 AND menu_name = $2 AND stage_id = $3 /*TENANT*/
            "#,
        ))))
        .bind(path)
        .bind(menu_name)
        .bind(stage_id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch menu link by path")?;

        Ok(link)
    }

    /// Update a menu link. A path equal to the one it is drawn with leaves where
    /// it leads as it is.
    ///
    /// # Errors
    ///
    /// As [`Self::create`].
    pub async fn update(pool: &PgPool, id: Uuid, input: UpdateMenuLink) -> Result<Option<Self>> {
        Self::update_seen(pool, id, None, input).await
    }

    /// [`Self::update`], only while the link is as it was `seen`
    /// ([`crate::models::item::RevisionChanged`]). The link stays in its menu then.
    pub(crate) async fn update_seen(
        pool: &PgPool,
        id: Uuid,
        seen: Option<&SeenLink>,
        input: UpdateMenuLink,
    ) -> Result<Option<Self>> {
        let mut tx = pool
            .begin()
            .await
            .context("failed to start updating a menu link")?;
        if let Some(seen) = seen {
            seen.hold(&mut tx, crate::tenant_scope::tenant(), &[])
                .await?;
        }
        let beside: Vec<&str> = input.menu_name.as_deref().into_iter().collect();
        let Some(before) =
            menu_link_store::lock(&mut tx, id, crate::tenant_scope::tenant(), &beside).await?
        else {
            return Ok(None);
        };
        let existing = before.link.clone();
        let link = Self {
            follows_page: existing.follows_page
                && input
                    .path
                    .as_ref()
                    .is_none_or(|path| *path == existing.path),
            id,
            menu_name: input.menu_name.unwrap_or(existing.menu_name),
            path: input.path.unwrap_or(existing.path),
            title: input.title.unwrap_or(existing.title),
            parent_id: input.parent_id.unwrap_or(existing.parent_id),
            weight: input.weight.unwrap_or(existing.weight),
            hidden: input.hidden.unwrap_or(existing.hidden),
            plugin: input.plugin.unwrap_or(existing.plugin),
            stage_id: input.stage_id.unwrap_or(existing.stage_id),
            created: existing.created,
            changed: chrono::Utc::now().timestamp(),
        };
        menu_link_store::store(&mut tx, &before, &link, None, Checks::All)
            .await
            .context("failed to update menu link")?;
        tx.commit().await.context("failed to update menu link")?;
        Self::written(before.tenant_id);

        Ok(Some(link))
    }

    /// Move the links `ids` into `menu_name` together, each after the one it is
    /// under: a link moved without the links under it would leave them under a
    /// link in another menu, drawn at the top of their old one. Nothing moves
    /// when any of them cannot (a link to the same path already in that menu).
    ///
    /// # Errors
    ///
    /// As [`Self::create`].
    pub async fn move_to_menu(pool: &PgPool, ids: &[Uuid], menu_name: &str) -> Result<u64> {
        Self::move_seen(pool, ids, None, menu_name).await
    }

    /// [`Self::move_to_menu`], only while the link `seen` is as it was
    /// ([`crate::models::item::RevisionChanged`]).
    pub(crate) async fn move_seen(
        pool: &PgPool,
        ids: &[Uuid],
        seen: Option<&SeenLink>,
        menu_name: &str,
    ) -> Result<u64> {
        let mut tx = pool
            .begin()
            .await
            .context("failed to start moving menu links")?;
        let tenant = crate::tenant_scope::tenant();
        let mut waiting: Vec<(Uuid, Option<Uuid>, Uuid, String)> = sqlx::query_as(concat!(
            "SELECT id, parent_id, tenant_id, menu_name FROM ",
            links!(),
            " menu_link WHERE id = ANY($1) AND ($2::uuid IS NULL OR tenant_id = $2) ORDER BY id"
        ))
        .bind(ids)
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await
        .context("failed to read the menu links to move")?;
        // Their menus and the one they go to, before any of them.
        let mut menus: std::collections::BTreeMap<Uuid, Vec<&str>> = Default::default();
        for (_, _, site, menu) in &waiting {
            menus
                .entry(*site)
                .or_insert_with(|| vec![menu_name])
                .push(menu);
        }
        for (site, names) in &menus {
            menu_link_store::hold_menus(&mut tx, *site, names).await?;
        }
        if let Some(seen) = seen {
            seen.hold(&mut tx, tenant, &[menu_name]).await?;
        }
        let sites: Vec<Uuid> = menus.into_keys().collect();
        let mut moved = 0;
        while !waiting.is_empty() {
            let (mut later, mut now): (Vec<_>, Vec<_>) =
                waiting.iter().cloned().partition(|(_, parent, ..)| {
                    parent.is_some_and(|parent| waiting.iter().any(|(id, ..)| *id == parent))
                });
            if now.is_empty() {
                // A loop from before: in any order.
                now = std::mem::take(&mut later);
            }
            for (id, ..) in now {
                let Some(before) = menu_link_store::lock(&mut tx, id, tenant, &[menu_name]).await?
                else {
                    continue;
                };
                let link = Self {
                    menu_name: menu_name.to_string(),
                    changed: chrono::Utc::now().timestamp(),
                    ..before.link.clone()
                };
                menu_link_store::store(&mut tx, &before, &link, None, Checks::All)
                    .await
                    .context("failed to move menu links")?;
                moved += 1;
            }
            waiting = later;
        }
        tx.commit().await.context("failed to move menu links")?;
        for site in sites {
            Self::written(site);
        }

        Ok(moved)
    }

    /// Delete a menu link, as [`Self::delete_in`] does.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        let mut tx = pool
            .begin()
            .await
            .context("failed to start deleting a menu link")?;
        let of = menu_link_store::delete(&mut tx, id, crate::tenant_scope::tenant()).await?;
        tx.commit().await.context("failed to delete menu link")?;
        if let Some(site) = of {
            Self::written(site);
        }

        Ok(of.is_some())
    }

    /// Delete a menu link inside the caller's transaction, its children moving
    /// to its own parent rather than to the top.
    ///
    /// Returns whether the link was there. The caller invalidates the
    /// navigation cache once the transaction commits.
    pub async fn delete_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<bool> {
        Ok(
            menu_link_store::delete(tx, id, crate::tenant_scope::tenant())
                .await?
                .is_some(),
        )
    }

    /// [`Self::delete_in`] whatever site the link is on: for stage publish and
    /// discard, which run on the network host (or the CLI) over every site's
    /// staged rows, as their own `url_alias` statements do.
    pub(crate) async fn delete_any_site_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<bool> {
        Ok(menu_link_store::delete(tx, id, None).await?.is_some())
    }

    /// [`Self::delete_in`] on `site`, whatever scope the caller runs in.
    pub(crate) async fn delete_of_site_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
        site: Uuid,
    ) -> Result<bool> {
        Ok(menu_link_store::delete(tx, id, Some(site)).await?.is_some())
    }

    /// Move the links `ids`, of any site, to the stage `to` inside the caller's
    /// transaction, their menus locked first. A link's parent is on Live or on its
    /// own stage, so a moved link whose parent stays behind, and a link left
    /// behind under a moved one, go under the nearest link above that they may
    /// hang under, or to the top (B400f).
    pub(crate) async fn move_to_stage_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        ids: &[Uuid],
        to: Uuid,
    ) -> Result<u64> {
        let menus: Vec<(Uuid, Vec<String>)> = sqlx::query_as(
            "SELECT tenant_id, array_agg(DISTINCT menu_name::text) FROM item \
             WHERE id = ANY($1) AND kind = 7 GROUP BY tenant_id ORDER BY tenant_id",
        )
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .context("failed to read the menus of the links to move")?;
        for (site, names) in &menus {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            menu_link_store::hold_menus(&mut *tx, *site, &names).await?;
        }
        let from: Vec<(Uuid, Vec<Uuid>)> = sqlx::query_as(
            "WITH held AS (SELECT id, stage_id FROM item WHERE id = ANY($1) AND kind = 7 \
                           ORDER BY id FOR UPDATE), \
             moved AS (UPDATE item i SET stage_id = $2 FROM held WHERE i.id = held.id) \
             SELECT stage_id, array_agg(id) FROM held GROUP BY stage_id",
        )
        .bind(ids)
        .bind(to)
        .fetch_all(&mut **tx)
        .await
        .context("failed to move menu links to another stage")?;
        let mut moved = 0;
        for (from, ids) in from {
            crate::content::references::move_rows(&mut *tx, &ids, from, to).await?;
            crate::stage::hosted::move_with(tx, &ids, from, to).await?;
            moved += ids.len() as u64;
        }
        Self::rehang_in(tx, ids).await?;
        menu_link_store::refuse_taken_paths(tx, ids).await?;
        Ok(moved)
    }

    /// Hang `ids`, and the links under them, where they may hang now that `ids`
    /// have changed stage (B400f): each whose parent is on neither Live nor its
    /// own stage goes under the nearest link above that one which is, or to the
    /// top level. One whose parent it may have stays where it is.
    async fn rehang_in(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, ids: &[Uuid]) -> Result<()> {
        // `climb` steps from a link's parent upwards past every link it may not
        // hang under; the row it ends on is the new parent, or none. A loop in
        // old data repeats a row, which UNION drops, and ends on none.
        let hangs: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "WITH RECURSIVE links AS MATERIALIZED ( \
               SELECT i.id, i.stage_id, menu_link_above(i.fields) AS parent_id FROM item i \
               WHERE i.kind = 7 AND i.tenant_id IN (SELECT t.tenant_id FROM item t WHERE t.id = ANY($1)) \
             ), climb(id, stage_id, at) AS ( \
               SELECT m.id, m.stage_id, m.parent_id FROM links m \
               WHERE (m.id = ANY($1) OR m.parent_id = ANY($1)) AND m.parent_id IS NOT NULL \
               UNION \
               SELECT c.id, c.stage_id, p.parent_id FROM climb c JOIN links p ON p.id = c.at \
               WHERE p.stage_id <> $2 AND p.stage_id <> c.stage_id \
             ), found AS ( \
               SELECT c.id, p.id AS parent FROM climb c JOIN links p ON p.id = c.at \
               WHERE p.stage_id = $2 OR p.stage_id = c.stage_id \
             ), hangs AS ( \
               SELECT DISTINCT c.id, f.parent FROM climb c LEFT JOIN found f ON f.id = c.id \
             ) \
             SELECT m.id, h.parent FROM hangs h JOIN links m ON m.id = h.id \
             WHERE m.parent_id IS DISTINCT FROM h.parent ORDER BY m.id",
        )
        .bind(ids)
        .bind(LIVE_STAGE_ID)
        .fetch_all(&mut **tx)
        .await
        .context("failed to find a parent menu links may have")?;
        let now = chrono::Utc::now().timestamp();
        for (id, parent) in hangs {
            Self::hang_in(&mut *tx, id, parent, Some(now)).await?;
        }
        Ok(())
    }

    /// Hang the link `id`, of any site, under `parent` inside the caller's
    /// transaction, without judging the menu it leaves.
    /// `changed` is when it changed, `None` for a link put back as it was.
    pub(crate) async fn hang_in(
        tx: &mut sqlx::PgConnection,
        id: Uuid,
        parent: Option<Uuid>,
        changed: Option<i64>,
    ) -> Result<()> {
        let Some(before) = menu_link_store::lock(&mut *tx, id, None, &[]).await? else {
            return Ok(());
        };
        let link = Self {
            parent_id: parent,
            changed: changed.unwrap_or(before.link.changed),
            ..before.link.clone()
        };
        menu_link_store::store(&mut *tx, &before, &link, None, Checks::Restoring)
            .await
            .context("failed to hang a menu link under a parent it may have")?;
        Ok(())
    }

    /// Delete every menu link of `tenant`, or of any site, that leads to one of
    /// `items`, whose paths and addresses `paths` are, on every stage and in every
    /// menu, inside the caller's transaction, each as [`Self::delete_in`] does.
    /// Returns the number deleted.
    pub(crate) async fn delete_to_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        items: &[Uuid],
        paths: &[String],
        tenant: Option<Uuid>,
    ) -> Result<u64> {
        let among = menu_link_store::Among {
            tenant,
            ..Default::default()
        };
        let links = menu_link_store::leading_to(&mut *tx, items, paths, among).await?;
        let mut deleted = 0;
        for link in links {
            if menu_link_store::delete(&mut *tx, link.id, tenant)
                .await?
                .is_some()
            {
                deleted += 1;
            }
        }
        Ok(deleted)
    }
}
