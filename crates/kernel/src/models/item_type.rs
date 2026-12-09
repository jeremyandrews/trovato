//! ItemType model and CRUD operations.
//!
//! Content types define the structure of items (fields, settings, etc.).
//!
//! Two tables hold them (hosted tenancy part 9): `item_type`, the network's
//! types, which every blog sees, and `blog_item_type`, the types one blog owns.
//! Every function here resolves against the current request's blog
//! ([`crate::tenant_scope::blog_host_tenant`]): on a blog's own host a read
//! answers the blog's own types and the network's, a write touches the blog's
//! own types only; anywhere else (the network host, a single site, a job with
//! no scope) it is the network's table alone, exactly as before.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

/// Content type record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ItemType {
    /// Machine name (e.g., "blog", "page").
    /// Note: Database column is "type", queries must use "type as type_name" alias.
    #[serde(rename = "type")]
    pub type_name: String,

    /// Human-readable label.
    pub label: String,

    /// Description for admin UI.
    pub description: Option<String>,

    /// Whether items of this type have a title field.
    pub has_title: bool,

    /// Custom label for the title field.
    pub title_label: Option<String>,

    /// Plugin that defines this content type.
    pub plugin: String,

    /// Field definitions and other type settings.
    pub settings: serde_json::Value,
}

/// A blog's own type, with its blog.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BlogItemType {
    /// The blog that owns the type.
    pub tenant_id: Uuid,
    /// The type itself.
    #[sqlx(flatten)]
    pub item_type: ItemType,
}

/// A type a blog's host sees, with whether the blog owns it.
#[derive(sqlx::FromRow)]
struct VisibleItemType {
    own: bool,
    #[sqlx(flatten)]
    item_type: ItemType,
}

/// Input for creating a new content type.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateItemType {
    pub type_name: String,
    pub label: String,
    pub description: Option<String>,
    pub has_title: Option<bool>,
    pub title_label: Option<String>,
    pub plugin: String,
    pub settings: Option<serde_json::Value>,
}

/// The columns every network read returns.
const NETWORK_COLS: &str = "type AS type_name, label, description, has_title, title_label, plugin, COALESCE(settings, '{}'::jsonb) AS settings";

/// The columns every blog read and write returns.
pub(crate) const BLOG_COLS: &str = "type AS type_name, label, description, has_title, title_label, plugin, COALESCE(settings, '{}'::jsonb) AS settings";

/// The blog's own type first, else the network's, in one statement. The
/// column lists are [`BLOG_COLS`] and [`NETWORK_COLS`] written out, so the
/// statement is one literal.
const FIND_VISIBLE_SQL: &str = "SELECT * FROM (\
     SELECT TRUE AS own, type AS type_name, label, description, has_title, title_label, plugin, \
     COALESCE(settings, '{}'::jsonb) AS settings \
     FROM blog_item_type WHERE tenant_id = $1 AND type = $2 \
     UNION ALL SELECT FALSE AS own, type AS type_name, label, description, has_title, title_label, plugin, \
     COALESCE(settings, '{}'::jsonb) AS settings \
     FROM item_type WHERE type = $2\
     ) visible ORDER BY own DESC LIMIT 1";

impl ItemType {
    /// Find a content type by machine name: the request's blog's own, else the
    /// network's.
    pub async fn find_by_type(pool: &PgPool, type_name: &str) -> Result<Option<Self>> {
        Ok(Self::find_visible(pool, type_name)
            .await?
            .map(|(_owner, row)| row))
    }

    /// [`Self::find_by_type`], with the blog that owns the type found (`None`
    /// for a network type).
    pub async fn find_visible(
        pool: &PgPool,
        type_name: &str,
    ) -> Result<Option<(Option<Uuid>, Self)>> {
        let Some(blog) = crate::tenant_scope::blog_host_tenant() else {
            return Ok(Self::find_network(pool, type_name)
                .await?
                .map(|row| (None, row)));
        };
        // One statement on a blog's host as on a single site (hosted tenancy
        // part 11): the blog's own type first, else the network's.
        let row = sqlx::query_as::<_, VisibleItemType>(FIND_VISIBLE_SQL)
            .bind(blog)
            .bind(type_name)
            .fetch_optional(pool)
            .await
            .context("failed to fetch item type")?;
        Ok(row.map(|row| (row.own.then_some(blog), row.item_type)))
    }

