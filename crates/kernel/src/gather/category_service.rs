//! Category service with caching.
//!
//! Provides high-level operations on categories and tags with TTL-based
//! Moka caching for fast lookups.

use crate::cache::drop_entries::drop_entries;
use crate::cache::generation::{CacheKind, bump, bump_tenant};
use crate::metrics::{CacheName, Metrics};
use crate::models::{
    Category, CreateCategory, CreateTag, Tag, TagWithDepth, UpdateCategory, UpdateTag,
};
use anyhow::Result;
use moka::sync::Cache;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Maximum entries in each category cache.
const MAX_CAPACITY: u64 = 1_000;

/// A category cache key: the request's site ([`crate::tenant_scope::tenant`],
/// `None` outside a `host` mode request) and the category id.
type CacheKey = (Option<Uuid>, String);

/// The category of the workflow stages, whose tags every site sees.
const STAGES: &str = "stages";

/// Tell every server that categories or tags of this request's site changed,
/// after the write commits: that site's entries go and no other's. Outside a
/// request a tag's id may name any site's, so every site's go.
pub(crate) fn bump_site() {
    match crate::tenant_scope::tenant() {
        Some(tenant) => bump_tenant(CacheKind::Categories, tenant),
        None => bump(CacheKind::Categories),
    }
}

/// Service for managing categories and tags with caching.
pub struct CategoryService {
    pool: PgPool,
    /// Cache: (site, category id) -> tags in that category
    tag_cache: Cache<CacheKey, Vec<Tag>>,
    /// Cache: (site, category id) -> category
    category_cache: Cache<CacheKey, Category>,
    /// Counts hits and misses in both caches.
    metrics: Arc<Metrics>,
    /// Set once by `AppState`; a service built without it records nothing.
    audit: std::sync::OnceLock<crate::services::audit::AuditTrail>,
}

impl CategoryService {
    /// Create a new CategoryService.
    pub fn new(pool: PgPool, ttl: Duration, metrics: Arc<Metrics>) -> Arc<Self> {
        Arc::new(Self {
            pool,
            tag_cache: Cache::builder()
                .max_capacity(MAX_CAPACITY)
                .time_to_live(ttl)
                .build(),
            category_cache: Cache::builder()
                .max_capacity(MAX_CAPACITY)
                .time_to_live(ttl)
                .build(),
            metrics,
            audit: std::sync::OnceLock::new(),
        })
    }

    /// Record category and tag writes through `audit`. Set once, at startup.
    pub fn set_audit_trail(&self, audit: crate::services::audit::AuditTrail) {
        let _ = self.audit.set(audit);
    }

    /// Record one category or tag write in the audit log.
    async fn audit(
        &self,
        action: &str,
        entity_type: &str,
        id: impl std::fmt::Display,
        details: serde_json::Value,
    ) {
        if let Some(audit) = self.audit.get() {
            audit.record(action, entity_type, id, None, details).await;
        }
    }

    // -------------------------------------------------------------------------
    // Category operations
    // -------------------------------------------------------------------------

    /// Get a category by ID, with caching.
    pub async fn get_category(&self, id: &str) -> Result<Option<Category>> {
        // Check cache first
        if let Some(category) = self.metrics.cache_lookup(
            CacheName::Category,
            self.category_cache.get(&Self::tag_cache_key(id)),
        ) {
            return Ok(Some(category));
        }

        // Fetch from database
        let category = Category::find_by_id(&self.pool, id).await?;

        // Cache if found
        if let Some(ref c) = category {
            self.category_cache
                .insert(Self::tag_cache_key(id), c.clone());
        }

        Ok(category)
    }

    /// List all categories.
    pub async fn list_categories(&self) -> Result<Vec<Category>> {
        Category::list(&self.pool).await
    }

    /// Create a new category.
    pub async fn create_category(&self, input: CreateCategory) -> Result<Category> {
        let category = Category::create(&self.pool, input).await?;
        self.category_cache
            .insert(Self::tag_cache_key(&category.id), category.clone());
        bump_site();
        crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
        self.audit(
            "create",
            "category",
            &category.id,
            serde_json::json!({ "label": category.label }),
        )
        .await;
        Ok(category)
    }

    /// Update a category.
    pub async fn update_category(
        &self,
        id: &str,
        input: UpdateCategory,
    ) -> Result<Option<Category>> {
        let category = Category::update(&self.pool, id, input).await?;
        if let Some(ref c) = category {
            self.category_cache
                .insert(Self::tag_cache_key(id), c.clone());
            bump_site();
            crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
            self.audit(
                "update",
                "category",
                id,
                serde_json::json!({ "label": c.label }),
            )
            .await;
        }
        Ok(category)
    }

