//! Category models: categories and tags with hierarchical category system.
//!
//! Categories provide flexible classification with:
//! - Category: Named collections of tags (e.g., "Topics", "Regions")
//! - Tag: Individual category entries with labels and descriptions
//! - Hierarchy: DAG structure supporting multiple parents per tag

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

/// A category (collection of tags).
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Category {
    /// Machine name identifier.
    pub id: String,

    /// Human-readable label.
    pub label: String,

    /// Optional description.
    pub description: Option<String>,

    /// Hierarchy mode: 0=flat, 1=single parent, 2=multiple parents (DAG).
    pub hierarchy: i16,

    /// Sort weight.
    pub weight: i16,

    /// The kind of owner this vocabulary belongs to, as a plugin declared it
    /// (`[[vocabulary_owners]]` in its manifest); `None` for a site-wide
    /// vocabulary. Set together with `owner_id` or not at all (B108).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_type: Option<String>,

    /// The owning plugin's id for the one owner; `None` for a site-wide
    /// vocabulary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
}

impl Category {
    /// The owner, for an owned vocabulary.
    pub fn owner(&self) -> Option<(&str, &str)> {
        Some((self.owner_type.as_deref()?, self.owner_id.as_deref()?))
    }
}

/// A tag within a category.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Tag {
    /// Unique identifier (UUIDv7).
    pub id: Uuid,

    /// Category this tag belongs to.
    pub category_id: String,

    /// Human-readable label.
    pub label: String,

    /// Optional description.
    pub description: Option<String>,

    /// URL-friendly slug for route lookups (e.g. "rust", "ai-data").
    ///
    /// Used by gather route aliases to resolve path segments to tag UUIDs.
    /// Must be unique within a category when set.
    pub slug: Option<String>,

    /// Sort weight within its level.
    pub weight: i16,

    /// Unix timestamp when created.
    #[serde(default = "crate::models::unix_now")]
    pub created: i64,

    /// Unix timestamp when last changed.
    #[serde(default = "crate::models::unix_now")]
    pub changed: i64,
}

/// Tag hierarchy record (junction table for DAG).
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct TagHierarchy {
    /// Tag ID.
    pub tag_id: Uuid,

    /// Parent tag ID (NULL for root tags).
    pub parent_id: Option<Uuid>,
}

/// Tag with depth information (for tree queries).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagWithDepth {
    pub tag: Tag,
    pub depth: i32,
}

/// Tree node for hierarchical display.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagTreeNode {
    pub tag: Tag,
    pub depth: i32,
    pub children: Vec<TagTreeNode>,
}

/// Input for creating a category.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateCategory {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub hierarchy: Option<i16>,
    pub weight: Option<i16>,
}

/// Input for updating a category.
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateCategory {
    pub label: Option<String>,
    pub description: Option<String>,
    pub hierarchy: Option<i16>,
    pub weight: Option<i16>,
}

/// Input for creating a tag.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateTag {
    pub category_id: String,
    pub label: String,
    pub description: Option<String>,
    pub slug: Option<String>,
    pub weight: Option<i16>,
    pub parent_ids: Option<Vec<Uuid>>,
}

/// Input for updating a tag.
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateTag {
    pub label: Option<String>,
    pub description: Option<String>,
    pub slug: Option<String>,
    pub weight: Option<i16>,
}