    /// The network type with this machine name, whatever the request's blog.
    pub async fn find_network(pool: &PgPool, type_name: &str) -> Result<Option<Self>> {
        let sql = format!("SELECT {NETWORK_COLS} FROM item_type WHERE type = $1");
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(type_name)
            .fetch_optional(pool)
            .await
            .context("failed to fetch item type")
    }

    /// `blog`'s own type with this machine name.
    pub async fn find_own(pool: &PgPool, blog: Uuid, type_name: &str) -> Result<Option<Self>> {
        let sql =
            format!("SELECT {BLOG_COLS} FROM blog_item_type WHERE tenant_id = $1 AND type = $2");
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(blog)
            .bind(type_name)
            .fetch_optional(pool)
            .await
            .context("failed to fetch blog item type")
    }

    /// List all content types the request sees: the network's, and on a
    /// blog's own host that blog's own.
    ///
    /// `settings` has no `NOT NULL`, and one NULL (a hand edit) would fail the
    /// whole list, so every reload of the content type registry, which is then
    /// the only thing that drops a type deleted elsewhere (B332). The kernel
    /// never writes NULL; read one as the empty object.
    pub async fn list(pool: &PgPool) -> Result<Vec<Self>> {
        let Some(blog) = crate::tenant_scope::blog_host_tenant() else {
            return Self::list_network(pool).await;
        };
        let sql = format!(
            "SELECT {NETWORK_COLS} FROM item_type \
             UNION ALL SELECT {BLOG_COLS} FROM blog_item_type WHERE tenant_id = $1 \
             ORDER BY label"
        );
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(blog)
            .fetch_all(pool)
            .await
            .context("failed to list item types")
    }

    /// The network's types alone.
    pub async fn list_network(pool: &PgPool) -> Result<Vec<Self>> {
        let sql = format!("SELECT {NETWORK_COLS} FROM item_type ORDER BY label");
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .context("failed to list item types")
    }