    /// Delete a category.
    pub async fn delete_category(&self, id: &str) -> Result<bool> {
        // Its tags go with it, in the same transaction, each as a tag delete
        // takes one, and each is announced deleted.
        let deleted = Tag::delete_category(&self.pool, id).await?.is_some();
        if deleted {
            self.category_cache.invalidate(&Self::tag_cache_key(id));
            self.tag_cache.invalidate(&Self::tag_cache_key(id));
            bump_site();
            crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
            self.audit("delete", "category", id, serde_json::json!({}))
                .await;
        }
        Ok(deleted)
    }

    // -------------------------------------------------------------------------
    // Tag operations
    // -------------------------------------------------------------------------

    /// Get a tag by ID.
    pub async fn get_tag(&self, id: Uuid) -> Result<Option<Tag>> {
        Tag::find_by_id(&self.pool, id).await
    }

    /// List tags in a category, with caching.
    pub async fn list_tags(&self, category_id: &str) -> Result<Vec<Tag>> {
        // Check cache first
        if let Some(tags) = self.metrics.cache_lookup(
            CacheName::CategoryTags,
            self.tag_cache.get(&Self::tag_cache_key(category_id)),
        ) {
            return Ok(tags);
        }

        // Fetch from database
        let tags = Tag::list_by_category(&self.pool, category_id).await?;

        // Cache
        self.tag_cache
            .insert(Self::tag_cache_key(category_id), tags.clone());

        Ok(tags)
    }

