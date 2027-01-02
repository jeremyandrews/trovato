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

use crate::content::tag_kind::{ParentChange, TagDelete};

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

/// Why a category is not made or changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CategoryRefused {
    /// The site has a category of this machine name.
    Exists(String),
    /// The category of the workflow stages, on a site's own host: the stages are
    /// made and changed on their own screen, by a holder of `administer site stages`.
    Stages,
    /// Its tag type cannot change while it has tags: a tag keeps the type it was
    /// made with, and its form and its checks would follow another.
    HasTags {
        /// The category.
        id: String,
        /// The tag type it has.
        has: String,
        /// The one it was to take.
        wanted: String,
    },
}

impl CategoryRefused {
    /// [`Self::Stages`] when `id` is the stages' category and this request is on
    /// a site's own host.
    ///
    /// # Errors
    ///
    /// That refusal.
    pub fn if_stages_of_a_site(id: &str) -> Result<(), Self> {
        if id == "stages" && crate::tenant_scope::on_site_host() {
            return Err(Self::Stages);
        }
        Ok(())
    }

    /// What the insert of the category `id` answers for `e`: [`Self::Exists`] when
    /// the site got one of the name meanwhile.
    pub(crate) fn on_insert(e: sqlx::Error, id: &str) -> anyhow::Error {
        let taken = e
            .as_database_error()
            .is_some_and(|d| d.constraint() == Some("category_pkey"));
        if taken {
            Self::Exists(id.to_string()).into()
        } else {
            anyhow::Error::new(e).context("failed to create category")
        }
    }
}

impl std::fmt::Display for CategoryRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exists(id) => write!(f, "A category with ID '{id}' already exists."),
            Self::Stages => write!(
                f,
                "This category holds the workflow stages: they are changed on the Stages page, \
                 and the category itself stays as it is."
            ),
            Self::HasTags { id, has, wanted } => write!(
                f,
                "The category '{id}' has tags of the tag type '{has}', and a tag keeps its type: \
                 the category cannot take the tag type '{wanted}' while it has tags. Delete its \
                 tags first, or keep the tag type '{has}'."
            ),
        }
    }
}