impl Category {
    /// Find a category by ID.
    pub async fn find_by_id(pool: &PgPool, id: &str) -> Result<Option<Self>> {
        // Another site's vocabulary does not exist here; the network's are
        // every site's.
        let category = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, label, description, hierarchy, weight, owner_type, owner_id \
             FROM category WHERE id = $1{}",
            crate::tenant_scope::sql_filter_shared("tenant_id")
        )))
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch category")?;

        Ok(category)
    }

    /// List all categories ordered by weight.
    pub async fn list(pool: &PgPool) -> Result<Vec<Self>> {
        let categories = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, label, description, hierarchy, weight, owner_type, owner_id \
             FROM category WHERE 1=1{} ORDER BY weight, label",
            crate::tenant_scope::sql_filter_shared("tenant_id")
        )))
        .fetch_all(pool)
        .await
        .context("failed to list categories")?;

        Ok(categories)
    }

    /// Create a new category.
    pub async fn create(pool: &PgPool, input: CreateCategory) -> Result<Self> {
        sqlx::query(
            r#"
            INSERT INTO category (id, label, description, hierarchy, weight, tenant_id)
            VALUES ($1, $2, $3, $4, $5, $6)
            "#,
        )
        .bind(&input.id)
        .bind(&input.label)
        .bind(&input.description)
        .bind(input.hierarchy.unwrap_or(0))
        .bind(input.weight.unwrap_or(0))
        .bind(crate::tenant_scope::write_tenant())
        .execute(pool)
        .await
        .context("failed to create category")?;

        Self::find_by_id(pool, &input.id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("failed to fetch created category"))
    }

    /// Update a category.
    pub async fn update(pool: &PgPool, id: &str, input: UpdateCategory) -> Result<Option<Self>> {
        let Some(current) = Self::find_by_id(pool, id).await? else {
            return Ok(None);
        };

        let label = input.label.unwrap_or(current.label);
        let description = input.description.or(current.description);
        let hierarchy = input.hierarchy.unwrap_or(current.hierarchy);
        let weight = input.weight.unwrap_or(current.weight);

        let updated = sqlx::query(AssertSqlSafe(format!(
            r#"
            UPDATE category
            SET label = $1, description = $2, hierarchy = $3, weight = $4
            WHERE id = $5{}
            "#,
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(&label)
        .bind(&description)
        .bind(hierarchy)
        .bind(weight)
        .bind(id)
        .execute(pool)
        .await
        .context("failed to update category")?;
        // A shared vocabulary reads on a site host but is the network's to
        // change: nothing was updated, so nothing is reported as updated.
        if updated.rows_affected() == 0 {
            return Ok(None);
        }

        Self::find_by_id(pool, id).await
    }

    /// Delete a category (cascades to tags).
    pub async fn delete(pool: &PgPool, id: &str) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM category WHERE id = $1{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .execute(pool)
        .await
        .context("failed to delete category")?;

        Ok(result.rows_affected() > 0)
    }

    /// Every distinct `(owner_type, owner_id)` that owns a vocabulary.
    pub async fn owners(pool: &PgPool) -> Result<Vec<(String, String)>> {
        sqlx::query_as::<_, (String, String)>(AssertSqlSafe(format!(
            "SELECT DISTINCT owner_type, owner_id FROM category \
             WHERE owner_type IS NOT NULL AND owner_id IS NOT NULL{}",
            crate::tenant_scope::sql_filter_shared("tenant_id")
        )))
        .fetch_all(pool)
        .await
        .context("failed to list vocabulary owners")
    }

    /// The site-wide vocabularies and those of the owners named by the
    /// parallel arrays `owner_types` / `owner_ids`, in [`Self::list`]'s order.
    pub async fn list_visible(
        pool: &PgPool,
        owner_types: &[String],
        owner_ids: &[String],
    ) -> Result<Vec<Self>> {
        sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, label, description, hierarchy, weight, owner_type, owner_id \
             FROM category \
             WHERE (owner_type IS NULL \
                OR (owner_type, owner_id) IN \
                   (SELECT * FROM unnest($1::text[], $2::text[]))){} \
             ORDER BY weight, label",
            crate::tenant_scope::sql_filter_shared("tenant_id")
        )))
        .bind(owner_types)
        .bind(owner_ids)
        .fetch_all(pool)
        .await
        .context("failed to list visible categories")
    }

    /// Every vocabulary `owner_type` / `owner_id` owns, ordered by weight.
    pub async fn list_owned(pool: &PgPool, owner_type: &str, owner_id: &str) -> Result<Vec<Self>> {
        sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, label, description, hierarchy, weight, owner_type, owner_id \
             FROM category WHERE owner_type = $1 AND owner_id = $2{} ORDER BY weight, label",
            crate::tenant_scope::sql_filter_shared("tenant_id")
        )))
        .bind(owner_type)
        .bind(owner_id)
        .fetch_all(pool)
        .await
        .context("failed to list owned categories")
    }

    /// Give a vocabulary an owner, or make it site-wide with `None`.
    pub async fn set_owner(pool: &PgPool, id: &str, owner: Option<(&str, &str)>) -> Result<()> {
        let (owner_type, owner_id) = owner.unzip();
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE category SET owner_type = $1, owner_id = $2 WHERE id = $3{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(owner_type)
        .bind(owner_id)
        .bind(id)
        .execute(pool)
        .await
        .context("failed to set category owner")?;
        Ok(())
    }

    /// Check if a category exists.
    pub async fn exists(pool: &PgPool, id: &str) -> Result<bool> {
        let exists: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM category WHERE id = $1{})",
            crate::tenant_scope::sql_filter_shared("tenant_id")
        )))
        .bind(id)
        .fetch_one(pool)
        .await
        .context("failed to check category existence")?;

        Ok(exists)
    }
}

