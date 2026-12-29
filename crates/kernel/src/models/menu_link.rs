//! Menu link model for stage-aware menu items.
//!
//! Represents navigational links organized into named menus (e.g., "main", "footer").
//! Each link belongs to a menu, may have a parent for hierarchical structures,
//! and is scoped to a deployment stage.

use crate::tenant_scope::scoped_sql as scoped;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::stage::LIVE_STAGE_ID;

/// [`scoped`] for a statement that lists links, which outside a scope leaves
/// out what other sites were seeded with.
fn own_links(sql: &str) -> String {
    crate::services::site_menu::without_seeded_links(&scoped(sql))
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

/// Why a link may not hang under the parent chosen for it (B400f). The database
/// keeps both rules for every writer (the `menu_link_parent` trigger); this is
/// what a writer says first, or says of the trigger's refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParentProblem {
    /// The link would be its own ancestor.
    Loop,
    /// The parent is on a stage that is neither Live nor the link's own.
    OtherStage,
}

impl ParentProblem {
    /// The rule a failed write broke, when it was one of these two.
    pub fn of_error(error: &anyhow::Error) -> Option<Self> {
        let constraint = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<sqlx::Error>())
            .and_then(sqlx::Error::as_database_error)
            .and_then(sqlx::error::DatabaseError::constraint)?;
        match constraint {
            "menu_link_no_loop" => Some(Self::Loop),
            "menu_link_parent_stage" => Some(Self::OtherStage),
            _ => None,
        }
    }
}

/// Whether a link on `stage` may hang under one on `parent_stage`.
pub fn may_hang_under(stage: Uuid, parent_stage: Uuid) -> bool {
    parent_stage == LIVE_STAGE_ID || parent_stage == stage
}

impl MenuLink {
    /// Create a new menu link.
    pub async fn create(pool: &PgPool, input: CreateMenuLink) -> Result<Self> {
        let id = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        let menu_name = input.menu_name.unwrap_or_else(|| "main".to_string());
        let weight = input.weight.unwrap_or(0);
        let hidden = input.hidden.unwrap_or(false);
        let plugin = input
            .plugin
            .unwrap_or_else(|| crate::plugin::names::CORE.to_string());
        let stage_id = input.stage_id.unwrap_or(LIVE_STAGE_ID);

        let link = sqlx::query_as::<_, MenuLink>(
            r#"
            INSERT INTO menu_link (id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed, tenant_id)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
            RETURNING id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed
            "#,
        )
        .bind(id)
        .bind(&menu_name)
        .bind(&input.path)
        .bind(&input.title)
        .bind(input.parent_id)
        .bind(weight)
        .bind(hidden)
        .bind(&plugin)
        .bind(stage_id)
        .bind(now)
        .bind(now)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_one(pool)
        .await
        .context("failed to create menu link")?;
        crate::menu::invalidate_config_menus();

        Ok(link)
    }

