//! Menu link writes.
//!
//! The menu admin screens write links through here. Creating and updating are
//! the model's, which invalidates the navigation cache itself; deleting is a
//! transaction, so a link's children are moved up to its parent in the same
//! commit that removes it rather than in a statement before it that could
//! succeed alone. The kernel defines no menu link taps (`tap_menu` declares a
//! plugin's routes, it is not a write notification).

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::menu_link_store::SeenLink;
use crate::models::{CreateMenuLink, MenuLink, UpdateMenuLink};
use crate::services::audit::AuditTrail;

/// Service for menu link writes.
#[derive(Clone)]
pub struct MenuLinkService {
    pool: PgPool,
    audit: AuditTrail,
}

impl MenuLinkService {
    /// Create the service.
    pub fn new(pool: PgPool, audit: AuditTrail) -> Self {
        Self { pool, audit }
    }

    /// Record one link write in the audit log.
    async fn audit(&self, action: &str, link: &MenuLink) {
        self.audit
            .record(
                action,
                "menu_link",
                link.id,
                None,
                serde_json::json!({ "menu": link.menu_name, "title": link.title, "path": link.path }),
            )
            .await;
    }

    /// Create a link.
    pub async fn create(&self, input: CreateMenuLink) -> Result<MenuLink> {
        let link = MenuLink::create(&self.pool, input).await?;
        self.audit("create", &link).await;
        Ok(link)
    }

    /// Create a link that leads to the page `page` at whatever address it has.
    pub(crate) async fn create_to_page(
        &self,
        input: CreateMenuLink,
        page: Uuid,
    ) -> Result<MenuLink> {
        let link = MenuLink::create_to_page(&self.pool, input, page).await?;
        self.audit("create", &link).await;
        Ok(link)
    }

    /// Update a link. `None` when there is no such link.
    pub async fn update(&self, id: Uuid, input: UpdateMenuLink) -> Result<Option<MenuLink>> {
        self.update_seen(id, None, input).await
    }

    /// [`Self::update`], only while the link is as it was `seen`.
    pub(crate) async fn update_seen(
        &self,
        id: Uuid,
        seen: Option<&SeenLink>,
        input: UpdateMenuLink,
    ) -> Result<Option<MenuLink>> {
        let link = MenuLink::update_seen(&self.pool, id, seen, input).await?;
        if let Some(link) = &link {
            self.audit("update", link).await;
        }
        Ok(link)
    }

    /// Move a link and the links under it, `ids`, into `menu_name` together.
    pub async fn move_to_menu(&self, ids: &[Uuid], menu_name: &str) -> Result<u64> {
        self.move_seen(ids, None, menu_name).await
    }

    /// [`Self::move_to_menu`], only while the link `seen` is as it was.
    pub(crate) async fn move_seen(
        &self,
        ids: &[Uuid],
        seen: Option<&SeenLink>,
        menu_name: &str,
    ) -> Result<u64> {
        let moved = MenuLink::move_seen(&self.pool, ids, seen, menu_name).await?;
        for id in ids {
            self.audit
                .record(
                    "update",
                    "menu_link",
                    *id,
                    None,
                    serde_json::json!({ "menu": menu_name }),
                )
                .await;
        }
        Ok(moved)
    }

    /// Delete a link, its children moving up to its own parent rather than
    /// to the top of the menu, all in one transaction. `false` when there is
    /// no such link.
    pub async fn delete(&self, id: Uuid) -> Result<bool> {
        self.delete_seen(id, None).await
    }

    /// [`Self::delete`], only while the link is as it was `seen`.
    pub(crate) async fn delete_seen(&self, id: Uuid, seen: Option<&SeenLink>) -> Result<bool> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start menu link delete")?;
        if let Some(seen) = seen {
            seen.hold(&mut tx, crate::tenant_scope::tenant(), &[])
                .await?;
        }
        let deleted = MenuLink::delete_in(&mut tx, id).await?;
        tx.commit()
            .await
            .context("failed to commit menu link delete")?;
        if deleted {
            MenuLink::written(crate::tenant_scope::write_tenant());
            self.audit
                .record("delete", "menu_link", id, None, serde_json::json!({}))
                .await;
        }
        Ok(deleted)
    }
}