impl std::error::Error for CategoryRefused {}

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
    /// Unique within its site's category when set.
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
    /// The category `id` of this request's site, of the main site outside a
    /// request.
    pub async fn find_by_id(pool: &PgPool, id: &str) -> Result<Option<Self>> {
        // Another site's category of the name is another category.
        let category = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, label, description, hierarchy, weight, owner_type, owner_id \
             FROM category WHERE id = $1{}",
            crate::tenant_scope::sql_filter_tenant_strict("tenant_id")
        )))
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch category")?;

        Ok(category)
    }

    /// The category of the tag item `tag`, on the tag's own site; `None` for a
    /// tag this request's site does not have.
    pub(crate) async fn of_tag(pool: &PgPool, tag: Uuid) -> Result<Option<Self>> {
        sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT c.id, c.label, c.description, c.hierarchy, c.weight, c.owner_type, c.owner_id \
             FROM item i JOIN category c ON c.id = i.category_id AND c.tenant_id = i.tenant_id \
             WHERE i.id = $1{}",
            crate::tenant_scope::sql_filter("i.tenant_id")
        )))
        .bind(tag)
        .fetch_optional(pool)
        .await
        .context("failed to fetch a tag's category")
    }

    /// The categories of this request's site by weight, of the main site outside
    /// a request.
    pub async fn list(pool: &PgPool) -> Result<Vec<Self>> {
        let categories = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT id, label, description, hierarchy, weight, owner_type, owner_id \
             FROM category WHERE 1=1{} ORDER BY weight, label",
            crate::tenant_scope::sql_filter_tenant_strict("tenant_id")
        )))
        .fetch_all(pool)
        .await
        .context("failed to list categories")?;

        Ok(categories)
    }

    /// Create a category of this request's site, of the main site outside a
    /// request.
    ///
    /// # Errors
    ///
    /// [`CategoryRefused::Exists`] when the site has one of the name; or a
    /// statement's failure.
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
        .map_err(|e| CategoryRefused::on_insert(e, &input.id))?;

        Self::find_by_id(pool, &input.id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("failed to fetch created category"))
    }

    /// Update a category of this request's site, of the main site outside a
    /// request. `None` when the site has none of the name.
    ///
    /// # Errors
    ///
    /// [`CategoryRefused::Stages`] on a site's own host; or a statement's failure.
    pub async fn update(pool: &PgPool, id: &str, input: UpdateCategory) -> Result<Option<Self>> {
        CategoryRefused::if_stages_of_a_site(id)?;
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
            crate::tenant_scope::sql_filter_tenant_strict("tenant_id")
        )))
        .bind(&label)
        .bind(&description)
        .bind(hierarchy)
        .bind(weight)
        .bind(id)
        .execute(pool)
        .await
        .context("failed to update category")?;
        // Deleted meanwhile.
        if updated.rows_affected() == 0 {
            return Ok(None);
        }

        Self::find_by_id(pool, id).await
    }

    /// Delete a category and every tag of it, each as a tag delete takes one
    /// ([`Tag::delete_category`]): a tag of another category that was under
    /// one of them loses it as a parent. `false` when this request's site has
    /// no such category of its own.
    pub async fn delete(pool: &PgPool, id: &str) -> Result<bool> {
        Ok(Tag::delete_category(pool, id).await?.is_some())
    }

    /// Every distinct `(owner_type, owner_id)` that owns a vocabulary.
    pub async fn owners(pool: &PgPool) -> Result<Vec<(String, String)>> {
        sqlx::query_as::<_, (String, String)>(AssertSqlSafe(format!(
            "SELECT DISTINCT owner_type, owner_id FROM category \
             WHERE owner_type IS NOT NULL AND owner_id IS NOT NULL{}",
            crate::tenant_scope::sql_filter_tenant_strict("tenant_id")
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
            crate::tenant_scope::sql_filter_tenant_strict("tenant_id")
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
            crate::tenant_scope::sql_filter_tenant_strict("tenant_id")
        )))
        .bind(owner_type)
        .bind(owner_id)
        .fetch_all(pool)
        .await
        .context("failed to list owned categories")
    }

    /// Give a vocabulary an owner, or make it site-wide with `None`.
    pub async fn set_owner(pool: &PgPool, id: &str, owner: Option<(&str, &str)>) -> Result<()> {
        CategoryRefused::if_stages_of_a_site(id)?;
        let (owner_type, owner_id) = owner.unzip();
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE category SET owner_type = $1, owner_id = $2 WHERE id = $3{}",
            crate::tenant_scope::sql_filter_tenant_strict("tenant_id")
        )))
        .bind(owner_type)
        .bind(owner_id)
        .bind(id)
        .execute(pool)
        .await
        .context("failed to set category owner")?;
        Ok(())
    }

    /// Whether this request's site (the main site outside a request) has the
    /// category `id`.
    pub async fn exists(pool: &PgPool, id: &str) -> Result<bool> {
        let exists: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM category WHERE id = $1{})",
            crate::tenant_scope::sql_filter_tenant_strict("tenant_id")
        )))
        .bind(id)
        .fetch_one(pool)
        .await
        .context("failed to check category existence")?;

        Ok(exists)
    }
}

/// The tags as the old table had them: the tag items and the workflow
/// stages under the columns of `category_tag` (the view of BG11 part 13).
const TAGS: &str = "category_tag_rows";

/// A tag's id and label, and the owner type and owner id of its category: both `None`
/// for one no plugin's owner has.
pub type LabelWithOwner = (Uuid, String, Option<String>, Option<String>);

/// The condition on `category_tag` that keeps the tag writes here off the stages of every
/// other site, in a request and out of one.
const OF_THE_MAIN_SITE: &str = " AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'::uuid";

/// The columns of a [`Tag`], unqualified.
const TAG_COLUMNS: &str = "id, category_id, label, description, slug, weight, created, changed";

/// The columns of a [`Tag`] under the alias `t`.
const TAG_COLUMNS_T: &str =
    "t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed";

impl Tag {
    /// Which tags the current request's site sees, as an `AND` condition on
    /// the tag columns under `prefix` (`""` or `"t."`): its own. Empty outside a
    /// `host` request.
    fn sql_filter(prefix: &str) -> String {
        crate::tenant_scope::sql_filter(&format!("{prefix}tenant_id"))
    }