    /// Every type of every blog, with its owner, for the registry's reload.
    pub async fn list_blog_owned(pool: &PgPool) -> Result<Vec<BlogItemType>> {
        let sql = format!("SELECT tenant_id, {BLOG_COLS} FROM blog_item_type");
        sqlx::query_as::<_, BlogItemType>(AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .context("failed to list blog item types")
    }

    /// List the network's content types by plugin.
    pub async fn list_by_plugin(pool: &PgPool, plugin: &str) -> Result<Vec<Self>> {
        let sql = format!("SELECT {NETWORK_COLS} FROM item_type WHERE plugin = $1 ORDER BY label");
        sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(plugin)
            .fetch_all(pool)
            .await
            .context("failed to list item types by plugin")
    }

    /// Create a new content type, the request's blog's own on a blog's host.
    pub async fn create(pool: &PgPool, input: CreateItemType) -> Result<Self> {
        let sql = match crate::tenant_scope::blog_host_tenant() {
            Some(_) => format!(
                "INSERT INTO blog_item_type (type, label, description, has_title, title_label, plugin, settings, tenant_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING {BLOG_COLS}"
            ),
            None => format!(
                "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING {NETWORK_COLS}"
            ),
        };
        Self::bind_input(
            sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql)),
            input,
            crate::tenant_scope::blog_host_tenant(),
        )
        .fetch_one(pool)
        .await
        .context("failed to create item type")
    }

    fn bind_input<'q>(
        query: sqlx::query::QueryAs<
            'q,
            sqlx::Postgres,
            ItemType,
            <sqlx::Postgres as sqlx::Database>::Arguments,
        >,
        input: CreateItemType,
        blog: Option<Uuid>,
    ) -> sqlx::query::QueryAs<
        'q,
        sqlx::Postgres,
        ItemType,
        <sqlx::Postgres as sqlx::Database>::Arguments,
    > {
        let query = query
            .bind(input.type_name)
            .bind(input.label)
            .bind(input.description)
            .bind(input.has_title.unwrap_or(true))
            .bind(input.title_label)
            .bind(input.plugin)
            .bind(input.settings.unwrap_or(serde_json::json!({})));
        match blog {
            Some(blog) => query.bind(blog),
            None => query,
        }
    }

    /// Insert a content type unless a row with its machine name already exists.
    ///
    /// `None` means the name was taken and nothing was written. The database
    /// decides, not a cache, so a row another process wrote is refused too. On
    /// a blog's host a name the network holds, or the blog itself, is taken.
    pub async fn insert_if_absent(pool: &PgPool, input: CreateItemType) -> Result<Option<Self>> {
        let blog = crate::tenant_scope::blog_host_tenant();
        let sql = match blog {
            Some(_) => format!(
                "INSERT INTO blog_item_type (type, label, description, has_title, title_label, plugin, settings, tenant_id) \
                 SELECT $1, $2, $3, $4, $5, $6, $7, $8 \
                 WHERE NOT EXISTS (SELECT 1 FROM item_type WHERE type = $1) \
                 ON CONFLICT (tenant_id, type) DO NOTHING RETURNING {BLOG_COLS}"
            ),
            None => format!(
                "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7) \
                 ON CONFLICT (type) DO NOTHING RETURNING {NETWORK_COLS}"
            ),
        };
        let taken_by_blog = blog.is_none();
        let inserted = Self::bind_input(
            sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql)),
            input,
            blog,
        )
        .fetch_optional(pool)
        .await;
        match inserted {
            Ok(row) => Ok(row),
            // A network name a blog already owns is taken, as a blog's own
            // name is on the blog (`blog_item_type_no_shadow`).
            Err(sqlx::Error::Database(e))
                if taken_by_blog && e.code().as_deref() == Some("23505") =>
            {
                Ok(None)
            }
            Err(e) => Err(e).context("failed to insert item type"),
        }
    }

    /// Create or update a content type (upsert).
    ///
    /// On conflict this replaces the label, description and the whole
    /// `settings` column, `fields` included. Only for callers that mean to
    /// overwrite a definition: config import and
    /// [`ContentTypeRegistry::replace`](crate::content::ContentTypeRegistry::replace).
    /// Plugin registration does not: it keeps what an admin saved, through
    /// [`Self::upsert_plugin_declared`]. On a blog's host it writes the blog's
    /// own type, and fails for a name the network holds.
    pub async fn upsert(pool: &PgPool, input: CreateItemType) -> Result<Self> {
        let blog = crate::tenant_scope::blog_host_tenant();
        let sql = match blog {
            Some(_) => format!(
                "INSERT INTO blog_item_type (type, label, description, has_title, title_label, plugin, settings, tenant_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                 ON CONFLICT (tenant_id, type) DO UPDATE SET \
                    label = EXCLUDED.label, description = EXCLUDED.description, \
                    has_title = EXCLUDED.has_title, title_label = EXCLUDED.title_label, \
                    settings = EXCLUDED.settings \
                 RETURNING {BLOG_COLS}"
            ),
            None => format!(
                "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7) \
                 ON CONFLICT (type) DO UPDATE SET \
                    label = EXCLUDED.label, description = EXCLUDED.description, \
                    has_title = EXCLUDED.has_title, title_label = EXCLUDED.title_label, \
                    settings = EXCLUDED.settings \
                 RETURNING {NETWORK_COLS}"
            ),
        };
        Self::bind_input(
            sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql)),
            input,
            blog,
        )
        .fetch_one(pool)
        .await
        .context("failed to upsert item type")
    }

    /// Create or update a content type a plugin declares, in one statement.
    ///
    /// A plugin's types are the network's, whatever the scope. `input.settings`
    /// is bound as `$7` and must be the declaration's
    /// `{"fields": [...]}` object. A new row is written with it as given. On
    /// conflict, `merged_settings_sql` is the expression the existing row's
    /// `settings` becomes; it may read `item_type.settings` (the row as it
    /// stands) and `$7`, so the read and the write are one statement. Label and
    /// description come from the declaration; `title_label` is the declared
    /// one when the input carries it, otherwise the row's, otherwise "Title".
    /// `plugin` is left as the row has it.
    pub async fn upsert_plugin_declared(
        pool: &PgPool,
        input: CreateItemType,
        merged_settings_sql: &str,
    ) -> Result<Self> {
        let sql = format!(
            r#"
            INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings)
            VALUES ($1, $2, $3, $4, COALESCE($5, 'Title'), $6, $7::jsonb)
            ON CONFLICT (type) DO UPDATE SET
                label = EXCLUDED.label,
                description = EXCLUDED.description,
                has_title = EXCLUDED.has_title,
                title_label = COALESCE($5, item_type.title_label, 'Title'),
                settings = {merged_settings_sql}
            RETURNING {NETWORK_COLS}
            "#
        );
        let item_type = sqlx::query_as::<_, ItemType>(AssertSqlSafe(sql))
            .bind(&input.type_name)
            .bind(&input.label)
            .bind(&input.description)
            .bind(input.has_title.unwrap_or(true))
            .bind(&input.title_label)
            .bind(&input.plugin)
            .bind(input.settings.unwrap_or(serde_json::json!({"fields": []})))
            .fetch_one(pool)
            .await
            .context("failed to upsert plugin-declared item type")?;

        Ok(item_type)
    }

    /// Delete a content type: the request's blog's own on a blog's host (never
    /// a network type), the network's elsewhere.
    ///
    /// A network type's field permissions leave every role in the same
    /// transaction (B531).
    pub async fn delete(pool: &PgPool, type_name: &str) -> Result<bool> {
        let mut tx = pool.begin().await.context("failed to begin")?;
        let result = match crate::tenant_scope::blog_host_tenant() {
            Some(blog) => {
                sqlx::query("DELETE FROM blog_item_type WHERE tenant_id = $1 AND type = $2")
                    .bind(blog)
                    .bind(type_name)
                    .execute(&mut *tx)
                    .await
            }
            None => {
                let result = sqlx::query("DELETE FROM item_type WHERE type = $1")
                    .bind(type_name)
                    .execute(&mut *tx)
                    .await;
                if result.is_ok() {
                    crate::models::Role::revoke_field_permissions(&mut *tx, type_name, None)
                        .await?;
                }
                result
            }
        }
        .context("failed to delete item type")?;
        tx.commit().await.context("failed to commit")?;

        Ok(result.rows_affected() > 0)
    }

    /// Check if a content type exists for the request: the blog's own or the
    /// network's.
    pub async fn exists(pool: &PgPool, type_name: &str) -> Result<bool> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM item_type WHERE type = $1) \
             OR EXISTS(SELECT 1 FROM blog_item_type WHERE type = $1 AND tenant_id = $2)",
        )
        .bind(type_name)
        .bind(crate::tenant_scope::blog_host_tenant())
        .fetch_one(pool)
        .await
        .context("failed to check item type existence")?;

        Ok(exists)
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// The one-statement lookup selects exactly the columns the other reads
    /// do, from each table, so a column added to one list cannot be missed.
    #[test]
    fn the_visible_lookup_selects_the_shared_column_lists() {
        assert_eq!(
            FIND_VISIBLE_SQL,
            format!(
                "SELECT * FROM (SELECT TRUE AS own, {BLOG_COLS} FROM blog_item_type \
                 WHERE tenant_id = $1 AND type = $2 UNION ALL SELECT FALSE AS own, \
                 {NETWORK_COLS} FROM item_type WHERE type = $2) visible ORDER BY own DESC LIMIT 1"
            )
        );
    }

    #[test]
    fn create_item_type_input() {
        let input = CreateItemType {
            type_name: "blog".to_string(),
            label: "Blog Post".to_string(),
            description: Some("A blog article".to_string()),
            has_title: Some(true),
            title_label: Some("Title".to_string()),
            plugin: "trovato_blog".to_string(),
            settings: Some(serde_json::json!({"fields": []})),
        };

        assert_eq!(input.type_name, "blog");
        assert_eq!(input.label, "Blog Post");
    }
}