impl Tag {
    /// Which tags the current request's site sees, as an `AND` condition on
    /// `category_tag` columns under `prefix` (`""` or `"t."`): its own tags,
    /// and the workflow stages (tags of the `stages` category), which every
    /// site shares (hosted tenancy part 2). Empty outside a `host` request.
    fn sql_filter(prefix: &str) -> String {
        crate::tenant_scope::sql_filter_tag(prefix)
    }

    /// A slug for `label` that no tag of `category_id` has yet, or `None` when
    /// the label slugifies to nothing. One query for the taken slugs.
    async fn free_slug(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        category_id: &str,
        label: &str,
    ) -> Result<Option<String>> {
        let mut base = crate::services::pathauto::slugify(label);
        if base.len() > 120 {
            base.truncate(120);
            base = base.trim_end_matches('-').to_string();
        }
        if base.is_empty() {
            return Ok(None);
        }
        let taken: Vec<String> = sqlx::query_scalar(
            "SELECT slug FROM category_tag WHERE category_id = $1 \
             AND (slug = $2 OR slug LIKE $2 || '-%')",
        )
        .bind(category_id)
        .bind(&base)
        .fetch_all(&mut **tx)
        .await
        .context("failed to read the slugs a category has")?;
        if !taken.contains(&base) {
            return Ok(Some(base));
        }
        let free = (1..)
            .map(|n| format!("{base}-{n}"))
            .find(|candidate| !taken.contains(candidate));
        Ok(free)
    }