    /// [`Self::sql_filter`] for a read of the tags of one category: outside a
    /// `host` request too it is one site's, the main site's.
    fn sql_filter_of_category(prefix: &str) -> String {
        crate::tenant_scope::sql_filter_tenant_strict(&format!("{prefix}tenant_id"))
    }

    /// Find a tag by ID: a tag item, or a workflow stage.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        // Another site's tag does not exist in this request's site.
        let tag = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT {TAG_COLUMNS} FROM {TAGS} WHERE id = $1{}",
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
            "SELECT {TAG_COLUMNS} FROM {TAGS} WHERE id = ANY($1){}",
            Self::sql_filter("")
        )))
        .bind(ids)
        .fetch_all(pool)
        .await
        .context("failed to fetch tags")
    }

    /// The label of every tag in `ids`, as [`Self::find_by_ids`] finds them, with the
    /// owner of its category (`owner_type`, `owner_id`), in one query.
    pub async fn labels_with_owners(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<LabelWithOwner>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT t.id, t.label, c.owner_type, c.owner_id FROM {TAGS} t \
             JOIN category c ON c.id = t.category_id AND c.tenant_id = t.tenant_id \
             WHERE t.id = ANY($1){}",
            Self::sql_filter("t.")
        )))
        .bind(ids)
        .fetch_all(pool)
        .await
        .context("failed to fetch the labels of tags")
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
            "SELECT {TAG_COLUMNS} FROM {TAGS} WHERE category_id = $1 \
               AND (id = ANY($2) OR slug = ANY($3) \
                    OR lower(label) IN (SELECT lower(l) FROM unnest($4::text[]) AS l)){} \
             ORDER BY label, id",
            Self::sql_filter_of_category("")
        )))
        .bind(category_id)
        .bind(ids)
        .bind(slugs)
        .bind(labels)
        .fetch_all(pool)
        .await
        .context("failed to find tags by name")
    }

    /// Find a tag by slug within a category: one read of the unique slug
    /// index of the tag items (`idx_item_tag_slug`).
    pub async fn find_by_slug(
        pool: &PgPool,
        category_id: &str,
        slug: &str,
    ) -> Result<Option<Self>> {
        let tag = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            "SELECT {TAG_COLUMNS} FROM {TAGS} WHERE category_id = $1 AND slug = $2{}",
            Self::sql_filter_of_category("")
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
            "SELECT {TAG_COLUMNS} FROM {TAGS} WHERE category_id = $1{} ORDER BY weight, label, id",
            Self::sql_filter_of_category("")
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
                FROM category_tag_rows t
                LEFT JOIN category_tag_hierarchy h ON t.id = h.tag_id
                WHERE t.category_id = $1 AND h.parent_id IS NULL{tenant}

                UNION ALL

                -- Recursive case: children of already-visited nodes
                SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight,
                       t.created, t.changed, tr.depth + 1,
                       tr.sort_path || (lpad((t.weight::int + 32768)::text, 5, '0') || t.label)
                FROM category_tag_rows t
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
            tenant = Self::sql_filter_of_category("t.")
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

    /// Get direct parents of a tag.
    pub async fn get_parents(pool: &PgPool, id: Uuid) -> Result<Vec<Self>> {
        let parents = sqlx::query_as::<_, Self>(AssertSqlSafe(format!(
            r#"
            SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed
            FROM category_tag_rows t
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
            FROM category_tag_rows t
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
            FROM category_tag_rows t
            INNER JOIN category_tag_hierarchy h ON t.id = h.tag_id
            WHERE t.category_id = $1 AND h.parent_id IS NULL{}
            ORDER BY t.weight, t.label
            "#,
            Self::sql_filter_of_category("t.")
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
                FROM category_tag_rows t
                INNER JOIN category_tag_hierarchy h ON t.id = h.parent_id
                WHERE h.tag_id = ANY($1) AND h.parent_id IS NOT NULL{tenant}

                UNION ALL

                -- Recursive case: parents of parents
                SELECT a.origin, t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed, a.depth + 1
                FROM category_tag_rows t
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
                FROM category_tag_rows t
                INNER JOIN category_tag_hierarchy h ON t.id = h.tag_id
                WHERE h.parent_id = $1{tenant}

                UNION ALL

                -- Recursive case: children of children
                SELECT t.id, t.category_id, t.label, t.description, t.slug, t.weight, t.created, t.changed, d.depth + 1
                FROM category_tag_rows t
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

    /// Create a new tag: a tag item of the category's tag type
    /// ([`crate::content::tag_kind`]), with its parents.
    ///
    /// A tag created without a slug gets one from its label (B161), unique in
    /// its category (`pv2-term`, then `pv2-term-1`, ...): the slug is the
    /// address of the tag's page (`/category/tags/pv2-term`, through a gather
    /// route's `tag_category` segment), so a tag added in the admin has a page
    /// at once, as Drupal's pathauto gave a new term an alias. A label with
    /// nothing a slug can carry gets none, as before.
    ///
    /// The caller decided who may; the values are judged as every tag write
    /// judges them, and plugins hear of the tag through
    /// `tap_categories_term_insert`.
    pub async fn create(pool: &PgPool, input: CreateTag) -> Result<Self> {
        Self::create_as(pool, Uuid::now_v7(), input, true).await
    }

    /// [`Self::create`] as config import makes a tag: with the id the file
    /// gives it, and the slug it gives it, none when it gives none.
    pub async fn create_kept(pool: &PgPool, id: Uuid, input: CreateTag) -> Result<Self> {
        Self::create_as(pool, id, input, false).await
    }

    /// [`Self::create`] of tag `id`, a slug chosen from the label when
    /// `choose_slug` and the input gives none.
    async fn create_as(
        pool: &PgPool,
        id: Uuid,
        input: CreateTag,
        choose_slug: bool,
    ) -> Result<Self> {
        // The workflow stages stay rows of `category_tag`.
        if input.category_id == "stages" {
            return Self::create_stage_row(pool, id, input).await;
        }
        let category_id = input.category_id.clone();
        let new = crate::content::tag_kind::NewTag {
            category_id: input.category_id,
            label: input.label,
            description: input.description,
            slug: input.slug,
            weight: input.weight,
            parent_ids: input.parent_ids.unwrap_or_default(),
            owner_key: None,
            fields: serde_json::Map::new(),
        };
        crate::content::tag_kind::create_kernel_tag(pool, id, &new, choose_slug)
            .await
            .map_err(
                |e| match e.downcast_ref::<crate::content::tag_kind::TagRefused>() {
                    Some(crate::content::tag_kind::TagRefused::CategoryNotFound) => {
                        anyhow::anyhow!("category not found: {category_id}")
                    }
                    _ => e,
                },
            )?;
        if let Some(tag) = Self::find_by_id(pool, id).await? {
            return Ok(tag);
        }
        // Stored, and deleted before it was read: with its category, as a rule,
        // which is then the same answer as when the category went first.
        if !Category::exists(pool, &category_id).await? {
            anyhow::bail!("category not found: {category_id}");
        }
        anyhow::bail!("the tag was deleted as soon as it was made")
    }

    /// A tag of the workflow stages, which stay rows of `category_tag` (BG11
    /// part 13 moved every other tag), with no parent. Of the main site's only: a
    /// site's stages are made on their own screen ([`CategoryRefused::Stages`]).
    async fn create_stage_row(pool: &PgPool, id: Uuid, input: CreateTag) -> Result<Self> {
        CategoryRefused::if_stages_of_a_site("stages")?;
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO category_tag (id, category_id, label, description, slug, weight, \
             created, changed, tenant_id) VALUES ($1, 'stages', $2, $3, $4, $5, $6, $6, $7)",
        )
        .bind(id)
        .bind(&input.label)
        .bind(&input.description)
        .bind(input.slug.as_deref().filter(|s| !s.is_empty()))
        .bind(input.weight.unwrap_or(0))
        .bind(now)
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .execute(pool)
        .await
        .context("failed to insert stage tag")?;
        Self::find_by_id(pool, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("failed to fetch created tag"))
    }

    /// An edit of the workflow stage `id`'s row, the main site's only as
    /// [`Self::create_stage_row`] is. `false` when it is no stage of the main site.
    async fn update_stage_row(pool: &PgPool, id: Uuid, input: &UpdateTag) -> Result<bool> {
        let updated = sqlx::query(AssertSqlSafe(format!(
            "UPDATE category_tag SET label = COALESCE($2, label), \
             description = COALESCE($3, description), \
             slug = CASE WHEN $4::text IS NULL THEN slug ELSE NULLIF($4, '') END, \
             weight = COALESCE($5, weight), changed = $6 \
             WHERE id = $1 AND category_id = 'stages'{}{}",
            crate::tenant_scope::sql_filter("tenant_id"),
            OF_THE_MAIN_SITE
        )))
        .bind(id)
        .bind(&input.label)
        .bind(&input.description)
        .bind(&input.slug)
        .bind(input.weight)
        .bind(chrono::Utc::now().timestamp())
        .execute(pool)
        .await
        .context("failed to update stage tag")?;
        Ok(updated.rows_affected() > 0)
    }

    /// Update a tag: what `input` names, the rest as it is. `None` for no
    /// such tag of this request's site (a workflow stage is changed as a
    /// stage).
    pub async fn update(pool: &PgPool, id: Uuid, input: UpdateTag) -> Result<Option<Self>> {
        let change = crate::content::tag_kind::TagChange {
            label: input.label,
            description: input.description,
            slug: input.slug,
            weight: input.weight,
            parent_ids: None,
            owner_key: None,
            fields: None,
        };
        if !crate::content::tag_kind::change_kernel_tag(pool, id, &change).await?
            && !Self::update_stage_row(
                pool,
                id,
                &UpdateTag {
                    label: change.label.clone(),
                    description: change.description.clone(),
                    slug: change.slug.clone(),
                    weight: change.weight,
                },
            )
            .await?
        {
            return Ok(None);
        }
        Self::find_by_id(pool, id).await
    }

    /// Delete a tag. Its children lose it as a parent and stay.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        let Some(gone) =
            crate::content::tag_kind::delete_tag_items(pool, TagDelete::Tag(id)).await?
        else {
            // A workflow stage is a row of `category_tag`.
            let deleted = sqlx::query(AssertSqlSafe(format!(
                "DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'{}{}",
                crate::tenant_scope::sql_filter("tenant_id"),
                OF_THE_MAIN_SITE
            )))
            .bind(id)
            .execute(pool)
            .await
            .context("failed to delete stage tag")?;
            return Ok(deleted.rows_affected() > 0);
        };
        crate::cache::generation::bump(crate::cache::generation::CacheKind::Items);
        gone.announce(pool).await;
        Ok(true)
    }

    /// Delete the category `category_id` of this request's site (of the main site
    /// outside a request) and every tag that site has in it, in one transaction,
    /// each tag as [`Self::delete`] deletes one. The ids of the tags deleted;
    /// `None`, with nothing changed, when the site has no such category.
    ///
    /// # Errors
    ///
    /// [`CategoryRefused::Stages`] on a site's own host; or a statement's failure.
    pub async fn delete_category(pool: &PgPool, category_id: &str) -> Result<Option<Vec<Uuid>>> {
        CategoryRefused::if_stages_of_a_site(category_id)?;
        let Some(gone) =
            crate::content::tag_kind::delete_tag_items(pool, TagDelete::Category(category_id))
                .await?
        else {
            return Ok(None);
        };
        crate::cache::generation::bump(crate::cache::generation::CacheKind::Items);
        gone.announce(pool).await;
        Ok(Some(gone.tags))
    }

    /// Set the parents of a tag (replaces existing parents): its `parent`
    /// field, judged as every tag write judges it.
    pub async fn set_parents(pool: &PgPool, id: Uuid, parent_ids: &[Uuid]) -> Result<()> {
        let change = crate::content::tag_kind::TagChange {
            parent_ids: Some(parent_ids.to_vec()),
            ..Default::default()
        };
        if !crate::content::tag_kind::change_kernel_tag(pool, id, &change).await? {
            anyhow::bail!("tag not found: {id}");
        }
        Ok(())
    }

    /// The fields beyond a tag's own of each tag item in `ids` on this
    /// request's site, as stored, by tag id: the ones its tag type added
    /// ([`crate::content::tag_kind::extra_fields`]). A tag with none, and a
    /// workflow stage, is not in the map. One query.
    pub async fn extra_fields(
        pool: &PgPool,
        ids: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, serde_json::Map<String, serde_json::Value>>> {
        if ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let rows: Vec<(Uuid, serde_json::Value)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id, fields FROM item WHERE id = ANY($1) AND kind = $2 \
             AND category_id IS NOT NULL{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(ids)
        .bind(crate::content::kind::TAG_CODE)
        .fetch_all(pool)
        .await
        .context("failed to read the tags' fields")?;
        Ok(rows
            .into_iter()
            .map(|(id, fields)| (id, crate::content::tag_kind::extra_fields(&fields)))
            .filter(|(_, extra)| !extra.is_empty())
            .collect())
    }

    /// Set the fields beyond a tag's own of the tag item `id`, all of them:
    /// one stored and not in `fields` is removed. The tag's own values stay
    /// as they are.
    pub async fn set_extra_fields(
        pool: &PgPool,
        id: Uuid,
        fields: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<()> {
        let stored = Self::extra_fields(pool, &[id])
            .await?
            .remove(&id)
            .unwrap_or_default();
        // Fields as stored: no write, and no revision.
        if &stored == fields {
            return Ok(());
        }
        // A stored field the file does not name is named, as removed.
        let mut named = fields.clone();
        for name in stored.keys() {
            named.entry(name.clone()).or_insert(serde_json::Value::Null);
        }
        let change = crate::content::tag_kind::TagChange {
            fields: Some(named),
            ..Default::default()
        };
        if !crate::content::tag_kind::change_kernel_tag(pool, id, &change).await? {
            anyhow::bail!("tag not found: {id}");
        }
        Ok(())
    }

    /// Add a parent to a tag, whose other parents stay as they are when it is
    /// written.
    pub async fn add_parent(pool: &PgPool, id: Uuid, parent_id: Uuid) -> Result<()> {
        Self::change_parent(pool, id, ParentChange::Add(parent_id)).await
    }

    /// Remove a parent from a tag, whose other parents stay as they are when
    /// it is written.
    pub async fn remove_parent(pool: &PgPool, id: Uuid, parent_id: Uuid) -> Result<()> {
        Self::change_parent(pool, id, ParentChange::Remove(parent_id)).await
    }

    async fn change_parent(pool: &PgPool, id: Uuid, parent: ParentChange) -> Result<()> {
        if !crate::content::tag_kind::change_kernel_parent(pool, id, parent).await? {
            anyhow::bail!("tag not found: {id}");
        }
        Ok(())
    }

    /// Get tag IDs of a tag and all its descendants (for category filtering):
    /// the tag first, then every tag below it once, through `item_tag_parent`,
    /// one index range per tag reached.
    ///
    /// In a `host` mode request only tags the request's site sees are
    /// expanded: another site's tag yields nothing, and the walk never
    /// follows into another site's tree. Outside one the tag itself is
    /// always the first id, as before.
    pub async fn get_tag_and_descendant_ids(pool: &PgPool, id: Uuid) -> Result<Vec<Uuid>> {
        let (start, edges) = if crate::tenant_scope::tenant().is_some() {
            (
                format!(
                    "SELECT t.id FROM {TAGS} t WHERE t.id = $1{}",
                    Self::sql_filter("t.")
                ),
                crate::tenant_scope::sql_filter("e.tenant_id"),
            )
        } else {
            ("SELECT $1::uuid".to_string(), String::new())
        };
        let ids: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(format!(
            "WITH RECURSIVE down(id) AS ( \
                 {start} \
                 UNION \
                 SELECT unnest(ARRAY(SELECT e.tag_id FROM item_tag_parent e \
                                     WHERE e.parent_id = d.id{edges})) FROM down d \
             ) SELECT id FROM down"
        )))
        .bind(id)
        .fetch_all(pool)
        .await
        .context("failed to fetch tag and descendant ids")?;

        Ok(ids)
    }

    /// Count the tags of a category this request's site sees, for the
    /// admin's listing of categories: one range of `idx_item_tag_order`.
    pub async fn count_by_category(pool: &PgPool, category_id: &str) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {TAGS} WHERE category_id = $1{}",
            Self::sql_filter_of_category("")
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
