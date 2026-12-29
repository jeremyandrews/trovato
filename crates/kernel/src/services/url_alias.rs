//! URL alias writes.
//!
//! The alias admin screens write through here. An item's own address, given
//! on its forms or through the item tools, is written with the item, in its
//! save's transaction (`content::item_alias`). What a write must
//! also do lives on the model it wraps (the navigation cache is invalidated by
//! [`UrlAlias`] itself) and the kernel defines no alias taps, so this is a thin
//! layer, there so that the next side effect has one place to go. Pathauto
//! (`services::pathauto`) and an item's delete (`Item::delete_in`) write
//! aliases as part of an item write, inside `ItemService`.

use anyhow::{Context, Result};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::models::Item;
use crate::models::url_alias::{CreateUrlAlias, UpdateUrlAlias, UrlAlias};
use crate::services::audit::AuditTrail;

/// A path as aliases store it: with its leading slash.
pub fn normalize_path(path: &str) -> String {
    // One leading slash, never more: `//host/x` (or `/\host/x`) as a
    // redirect target is another site, and an item's alias is where its
    // forms land after saving.
    let path = path.trim().trim_start_matches(['/', '\\']);
    format!("/{path}")
}

/// Service for URL alias writes.
#[derive(Clone)]
pub struct UrlAliasService {
    pool: PgPool,
    audit: AuditTrail,
}

impl UrlAliasService {
    /// Create the service.
    pub fn new(pool: PgPool, audit: AuditTrail) -> Self {
        Self { pool, audit }
    }

    /// Record one alias write in the audit log.
    async fn audit(&self, action: &str, alias: &UrlAlias) {
        self.audit
            .record(
                action,
                "url_alias",
                alias.id,
                None,
                serde_json::json!({ "source": alias.source, "alias": alias.alias }),
            )
            .await;
    }

    /// Create an alias. Both paths are stored with their leading slash.
    ///
    /// `alias`, the path a visitor types, may not be a kernel path
    /// (`/user/login` and the like): see `services::reserved_path`.
    pub async fn create(&self, mut input: CreateUrlAlias) -> Result<UrlAlias> {
        input.source = normalize_path(&input.source);
        input.alias = normalize_path(&input.alias);
        if crate::services::reserved_path::is_reserved_alias(&self.pool, &input.alias).await? {
            anyhow::bail!("{} is a kernel path and cannot be aliased", input.alias);
        }
        let alias = UrlAlias::create(&self.pool, input).await?;
        self.audit("create", &alias).await;
        Ok(alias)
    }

    /// Update an alias. `None` when there is no such alias.
    pub async fn update(&self, id: Uuid, mut input: UpdateUrlAlias) -> Result<Option<UrlAlias>> {
        input.source = input.source.as_deref().map(normalize_path);
        input.alias = input.alias.as_deref().map(normalize_path);
        if let Some(alias) = &input.alias
            && crate::services::reserved_path::is_reserved_alias(&self.pool, alias).await?
        {
            anyhow::bail!("{alias} is a kernel path and cannot be aliased");
        }
        let alias = UrlAlias::update(&self.pool, id, input).await?;
        if let Some(alias) = &alias {
            self.audit("update", alias).await;
        }
        Ok(alias)
    }

    /// Delete an alias. `false` when there is no such alias.
    pub async fn delete(&self, id: Uuid) -> Result<bool> {
        let deleted = UrlAlias::delete(&self.pool, id).await?;
        if deleted {
            self.audit
                .record("delete", "url_alias", id, None, serde_json::json!({}))
                .await;
        }
        Ok(deleted)
    }

    /// Set `item`'s alias to `alias`, on the item's stage and in its language,
    /// replacing the one it has there.
    /// A kernel path is refused here exactly as in [`Self::create`].
    pub async fn set_for_item(&self, item: &Item, alias: &str) -> Result<UrlAlias> {
        if item.kind == crate::content::kind::TRANSLATION_CODE {
            anyhow::bail!(
                "a translation is shown at its original's address, and has none of its own"
            );
        }
        let alias = normalize_path(alias);
        if crate::services::reserved_path::is_reserved_alias(&self.pool, &alias).await? {
            anyhow::bail!("{alias} is a kernel path and cannot be aliased");
        }
        let alias = UrlAlias::upsert_for_source(
            &self.pool,
            &format!("/item/{}", item.id),
            &alias,
            item.stage_id,
            &item.language,
        )
        .await
        .context("failed to set the item's alias")?;
        self.audit("update", &alias).await;
        Ok(alias)
    }

    /// Remove `item`'s aliases on its own stage (`item.stage_id`) only: what an
    /// edit in a stage clears, so Live's address and other stages' stay.
    pub async fn clear_for_item_on_its_stage(&self, item: &Item) -> Result<u64> {
        let source = format!("/item/{}", item.id);
        // This site's aliases only: another site's alias naming this item's
        // path is that site's row.
        let removed = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM url_alias WHERE source = $1 AND stage_id = $2{}",
            crate::tenant_scope::sql_filter("tenant_id")
        )))
        .bind(&source)
        .bind(item.stage_id)
        .execute(&self.pool)
        .await
        .context("failed to delete the stage's url aliases")?
        .rows_affected();
        if removed > 0 {
            crate::menu::invalidate_config_menus();
            self.audit
                .record(
                    "delete",
                    "url_alias",
                    &source,
                    None,
                    serde_json::json!({ "source": source, "count": removed, "stage_id": item.stage_id }),
                )
                .await;
        }
        Ok(removed)
    }

    /// Remove every alias of `item`. Returns how many there were.
    pub async fn clear_for_item(&self, item: &Item) -> Result<u64> {
        let source = format!("/item/{}", item.id);
        let removed = UrlAlias::delete_by_source(&self.pool, &source).await?;
        if removed > 0 {
            self.audit
                .record(
                    "delete",
                    "url_alias",
                    &source,
                    None,
                    serde_json::json!({ "source": source, "count": removed }),
                )
                .await;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_path;

    #[test]
    fn a_path_gets_one_leading_slash() {
        assert_eq!(normalize_path("about"), "/about");
        assert_eq!(normalize_path("/about"), "/about");
        assert_eq!(normalize_path("  about "), "/about");
    }

    #[test]
    fn a_path_cannot_name_another_host() {
        assert_eq!(normalize_path("//evil.example/x"), "/evil.example/x");
        assert_eq!(normalize_path("/\\evil.example"), "/evil.example");
        assert_eq!(normalize_path("\\\\evil.example"), "/evil.example");
    }
}