    /// Find a menu link by ID.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        let link = sqlx::query_as::<_, MenuLink>(AssertSqlSafe(scoped(
            "SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed FROM menu_link WHERE id = $1 /*TENANT*/",
        )))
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
        let links = sqlx::query_as::<_, MenuLink>(AssertSqlSafe(own_links(
            r#"
            SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed
            FROM menu_link
            WHERE menu_name = $1 AND stage_id = $2 /*TENANT*//*SEEDED*/
            ORDER BY weight ASC, title ASC
            "#,
        )))
        .bind(menu_name)
        .bind(stage_id)
        .fetch_all(pool)
        .await
        .context("failed to fetch menu links by menu and stage")?;

        Ok(links)
    }

    /// Every menu link of a stage, in every menu, ordered by menu name, weight
    /// and title: what navigation is built from, in one query.
    pub async fn find_by_stage(pool: &PgPool, stage_id: Uuid) -> Result<Vec<Self>> {
        let links = sqlx::query_as::<_, MenuLink>(AssertSqlSafe(own_links(
            r#"
            SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed
            FROM menu_link
            WHERE stage_id = $1 /*TENANT*//*SEEDED*/
            ORDER BY menu_name ASC, weight ASC, title ASC
            "#,
        )))
        .bind(stage_id)
        .fetch_all(pool)
        .await
        .context("failed to fetch menu links by stage")?;

        Ok(links)
    }

    /// Find a menu link by its exact path within a specific menu and stage.
    pub async fn find_by_path(
        pool: &PgPool,
        path: &str,
        menu_name: &str,
        stage_id: Uuid,
    ) -> Result<Option<Self>> {
        let link = sqlx::query_as::<_, MenuLink>(AssertSqlSafe(scoped(
            r#"
            SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed
            FROM menu_link
            WHERE path = $1 AND menu_name = $2 AND stage_id = $3 /*TENANT*/
            "#,
        )))
        .bind(path)
        .bind(menu_name)
        .bind(stage_id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch menu link by path")?;

        Ok(link)
    }

    /// Update a menu link.
    pub async fn update(pool: &PgPool, id: Uuid, input: UpdateMenuLink) -> Result<Option<Self>> {
        let Some(existing) = Self::find_by_id(pool, id).await? else {
            return Ok(None);
        };
        let now = chrono::Utc::now().timestamp();

        let menu_name = input.menu_name.unwrap_or(existing.menu_name);
        let path = input.path.unwrap_or(existing.path);
        let title = input.title.unwrap_or(existing.title);
        let parent_id = input.parent_id.unwrap_or(existing.parent_id);
        let weight = input.weight.unwrap_or(existing.weight);
        let hidden = input.hidden.unwrap_or(existing.hidden);
        let plugin = input.plugin.unwrap_or(existing.plugin);
        let stage_id = input.stage_id.unwrap_or(existing.stage_id);

        let updated = sqlx::query_as::<_, MenuLink>(AssertSqlSafe(scoped(
            r#"
            UPDATE menu_link
            SET menu_name = $1, path = $2, title = $3, parent_id = $4, weight = $5,
                hidden = $6, plugin = $7, stage_id = $8, changed = $9
            WHERE id = $10 /*TENANT*/
            RETURNING id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed
            "#,
        )))
        .bind(&menu_name)
        .bind(&path)
        .bind(&title)
        .bind(parent_id)
        .bind(weight)
        .bind(hidden)
        .bind(&plugin)
        .bind(stage_id)
        .bind(now)
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to update menu link")?;
        crate::menu::invalidate_config_menus();

        Ok(updated)
    }

    /// Move the links `ids` into `menu_name` together, in one statement: a
    /// link moved without the links under it would leave them parented to a
    /// link in another menu, drawn at the top of their old one. Nothing moves
    /// when any of them cannot (a link to the same path already in that menu).
    pub async fn move_to_menu(pool: &PgPool, ids: &[Uuid], menu_name: &str) -> Result<u64> {
        let result = sqlx::query(AssertSqlSafe(scoped(
            "UPDATE menu_link SET menu_name = $1, changed = $2 WHERE id = ANY($3) /*TENANT*/",
        )))
        .bind(menu_name)
        .bind(chrono::Utc::now().timestamp())
        .bind(ids)
        .execute(pool)
        .await
        .context("failed to move menu links")?;
        crate::menu::invalidate_config_menus();

        Ok(result.rows_affected())
    }

    /// Delete a menu link.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(scoped(
            "DELETE FROM menu_link WHERE id = $1 /*TENANT*/",
        )))
        .bind(id)
        .execute(pool)
        .await
        .context("failed to delete menu link")?;
        crate::menu::invalidate_config_menus();

        Ok(result.rows_affected() > 0)
    }

    /// Delete a menu link inside the caller's transaction, promoting its
    /// children to its own parent rather than letting the foreign key's
    /// `ON DELETE SET NULL` turn a nested branch into a row of top-level links.
    ///
    /// Returns whether the link was there. The caller invalidates the
    /// navigation cache once the transaction commits.
    pub async fn delete_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<bool> {
        Self::delete_filtered_in(tx, id, &crate::tenant_scope::sql_filter("tenant_id")).await
    }

    /// [`Self::delete_in`] whatever site the link is on: for stage publish and
    /// discard, which run on the network host (or the CLI) over every site's
    /// staged rows, as their own `url_alias` statements do.
    pub(crate) async fn delete_any_site_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<bool> {
        Self::delete_filtered_in(tx, id, "").await
    }

    /// [`Self::delete_in`] on `site`, whatever scope the caller runs in.
    pub(crate) async fn delete_of_site_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
        site: Uuid,
    ) -> Result<bool> {
        Self::delete_filtered_in(tx, id, &format!(" AND tenant_id = '{site}'")).await
    }

    /// [`Self::delete_in`] with `filter` (a `tenant_scope::sql_filter`, or
    /// nothing) after each statement's `WHERE`.
    async fn delete_filtered_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
        filter: &str,
    ) -> Result<bool> {
        let parent: Option<(Option<Uuid>,)> = sqlx::query_as(AssertSqlSafe(
            "SELECT parent_id FROM menu_link WHERE id = $1 /*TENANT*/ FOR UPDATE"
                .replace("/*TENANT*/", filter),
        ))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .context("failed to load menu link")?;
        let Some((parent_id,)) = parent else {
            return Ok(false);
        };
        sqlx::query("UPDATE menu_link SET parent_id = $1, changed = $2 WHERE parent_id = $3")
            .bind(parent_id)
            .bind(chrono::Utc::now().timestamp())
            .bind(id)
            .execute(&mut **tx)
            .await
            .context("failed to promote menu link children")?;
        let result = sqlx::query(AssertSqlSafe(
            "DELETE FROM menu_link WHERE id = $1 /*TENANT*/".replace("/*TENANT*/", filter),
        ))
        .bind(id)
        .execute(&mut **tx)
        .await
        .context("failed to delete menu link")?;
        Ok(result.rows_affected() > 0)
    }

    /// Hang `ids`, and the links under them, where they may hang now that `ids`
    /// have changed stage (B400f): each whose parent is on neither Live nor its
    /// own stage goes under the nearest link above that one which is, or to the
    /// top level. One whose parent it may have stays where it is.
    pub(crate) async fn rehang_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        ids: &[Uuid],
    ) -> Result<u64> {
        // `climb` steps from a link's parent upwards past every link it may not
        // hang under; the row it ends on is the new parent, or none. A loop in
        // old data repeats a row, which UNION drops, and ends on none.
        let moved = sqlx::query(
            "WITH RECURSIVE climb(id, stage_id, at) AS ( \
               SELECT m.id, m.stage_id, m.parent_id FROM menu_link m \
               WHERE (m.id = ANY($1) OR m.parent_id = ANY($1)) AND m.parent_id IS NOT NULL \
               UNION \
               SELECT c.id, c.stage_id, p.parent_id FROM climb c JOIN menu_link p ON p.id = c.at \
               WHERE p.stage_id <> $2 AND p.stage_id <> c.stage_id \
             ), found AS ( \
               SELECT c.id, p.id AS parent FROM climb c JOIN menu_link p ON p.id = c.at \
               WHERE p.stage_id = $2 OR p.stage_id = c.stage_id \
             ), hangs AS ( \
               SELECT DISTINCT c.id, f.parent FROM climb c LEFT JOIN found f ON f.id = c.id \
             ) \
             UPDATE menu_link m SET parent_id = h.parent, changed = $3 FROM hangs h \
             WHERE m.id = h.id AND m.parent_id IS DISTINCT FROM h.parent",
        )
        .bind(ids)
        .bind(LIVE_STAGE_ID)
        .bind(chrono::Utc::now().timestamp())
        .execute(&mut **tx)
        .await
        .context("failed to hang menu links under a parent they may have")?;
        Ok(moved.rows_affected())
    }

    /// Delete every menu link to any of `paths`, on every stage and in every
    /// menu, inside the caller's transaction, each as [`Self::delete_in`] does.
    /// Returns the number deleted.
    pub async fn delete_by_paths_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        paths: &[String],
    ) -> Result<u64> {
        let ids: Vec<(Uuid,)> = sqlx::query_as(AssertSqlSafe(scoped(
            "SELECT id FROM menu_link WHERE path = ANY($1) /*TENANT*/",
        )))
        .bind(paths)
        .fetch_all(&mut **tx)
        .await
        .context("failed to find menu links by path")?;
        let mut deleted = 0;
        for (id,) in ids {
            if Self::delete_in(tx, id).await? {
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    /// List menu links for a given menu with pagination.
    pub async fn list_by_menu(
        pool: &PgPool,
        menu_name: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Self>> {
        let links = sqlx::query_as::<_, MenuLink>(AssertSqlSafe(scoped(
            r#"
            SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, stage_id, created, changed
            FROM menu_link
            WHERE menu_name = $1 /*TENANT*/
            ORDER BY weight ASC, title ASC
            LIMIT $2 OFFSET $3
            "#,
        )))
        .bind(menu_name)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .context("failed to list menu links by menu")?;

        Ok(links)
    }

    /// Count menu links for a given menu.
    pub async fn count_by_menu(pool: &PgPool, menu_name: &str) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(scoped(
            "SELECT COUNT(*) FROM menu_link WHERE menu_name = $1 /*TENANT*/",
        )))
        .bind(menu_name)
        .fetch_one(pool)
        .await
        .context("failed to count menu links by menu")?;

        Ok(count)
    }
}