    /// Find a tag by ID.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        // Another site's tag does not exist in this request's site.
        let tag = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, category_id, label, description, slug, weight, created, changed FROM category_tag WHERE id = $1{}",
            Self::sql_filter("")
        )))
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch tag")?;

        Ok(tag)
    }

    /// Find every tag in `ids`, in one query. Ids that name no tag are
    /// skipped; the order is the database's.
    pub async fn find_by_ids(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<Self>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, category_id, label, description, slug, weight, created, changed \
             FROM category_tag WHERE id = ANY($1){}",
            Self::sql_filter("")
        )))
        .bind(ids)
        .fetch_all(pool)
        .await
        .context("failed to fetch tags")
    }

    /// The tags of `category_id` with one of these ids, slugs or labels, by
    /// label. A label matches whatever its case. One query.
    pub async fn find_named(
        pool: &PgPool,
        category_id: &str,
        ids: &[Uuid],
        slugs: &[String],
        labels: &[String],
    ) -> Result<Vec<Self>> {
        if ids.is_empty() && slugs.is_empty() && labels.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, category_id, label, description, slug, weight, created, changed \
             FROM category_tag WHERE category_id = $1 \
               AND (id = ANY($2) OR slug = ANY($3) \
                    OR lower(label) IN (SELECT lower(l) FROM unnest($4::text[]) AS l)){} \
             ORDER BY label, id",
            Self::sql_filter("")
        )))
        .bind(category_id)
        .bind(ids)
        .bind(slugs)
        .bind(labels)
        .fetch_all(pool)
        .await
        .context("failed to find tags by name")
    }

    /// Find a tag by slug within a category.
    ///
    /// Uses the partial unique index `idx_category_tag_category_slug` for lookups.
    pub async fn find_by_slug(
        pool: &PgPool,
        category_id: &str,
        slug: &str,
    ) -> Result<Option<Self>> {
        let tag = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, category_id, label, description, slug, weight, created, changed \
             FROM category_tag WHERE category_id = $1 AND slug = $2{}",
            Self::sql_filter("")
        )))
        .bind(category_id)
        .bind(slug)
        .fetch_optional(pool)
        .await
        .context("failed to fetch tag by slug")?;

        Ok(tag)
    }

    /// List all tags in a category ordered by weight.
    pub async fn list_by_category(pool: &PgPool, category_id: &str) -> Result<Vec<Self>> {
        let tags = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, category_id, label, description, slug, weight, created, changed FROM category_tag WHERE category_id = $1{} ORDER BY weight, label",
            Self::sql_filter("")
        )))
        .bind(category_id)
        .fetch_all(pool)
        .await
        .context("failed to list tags")?;

        Ok(tags)
    }

    /// List all tags in a category with hierarchy depth, ordered for display.
    ///
    /// Returns tags in DFS pre-order so each parent immediately precedes its
    /// children — suitable for a `<select>` with indented options. Tags with
    /// no hierarchy entry (flat categories) are included at depth 0.
    ///
    /// For DAG vocabularies where a tag has multiple parents, the tag is
    /// shown once at its shallowest position.
    pub async fn list_with_depth(pool: &PgPool, category_id: &str) -> Result<Vec<TagWithDepth>> {
        #[derive(sqlx::FromRow)]
        struct Row {
            id: Uuid,
            category_id: String,
            label: String,
            description: Option<String>,
            slug: Option<String>,
            weight: i16,
            created: i64,
            changed: i64,
            depth: i32,
        }

        let rows = sqlx::query_as::<_, Row>(AssertSqlSafe(format!(
            r#"
            WITH RECURSIVE tree AS (
                -- Base case: root tags (parent_id IS NULL) or flat tags (no
                -- hierarchy row). LEFT JOIN ensures flat tags are included at
                -- depth 0 rather than silently dropped.
                SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight,
                       t.created, t.changed, 0 AS depth,
                       -- sort_path encodes the full ancestry as a text array so
                       -- siblings stay grouped under their parent (DFS pre-order).
                       ARRAY[lpad((t.weight::int + 32768)::text, 5, '0') || t.label] AS sort_path
                FROM category_tag t
                LEFT JOIN category_tag_hierarchy h ON t.id = h.tag_id
                WHERE t.category_id = $1 AND h.parent_id IS NULL{tenant}

                UNION ALL

                -- Recursive case: children of already-visited nodes
                SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight,
                       t.created, t.changed, tr.depth + 1,
                       tr.sort_path || (lpad((t.weight::int + 32768)::text, 5, '0') || t.label)
                FROM category_tag t
                INNER JOIN category_tag_hierarchy h ON t.id = h.tag_id
                INNER JOIN tree tr ON h.parent_id = tr.id
                WHERE t.category_id = $1{tenant}
            ),
            primary_occ AS (
                -- For DAGs: keep each tag once at its shallowest (first) path.
                SELECT DISTINCT ON (id) *
                FROM tree
                ORDER BY id, sort_path
            )
            SELECT id, category_id, label, description, slug, weight, created, changed, depth
            FROM primary_occ
            ORDER BY sort_path
            "#,
            tenant = Self::sql_filter("t.")
        )))
        .bind(category_id)
        .fetch_all(pool)
        .await
        .context("failed to list tags with depth")?;

        Ok(rows
            .into_iter()
            .map(|r| TagWithDepth {
                tag: Tag {
                    id: r.id,
                    category_id: r.category_id,
                    label: r.label,
                    description: r.description,
                    slug: r.slug,
                    weight: r.weight,
                    created: r.created,
                    changed: r.changed,
                },
                depth: r.depth,
            })
            .collect())
    }

    /// Create a new tag.
    ///
    /// A tag created without a slug gets one from its label (B161), unique in
    /// its category (`pv2-term`, then `pv2-term-1`, ...): the slug is the
    /// address of the tag's page (`/category/tags/pv2-term`, through a gather
    /// route's `tag_category` segment), so a tag added in the admin has a page
    /// at once, as Drupal's pathauto gave a new term an alias. A label with
    /// nothing a slug can carry gets none, as before.
    pub async fn create(pool: &PgPool, mut input: CreateTag) -> Result<Self> {
        let now = chrono::Utc::now().timestamp();
        let id = Uuid::now_v7();

        // The workflow stages are the network's (hosted tenancy part 2).
        if input.category_id == "stages" && crate::tenant_scope::on_site_host() {
            anyhow::bail!("stages are changed on the main site only");
        }

        let mut tx = pool.begin().await.context("failed to start transaction")?;

        if input.slug.as_deref().is_none_or(str::is_empty) {
            input.slug = Self::free_slug(&mut tx, &input.category_id, &input.label).await?;
        }

        // Insert tag
        // Only into a vocabulary this request's site sees: its own or the
        // network's (hosted tenancy part 2); no row otherwise.
        let inserted = sqlx::query(AssertSqlSafe(format!(
            r#"
            INSERT INTO category_tag (id, category_id, label, description, slug, weight, created, changed, tenant_id)
            SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9
            WHERE EXISTS (SELECT 1 FROM category WHERE id = $2{})
            "#,
            crate::tenant_scope::sql_filter_shared("tenant_id")
        )))
        .bind(id)
        .bind(&input.category_id)
        .bind(&input.label)
        .bind(&input.description)
        .bind(&input.slug)
        .bind(input.weight.unwrap_or(0))
        .bind(now)
        .bind(now)
        .bind(crate::tenant_scope::write_tenant())
        .execute(&mut *tx)
        .await
        .context("failed to insert tag")?;
        if inserted.rows_affected() == 0 {
            anyhow::bail!("category not found: {}", input.category_id);
        }

        // Insert hierarchy entries
        if let Some(ref parent_ids) = input.parent_ids {
            if parent_ids.is_empty() {
                // Root tag - insert with NULL parent
                sqlx::query(
                    "INSERT INTO category_tag_hierarchy (tag_id, parent_id, tenant_id) \
                     SELECT $1, NULL, tenant_id FROM category_tag WHERE id = $1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await
                .context("failed to insert root hierarchy")?;
            } else {
                // Insert parent relationships
                for parent_id in parent_ids {
                    Self::insert_parent(&mut tx, id, *parent_id, "").await?;
                }
            }
        } else {
            // No parents specified - make it a root tag
            sqlx::query(
                "INSERT INTO category_tag_hierarchy (tag_id, parent_id, tenant_id) \
                     SELECT $1, NULL, tenant_id FROM category_tag WHERE id = $1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .context("failed to insert root hierarchy")?;
        }

        tx.commit().await.context("failed to commit transaction")?;

        Self::find_by_id(pool, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("failed to fetch created tag"))
    }

    /// Update a tag.
    pub async fn update(pool: &PgPool, id: Uuid, input: UpdateTag) -> Result<Option<Self>> {
        let now = chrono::Utc::now().timestamp();

        let Some(current) = Self::find_by_id(pool, id).await? else {
            return Ok(None);
        };

        let label = input.label.unwrap_or(current.label);
        let description = input.description.or(current.description);
        // Empty string clears the slug; None keeps the current value.
        let slug = match input.slug {
            Some(s) if s.is_empty() => None,
            Some(s) => Some(s),
            None => current.slug,
        };
        let weight = input.weight.unwrap_or(current.weight);

        let updated = sqlx::query(AssertSqlSafe(format!(
            r#"
            UPDATE category_tag
            SET label = $1, description = $2, slug = $3, weight = $4, changed = $5
            WHERE id = $6{}
            "#,
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(&label)
        .bind(&description)
        .bind(&slug)
        .bind(weight)
        .bind(now)
        .bind(id)
        .execute(pool)
        .await
        .context("failed to update tag")?;
        // A workflow stage reads on a site host but is the network's to
        // change: nothing was updated, so nothing is reported as updated.
        if updated.rows_affected() == 0 {
            return Ok(None);
        }

        Self::find_by_id(pool, id).await
    }

    /// Delete a tag (cascades hierarchy).
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM category_tag WHERE id = $1{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .execute(pool)
        .await
        .context("failed to delete tag")?;

        Ok(result.rows_affected() > 0)
    }

    /// Get direct parents of a tag.
    pub async fn get_parents(pool: &PgPool, id: Uuid) -> Result<Vec<Self>> {
        let parents = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            r#"
            SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed
            FROM category_tag t
            INNER JOIN category_tag_hierarchy h ON t.id = h.parent_id
            WHERE h.tag_id = $1{}
            ORDER BY t.weight, t.label
            "#,
            Self::sql_filter("t.")
        )))
        .bind(id)
        .fetch_all(pool)
        .await
        .context("failed to fetch parents")?;

        Ok(parents)
    }

    /// Get direct children of a tag.
    pub async fn get_children(pool: &PgPool, id: Uuid) -> Result<Vec<Self>> {
        let children = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            r#"
            SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed
            FROM category_tag t
            INNER JOIN category_tag_hierarchy h ON t.id = h.tag_id
            WHERE h.parent_id = $1{}
            ORDER BY t.weight, t.label
            "#,
            Self::sql_filter("t.")
        )))
        .bind(id)
        .fetch_all(pool)
        .await
        .context("failed to fetch children")?;

        Ok(children)
    }

    /// Get root tags in a category (tags with no parents).
    pub async fn get_roots(pool: &PgPool, category_id: &str) -> Result<Vec<Self>> {
        let roots = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            r#"
            SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed
            FROM category_tag t
            INNER JOIN category_tag_hierarchy h ON t.id = h.tag_id
            WHERE t.category_id = $1 AND h.parent_id IS NULL{}
            ORDER BY t.weight, t.label
            "#,
            Self::sql_filter("t.")
        )))
        .bind(category_id)
        .fetch_all(pool)
        .await
        .context("failed to fetch root tags")?;

        Ok(roots)
    }

    /// Get all ancestors of a tag using recursive CTE, root first.
    pub async fn get_ancestors(pool: &PgPool, id: Uuid) -> Result<Vec<TagWithDepth>> {
        Ok(Self::get_ancestors_of(pool, &[id])
            .await?
            .remove(&id)
            .unwrap_or_default())
    }

    /// The ancestors of every tag in `ids`, keyed by that tag, each list root
    /// first (`depth` counts up from the tag's direct parents), in one
    /// recursive query for the whole set. A root tag, or an id naming no tag,
    /// has no entry.
    pub async fn get_ancestors_of(
        pool: &PgPool,
        ids: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, Vec<TagWithDepth>>> {
        #[derive(sqlx::FromRow)]
        struct AncestorRow {
            origin: Uuid,
            id: Uuid,
            category_id: String,
            label: String,
            description: Option<String>,
            slug: Option<String>,
            weight: i16,
            created: i64,
            changed: i64,
            depth: i32,
        }

        let mut ancestors: std::collections::HashMap<Uuid, Vec<TagWithDepth>> =
            std::collections::HashMap::new();
        if ids.is_empty() {
            return Ok(ancestors);
        }

        let rows = sqlx::query_as::<_, AncestorRow>(AssertSqlSafe(format!(
            r#"
            WITH RECURSIVE ancestors AS (
                -- Base case: direct parents of each tag in the set
                SELECT h.tag_id AS origin, t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed, 1 as depth
                FROM category_tag t
                INNER JOIN category_tag_hierarchy h ON t.id = h.parent_id
                WHERE h.tag_id = ANY($1) AND h.parent_id IS NOT NULL{tenant}

                UNION ALL

                -- Recursive case: parents of parents
                SELECT a.origin, t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed, a.depth + 1
                FROM category_tag t
                INNER JOIN category_tag_hierarchy h ON t.id = h.parent_id
                INNER JOIN ancestors a ON h.tag_id = a.id
                WHERE h.parent_id IS NOT NULL{tenant}
            )
            SELECT DISTINCT origin, id, category_id, label, description, slug, weight, created, changed, depth
            FROM ancestors
            ORDER BY origin, depth DESC, weight, label
            "#,
            tenant = Self::sql_filter("t.")
        )))
        .bind(ids)
        .fetch_all(pool)
        .await
        .context("failed to fetch ancestors")?;

        for r in rows {
            ancestors.entry(r.origin).or_default().push(TagWithDepth {
                tag: Tag {
                    id: r.id,
                    category_id: r.category_id,
                    label: r.label,
                    description: r.description,
                    slug: r.slug,
                    weight: r.weight,
                    created: r.created,
                    changed: r.changed,
                },
                depth: r.depth,
            });
        }
        Ok(ancestors)
    }

    /// Get all descendants of a tag using recursive CTE.
    pub async fn get_descendants(pool: &PgPool, id: Uuid) -> Result<Vec<TagWithDepth>> {
        #[derive(sqlx::FromRow)]
        struct DescendantRow {
            id: Uuid,
            category_id: String,
            label: String,
            description: Option<String>,
            slug: Option<String>,
            weight: i16,
            created: i64,
            changed: i64,
            depth: i32,
        }

        let rows = sqlx::query_as::<_, DescendantRow>(AssertSqlSafe(format!(
            r#"
            WITH RECURSIVE descendants AS (
                -- Base case: direct children
                SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed, 1 as depth
                FROM category_tag t
                INNER JOIN category_tag_hierarchy h ON t.id = h.tag_id
                WHERE h.parent_id = $1{tenant}

                UNION ALL

                -- Recursive case: children of children
                SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed, d.depth + 1
                FROM category_tag t
                INNER JOIN category_tag_hierarchy h ON t.id = h.tag_id
                INNER JOIN descendants d ON h.parent_id = d.id{tenant}
            )
            SELECT DISTINCT id, category_id, label, description, slug, weight, created, changed, depth
            FROM descendants
            ORDER BY depth, weight, label
            "#,
            tenant = Self::sql_filter("t.")
        )))
        .bind(id)
        .fetch_all(pool)
        .await
        .context("failed to fetch descendants")?;

        Ok(rows
            .into_iter()
            .map(|r| TagWithDepth {
                tag: Tag {
                    id: r.id,
                    category_id: r.category_id,
                    label: r.label,
                    description: r.description,
                    slug: r.slug,
                    weight: r.weight,
                    created: r.created,
                    changed: r.changed,
                },
                depth: r.depth,
            })
            .collect())
    }

    /// Get tag IDs of a tag and all its descendants (for category filtering).
    ///
    /// In a `host` mode request only tags the request's site sees are
    /// expanded: another site's tag yields nothing, and the walk never
    /// follows into another site's tree. Outside one the statement is as it
    /// was.
    pub async fn get_tag_and_descendant_ids(pool: &PgPool, id: Uuid) -> Result<Vec<Uuid>> {
        let (seen, joined) = if crate::tenant_scope::tenant().is_some() {
            (
                format!(
                    " WHERE EXISTS (SELECT 1 FROM category_tag WHERE id = $1{})",
                    Self::sql_filter("")
                ),
                format!(
                    " INNER JOIN category_tag t ON t.id = h.tag_id{}",
                    Self::sql_filter("t.")
                ),
            )
        } else {
            (String::new(), String::new())
        };
        let ids: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(format!(
            r#"
            WITH RECURSIVE descendants AS (
                -- Base case: the tag itself
                SELECT $1::uuid as id{seen}

                UNION ALL

                -- Recursive case: children
                SELECT h.tag_id
                FROM category_tag_hierarchy h
                INNER JOIN descendants d ON h.parent_id = d.id{joined}
            )
            SELECT id FROM descendants
            "#
        )))
        .bind(id)
        .fetch_all(pool)
        .await
        .context("failed to fetch tag and descendant ids")?;

        Ok(ids)
    }

    /// Lock in that tag `id` is one the request's site may re-parent: it
    /// exists and is the site's own (a workflow stage, which every site sees,
    /// is the network's to change). Outside a `host` request: that it exists.
    async fn require_own_tag(tx: &mut sqlx::PgConnection, id: Uuid) -> Result<()> {
        let own: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT 1 FROM category_tag WHERE id = $1{})",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .context("failed to check the tag")?;
        if !own {
            anyhow::bail!("tag not found: {id}");
        }
        Ok(())
    }

    /// Link tag `id` under `parent_id` in `tx`, refusing a parent that does
    /// not exist or belongs to another site than the tag, so the caller's
    /// transaction rolls back rather than leave the tag with fewer parents
    /// than asked.
    async fn insert_parent(
        tx: &mut sqlx::PgConnection,
        id: Uuid,
        parent_id: Uuid,
        on_conflict: &str,
    ) -> Result<()> {
        let linked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM category_tag t \
             JOIN category_tag p ON p.id = $2 AND p.tenant_id = t.tenant_id WHERE t.id = $1)",
        )
        .bind(id)
        .bind(parent_id)
        .fetch_one(&mut *tx)
        .await
        .context("failed to check the parent tag")?;
        if !linked {
            anyhow::bail!("parent tag not found: {parent_id}");
        }
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO category_tag_hierarchy (tag_id, parent_id, tenant_id) \
             SELECT t.id, p.id, t.tenant_id FROM category_tag t \
             JOIN category_tag p ON p.id = $2 AND p.tenant_id = t.tenant_id WHERE t.id = $1{on_conflict}"
        )))
        .bind(id)
        .bind(parent_id)
        .execute(&mut *tx)
        .await
        .context("failed to insert hierarchy")?;
        Ok(())
    }

    /// Set the parents of a tag (replaces existing parents).
    pub async fn set_parents(pool: &PgPool, id: Uuid, parent_ids: &[Uuid]) -> Result<()> {
        let mut tx = pool.begin().await.context("failed to start transaction")?;
        Self::require_own_tag(&mut tx, id).await?;

        // Remove existing hierarchy entries
        sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM category_tag_hierarchy WHERE tag_id = $1{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .execute(&mut *tx)
        .await
        .context("failed to delete existing hierarchy")?;

        // Insert new hierarchy entries
        if parent_ids.is_empty() {
            // Root tag
            sqlx::query(
                "INSERT INTO category_tag_hierarchy (tag_id, parent_id, tenant_id) \
                     SELECT $1, NULL, tenant_id FROM category_tag WHERE id = $1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .context("failed to insert root hierarchy")?;
        } else {
            for parent_id in parent_ids {
                Self::insert_parent(&mut tx, id, *parent_id, "").await?;
            }
        }

        // Update changed timestamp
        let now = chrono::Utc::now().timestamp();
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE category_tag SET changed = $1 WHERE id = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await
        .context("failed to update tag timestamp")?;

        tx.commit().await.context("failed to commit transaction")?;

        Ok(())
    }

    /// Add a parent to a tag.
    pub async fn add_parent(pool: &PgPool, id: Uuid, parent_id: Uuid) -> Result<()> {
        let mut tx = pool.begin().await.context("failed to start transaction")?;
        Self::require_own_tag(&mut tx, id).await?;

        // Remove NULL parent if this was a root tag
        sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM category_tag_hierarchy WHERE tag_id = $1 AND parent_id IS NULL{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .execute(&mut *tx)
        .await
        .context("failed to remove root status")?;

        // Insert new parent
        Self::insert_parent(&mut tx, id, parent_id, " ON CONFLICT DO NOTHING").await?;

        // Update changed timestamp
        let now = chrono::Utc::now().timestamp();
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE category_tag SET changed = $1 WHERE id = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await
        .context("failed to update tag timestamp")?;

        tx.commit().await.context("failed to commit transaction")?;

        Ok(())
    }

    /// Remove a parent from a tag.
    pub async fn remove_parent(pool: &PgPool, id: Uuid, parent_id: Uuid) -> Result<()> {
        let mut tx = pool.begin().await.context("failed to start transaction")?;
        Self::require_own_tag(&mut tx, id).await?;

        // Remove the parent
        sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM category_tag_hierarchy WHERE tag_id = $1 AND parent_id = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(id)
        .bind(parent_id)
        .execute(&mut *tx)
        .await
        .context("failed to remove parent")?;

        // Check if tag has any remaining parents
        let has_parents: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM category_tag_hierarchy WHERE tag_id = $1 AND parent_id IS NOT NULL)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .context("failed to check for remaining parents")?;

        // If no parents remain, make it a root tag
        if !has_parents {
            sqlx::query(
                "INSERT INTO category_tag_hierarchy (tag_id, parent_id, tenant_id) \
                     SELECT $1, NULL, tenant_id FROM category_tag WHERE id = $1 ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .context("failed to make tag root")?;
        }

        // Update changed timestamp
        let now = chrono::Utc::now().timestamp();
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE category_tag SET changed = $1 WHERE id = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await
        .context("failed to update tag timestamp")?;

        tx.commit().await.context("failed to commit transaction")?;

        Ok(())
    }

    /// Count tags in a category.
    pub async fn count_by_category(pool: &PgPool, category_id: &str) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM category_tag WHERE category_id = $1{}",
            Self::sql_filter("")
        )))
        .bind(category_id)
        .fetch_one(pool)
        .await
        .context("failed to count tags")?;

        Ok(count)
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn category_hierarchy_modes() {
        let flat = Category {
            id: "tags".to_string(),
            label: "Tags".to_string(),
            description: None,
            hierarchy: 0,
            weight: 0,
            owner_type: None,
            owner_id: None,
        };
        assert_eq!(flat.hierarchy, 0);

        let dag = Category {
            id: "topics".to_string(),
            label: "Topics".to_string(),
            description: Some("Hierarchical topics".to_string()),
            hierarchy: 2,
            weight: 0,
            owner_type: None,
            owner_id: None,
        };
        assert_eq!(dag.hierarchy, 2);
    }

    #[test]
    fn tag_serialization() {
        let tag = Tag {
            id: Uuid::nil(),
            category_id: "tags".to_string(),
            label: "Rust".to_string(),
            description: Some("Rust programming language".to_string()),
            slug: Some("rust".to_string()),
            weight: 0,
            created: 1000,
            changed: 1000,
        };

        let json = serde_json::to_string(&tag).unwrap();
        assert!(json.contains("Rust"));

        let parsed: Tag = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.label, "Rust");
    }

    #[test]
    fn tag_with_depth() {
        let tag = Tag {
            id: Uuid::nil(),
            category_id: "topics".to_string(),
            label: "Programming".to_string(),
            description: None,
            slug: None,
            weight: 0,
            created: 1000,
            changed: 1000,
        };

        let with_depth = TagWithDepth { tag, depth: 2 };
        assert_eq!(with_depth.depth, 2);
        assert_eq!(with_depth.tag.label, "Programming");
    }

    #[test]
    fn create_category_input() {
        let input = CreateCategory {
            id: "tags".to_string(),
            label: "Tags".to_string(),
            description: Some("Content tags".to_string()),
            hierarchy: Some(0),
            weight: None,
        };

        assert_eq!(input.id, "tags");
        assert_eq!(input.hierarchy, Some(0));
    }

    #[test]
    fn create_tag_input() {
        let input = CreateTag {
            category_id: "topics".to_string(),
            label: "Technology".to_string(),
            description: None,
            slug: Some("technology".to_string()),
            weight: Some(10),
            parent_ids: Some(vec![Uuid::nil()]),
        };

        assert_eq!(input.category_id, "topics");
        assert_eq!(input.parent_ids.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn update_tag_slug_semantics() {
        // Some(non-empty) → sets the slug
        let input = UpdateTag {
            label: None,
            description: None,
            slug: Some("new-slug".to_string()),
            weight: None,
        };
        assert_eq!(input.slug, Some("new-slug".to_string()));

        // Some("") → signal to clear the slug (handled in Tag::update)
        let clear = UpdateTag {
            label: None,
            description: None,
            slug: Some(String::new()),
            weight: None,
        };
        assert_eq!(clear.slug, Some(String::new()));

        // None → keep current value (handled in Tag::update)
        let keep = UpdateTag {
            label: None,
            description: None,
            slug: None,
            weight: None,
        };
        assert!(keep.slug.is_none());
    }
}