    /// The terms of `vocabularies` whose name starts with `prefix`, ignoring
    /// case, ordered by name, at most `limit`: what a term reference field's
    /// autocomplete offers. One range of `idx_item_tag_prefix` per vocabulary.
    pub async fn search_tags(
        &self,
        vocabularies: &[String],
        prefix: &str,
        limit: usize,
    ) -> Result<Vec<Tag>> {
        let prefix = prefix.trim().to_lowercase();
        if prefix.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        // Each vocabulary's first `limit` by label: one range of its prefix
        // index, then the best of them all.
        let mut found = Vec::new();
        for vocabulary in vocabularies {
            for t in
                crate::content::tag_kind::tags_by_prefix_in(&self.pool, vocabulary, &prefix, limit)
                    .await?
            {
                found.push(Tag {
                    id: t.id,
                    category_id: t.category_id,
                    label: t.label,
                    description: t.description,
                    slug: t.slug,
                    weight: t.weight,
                    created: t.created,
                    changed: t.changed,
                });
            }
        }
        found.sort_by(|a, b| {
            a.label
                .to_lowercase()
                .cmp(&b.label.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        found.truncate(limit);
        Ok(found)
    }

    /// List all tags in a category with hierarchy depth for display.
    ///
    /// Returns tags ordered root-first (depth 0) then children, suitable for
    /// populating a `<select>` with indented options.
    pub async fn list_tags_with_depth(&self, category_id: &str) -> Result<Vec<TagWithDepth>> {
        Tag::list_with_depth(&self.pool, category_id).await
    }

    /// Create a new tag: a tag item ([`Tag::create`]), which plugins hear of
    /// through `tap_categories_term_insert`.
    pub async fn create_tag(&self, input: CreateTag) -> Result<Tag> {
        let category_id = input.category_id.clone();
        let tag = Tag::create(&self.pool, input).await?;
        self.invalidate_cache(&category_id);
        super::term_taps::inserted(&self.pool, &tag).await;
        self.audit(
            "create",
            "tag",
            tag.id,
            serde_json::json!({ "category": category_id, "label": tag.label }),
        )
        .await;
        Ok(tag)
    }

    /// Update a tag ([`Tag::update`]): `tap_categories_term_update` runs
    /// once, after the write.
    pub async fn update_tag(&self, id: Uuid, input: UpdateTag) -> Result<Option<Tag>> {
        let Some(tag) = Tag::update(&self.pool, id, input).await? else {
            return Ok(None);
        };
        self.announce_change(&tag).await;
        Ok(Some(tag))
    }

    /// Update a tag and, with `parent_ids`, set its parents too, as one
    /// change: `tap_categories_term_update` runs once, after both writes.
    /// Parents are left as they are for a tag this request may not
    /// re-parent ([`Self::set_parents`]). A re-parent refused after the
    /// fields were stored reports its error, and the stored change is
    /// announced.
    pub async fn update_tag_with_parents(
        &self,
        id: Uuid,
        input: UpdateTag,
        parent_ids: Option<&[Uuid]>,
    ) -> Result<Option<Tag>> {
        let Some(tag) = Tag::update(&self.pool, id, input).await? else {
            return Ok(None);
        };
        if let Some(parent_ids) = parent_ids {
            if Self::reparentable_here(Some(&tag)) {
                if let Err(e) = Tag::set_parents(&self.pool, id, parent_ids).await {
                    // The fields were stored: that change is announced, and
                    // the failed re-parent reported.
                    self.invalidate_cache(&tag.category_id);
                    super::term_taps::updated(&self.pool, &tag).await;
                    return Err(e);
                }
            } else {
                tracing::warn!(%id, "tag parents not set: not this site's tag");
            }
        }
        // Read again: a re-parent changes the tag too.
        let tag = Tag::find_by_id(&self.pool, id).await?;
        if let Some(tag) = &tag {
            self.announce_change(tag).await;
        }
        Ok(tag)
    }

    /// After `ItemService` wrote the tag `id` of `category_id` (its
    /// `create_tag` or `update_tag`, which tell plugins): the category's
    /// tag lists cleared here and the write audited, as this service's own
    /// tag writes are. `action` is `create` or `update`.
    pub async fn tag_written(&self, action: &str, id: Uuid, category_id: &str, label: &str) {
        // The write told every server already (`CacheKind::Categories`).
        self.clear_here(category_id);
        self.audit(
            action,
            "tag",
            id,
            serde_json::json!({ "category": category_id, "label": label }),
        )
        .await;
    }

    /// After a change of `tag`, as stored now: its category's cache cleared,
    /// `tap_categories_term_update` sent and the change audited.
    async fn announce_change(&self, tag: &Tag) {
        self.invalidate_cache(&tag.category_id);
        super::term_taps::updated(&self.pool, tag).await;
        self.audit(
            "update",
            "tag",
            tag.id,
            serde_json::json!({ "category": tag.category_id, "label": tag.label }),
        )
        .await;
    }

    /// Delete a tag ([`Tag::delete`]): its children lose it as a parent, and
    /// plugins hear of the delete and of each child's change.
    pub async fn delete_tag(&self, id: Uuid) -> Result<bool> {
        // Get tag to know which category cache to invalidate
        let tag = Tag::find_by_id(&self.pool, id).await?;
        let deleted = Tag::delete(&self.pool, id).await?;
        if let Some(t) = tag {
            self.invalidate_cache(&t.category_id);
            if deleted {
                self.audit(
                    "delete",
                    "tag",
                    id,
                    serde_json::json!({ "category": t.category_id, "label": t.label }),
                )
                .await;
            }
        }

        Ok(deleted)
    }

    // -------------------------------------------------------------------------
    // Hierarchy operations
    // -------------------------------------------------------------------------

    /// Get root tags in a category.
    pub async fn get_root_tags(&self, category_id: &str) -> Result<Vec<Tag>> {
        Tag::get_roots(&self.pool, category_id).await
    }

    /// Get direct parents of a tag.
    pub async fn get_parents(&self, id: Uuid) -> Result<Vec<Tag>> {
        Tag::get_parents(&self.pool, id).await
    }

    /// Get direct children of a tag.
    pub async fn get_children(&self, id: Uuid) -> Result<Vec<Tag>> {
        Tag::get_children(&self.pool, id).await
    }

    /// Get all ancestors of a tag (for breadcrumbs).
    pub async fn get_ancestors(&self, id: Uuid) -> Result<Vec<TagWithDepth>> {
        Tag::get_ancestors(&self.pool, id).await
    }

    /// Get all descendants of a tag.
    pub async fn get_descendants(&self, id: Uuid) -> Result<Vec<TagWithDepth>> {
        Tag::get_descendants(&self.pool, id).await
    }

    /// Get breadcrumb path from root to tag.
    /// Returns ancestors ordered from root to immediate parent.
    pub async fn get_breadcrumb(&self, id: Uuid) -> Result<Vec<Tag>> {
        let ancestors = self.get_ancestors(id).await?;
        // Ancestors are returned deepest-first, reverse for breadcrumb order
        Ok(ancestors.into_iter().rev().map(|a| a.tag).collect())
    }

    /// Get a tag and all its descendant IDs (for category filtering).
    pub async fn get_tag_with_descendants(&self, id: Uuid) -> Result<Vec<Uuid>> {
        Tag::get_tag_and_descendant_ids(&self.pool, id).await
    }

    /// Set the parents of a tag. `false`, and nothing written, for a tag of
    /// another site than a `host` mode request's (hosted tenancy part 2);
    /// outside one it is always `true`, as before.
    pub async fn set_parents(&self, id: Uuid, parent_ids: &[Uuid]) -> Result<bool> {
        // Get tag to know which category cache to invalidate
        let tag = Tag::find_by_id(&self.pool, id).await?;
        if !Self::reparentable_here(tag.as_ref()) {
            return Ok(false);
        }
        Tag::set_parents(&self.pool, id, parent_ids).await?;

        if let Some(t) = tag {
            self.invalidate_cache(&t.category_id);
        }
        super::term_taps::updated_id(&self.pool, id).await;

        Ok(true)
    }

    /// Whether a tag found by id may be re-parented by this request: in a
    /// `host` mode request it must be one the request's site sees, and on a
    /// site's host not a workflow stage, which every site sees but only the
    /// network host changes. Outside a request the model's own checks rule.
    fn reparentable_here(tag: Option<&Tag>) -> bool {
        if crate::tenant_scope::tenant().is_none() {
            return true;
        }
        tag.is_some_and(|t| !(t.category_id == "stages" && crate::tenant_scope::on_site_host()))
    }

    /// Add a parent to a tag.
    pub async fn add_parent(&self, id: Uuid, parent_id: Uuid) -> Result<()> {
        let tag = Tag::find_by_id(&self.pool, id).await?;
        if !Self::reparentable_here(tag.as_ref()) {
            anyhow::bail!("tag not found");
        }
        Tag::add_parent(&self.pool, id, parent_id).await?;

        if let Some(t) = tag {
            self.invalidate_cache(&t.category_id);
        }
        super::term_taps::updated_id(&self.pool, id).await;

        Ok(())
    }

    /// Remove a parent from a tag.
    pub async fn remove_parent(&self, id: Uuid, parent_id: Uuid) -> Result<()> {
        let tag = Tag::find_by_id(&self.pool, id).await?;
        if !Self::reparentable_here(tag.as_ref()) {
            anyhow::bail!("tag not found");
        }
        Tag::remove_parent(&self.pool, id, parent_id).await?;

        if let Some(t) = tag {
            self.invalidate_cache(&t.category_id);
        }
        super::term_taps::updated_id(&self.pool, id).await;

        Ok(())
    }

    // -------------------------------------------------------------------------
    // Cache management
    // -------------------------------------------------------------------------

    /// Invalidate the tag list of a category of this request's site, here and on
    /// every other server (which clear that site's category caches). The workflow
    /// stages are every site's, and go everywhere. Call it after the write
    /// commits.
    pub fn invalidate_cache(&self, category_id: &str) {
        self.clear_here(category_id);
        if category_id == STAGES {
            bump(CacheKind::Categories);
        } else {
            bump_site();
        }
    }

    /// [`Self::invalidate_cache`] but for telling the other servers: this
    /// server's list of `category_id` on the request's site (the workflow stages
    /// are every site's) and the edge cache.
    fn clear_here(&self, category_id: &str) {
        if category_id == STAGES {
            self.tag_cache.invalidate_all();
        } else {
            self.tag_cache.invalidate(&Self::tag_cache_key(category_id));
        }
        crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
    }

    /// The category and tag list cache key of `category_id`: the machine name
    /// alone outside a `host` request, where it means the main site's, and the
    /// request's site with it inside one, since each site has its own.
    fn tag_cache_key(category_id: &str) -> CacheKey {
        (crate::tenant_scope::tenant(), category_id.to_string())
    }

    /// Clear all caches, here and on every other server.
    pub fn clear_cache(&self) {
        self.clear_local();
        bump(CacheKind::Categories);
    }

    /// Clear this server's caches only: what another server's bump does here.
    pub fn clear_local(&self) {
        self.tag_cache.invalidate_all();
        self.category_cache.invalidate_all();
    }

    /// Clear what this server holds for the site `tenant`, and for no other: what
    /// a bump of that site's categories does here. What is held outside a request
    /// is the main site's.
    pub fn clear_local_tenant(&self, tenant: Uuid) {
        let main = tenant == crate::models::tenant::DEFAULT_TENANT_ID;
        let theirs = move |key: &CacheKey| key.0.map_or(main, |held| held == tenant);
        drop_entries(&self.tag_cache, |key, _| theirs(key));
        drop_entries(&self.category_cache, |key, _| theirs(key));
    }

    // -------------------------------------------------------------------------
    // Statistics
    // -------------------------------------------------------------------------

    /// Count tags in a category.
    pub async fn count_tags(&self, category_id: &str) -> Result<i64> {
        Tag::count_by_category(&self.pool, category_id).await
    }

    /// Check if a category exists.
    pub async fn category_exists(&self, id: &str) -> Result<bool> {
        Category::exists(&self.pool, id).await
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn category_service_cache_types() {
        // Just verify the Moka cache types compile correctly
        let _cache: Cache<CacheKey, Vec<Tag>> = Cache::builder().max_capacity(10).build();
        let _category_cache: Cache<CacheKey, Category> = Cache::builder().max_capacity(10).build();
    }
}
