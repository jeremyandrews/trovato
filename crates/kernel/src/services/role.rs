//! Role service with permission cache invalidation.
//!
//! Wraps role and permission CRUD operations, ensuring that the
//! [`PermissionService`] cache is
//! invalidated whenever role permissions or user-role assignments change.

use std::sync::Arc;

use anyhow::{Context, Result};
use sqlx::PgPool;
use tracing::info;
use uuid::Uuid;

use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::models::Role;
use crate::models::role::{AdminGuard, GrantDiff};
use crate::permissions::PermissionService;
use crate::services::audit::AuditTrail;
use crate::services::{people, site_roles};

/// Service for role CRUD and permission management.
///
/// Always present in [`AppState`](crate::state::AppState) as `Arc<RoleService>`.
/// Initialized after `PermissionService` (dependency order).
#[derive(Clone)]
pub struct RoleService {
    inner: Arc<RoleServiceInner>,
}

struct RoleServiceInner {
    pool: PgPool,
    permissions: PermissionService,
    audit: AuditTrail,
}

/// Write `user.roles_changed` for a role assigned to (`change = "added"`) or
/// removed from (`"removed"`) an account, on `conn`: the transaction that
/// makes the change, so the two commit together. Returns the role's name,
/// for [`record_membership`] once the change has committed.
///
/// [`RoleService`] calls it for every membership change it makes, and the
/// command line and `trovato import`, which write memberships without a
/// running site, call it directly.
///
/// # Errors
///
/// When the role cannot be read or the event cannot be written; the caller's
/// transaction must then roll back.
pub async fn membership_event_in(
    audit: &AuditTrail,
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    role_id: Uuid,
    change: &str,
) -> Result<String> {
    let name = Role::find_by_id(&mut *conn, role_id)
        .await?
        .map(|r| r.name)
        .unwrap_or_default();
    named_membership_event_in(audit, conn, user_id, role_id, &name, change).await?;
    Ok(name)
}

/// [`membership_event_in`] for a role whose name is known.
async fn named_membership_event_in(
    audit: &AuditTrail,
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    role_id: Uuid,
    name: &str,
    change: &str,
) -> Result<()> {
    audit
        .security_in(
            conn,
            SecurityEvent::new(SecurityEventKind::UserRolesChanged)
                .user(user_id)
                .detail("change", change)
                .detail("role", name)
                .detail("role_id", role_id),
        )
        .await
}

/// Record a committed membership change (see [`membership_event_in`]) as a
/// content audit row, when `trovato_audit_log` is enabled.
pub async fn record_membership(
    audit: &AuditTrail,
    user_id: Uuid,
    role_id: Uuid,
    name: &str,
    change: &str,
) {
    audit
        .record(
            "roles",
            "user",
            user_id,
            None,
            serde_json::json!({ "change": change, "role": name, "role_id": role_id }),
        )
        .await;
}

/// The security event for a role written, deleted or renamed: a network role
/// here, a site's own in [`site_roles`].
pub(super) fn role_event(kind: SecurityEventKind, role_id: Uuid, name: &str) -> SecurityEvent {
    SecurityEvent::new(kind)
        .detail("role_id", role_id)
        .detail("role", name)
}

/// Write `role.permissions_changed` for `diff` (what a write on `conn`
/// changed on the role `role_id`, labelled `name`), there, unless it changed
/// nothing.
pub(super) async fn grants_event_in(
    audit: &AuditTrail,
    conn: &mut sqlx::PgConnection,
    role_id: Uuid,
    name: &str,
    diff: &GrantDiff,
) -> Result<()> {
    if diff.is_empty() {
        return Ok(());
    }
    audit
        .security_in(
            conn,
            SecurityEvent::new(SecurityEventKind::RolePermissionsChanged)
                .detail("role_id", role_id)
                .detail("role", name)
                .detail("granted", &diff.granted)
                .detail("revoked", &diff.revoked),
        )
        .await
}

/// What `revoke_everywhere_in` took from one role.
#[derive(Debug, Clone)]
pub struct RevokedGrants {
    role_id: Uuid,
    name: String,
    diff: GrantDiff,
}

/// Take `permissions` from every role of the network and of every site, but
/// not one in `kept` from a role of the site beside it (the network's roles are
/// the main site's), nor one in `systems`
/// from a `system` role. Writes
/// `role.permissions_changed` for each role that lost one, all on `conn`.
/// Call [`RoleService::revoked`] with the result once it has committed.
///
/// # Errors
///
/// When a grant cannot be taken or an event cannot be written; the caller's
/// transaction must then roll back.
pub(crate) async fn revoke_everywhere_in(
    audit: &AuditTrail,
    conn: &mut sqlx::PgConnection,
    permissions: &[String],
    kept: &[(Uuid, String)],
    systems: &[String],
) -> Result<Vec<RevokedGrants>> {
    let (sites, names): (Vec<Uuid>, Vec<String>) = kept.iter().cloned().unzip();
    let taken: Vec<(Uuid, String, String)> = sqlx::query_as(
        "DELETE FROM role_permissions rp USING roles r \
         WHERE r.id = rp.role_id AND rp.permission = ANY($1) \
           AND NOT EXISTS (SELECT 1 FROM unnest($2::uuid[], $3::text[]) AS k(site, permission) \
                           WHERE k.site = COALESCE(r.tenant_id, $6) AND k.permission = rp.permission) \
           AND NOT (r.machine_name = $4 AND rp.permission = ANY($5)) \
         RETURNING r.id, r.name, rp.permission",
    )
    .bind(permissions)
    .bind(&sites)
    .bind(&names)
    .bind(site_roles::SYSTEM)
    .bind(systems)
    .bind(crate::models::tenant::DEFAULT_TENANT_ID)
    .fetch_all(&mut *conn)
    .await?;
    let mut by_role: std::collections::BTreeMap<Uuid, RevokedGrants> =
        std::collections::BTreeMap::new();
    for (role_id, name, permission) in taken {
        by_role
            .entry(role_id)
            .or_insert_with(|| RevokedGrants {
                role_id,
                name,
                diff: GrantDiff::default(),
            })
            .diff
            .revoked
            .push(permission);
    }
    let mut revoked: Vec<RevokedGrants> = by_role.into_values().collect();
    for role in &mut revoked {
        role.diff.revoked.sort();
        grants_event_in(audit, conn, role.role_id, &role.name, &role.diff).await?;
    }
    Ok(revoked)
}

/// Record a committed write to a role of `site` as a content audit row there.
pub(super) async fn record_role(
    audit: &AuditTrail,
    site: Uuid,
    action: &str,
    role_id: Uuid,
    name: &str,
) {
    audit
        .record_on(
            site,
            action,
            "role",
            role_id,
            None,
            serde_json::json!({ "name": name }),
        )
        .await;
}

/// Record a committed change to the grants of a role of `site` as a content
/// audit row there, unless it changed nothing.
pub(super) async fn record_grants(
    audit: &AuditTrail,
    site: Uuid,
    role_id: Uuid,
    name: &str,
    diff: &GrantDiff,
) {
    if diff.is_empty() {
        return;
    }
    audit
        .record_on(
            site,
            "permissions",
            "role",
            role_id,
            None,
            serde_json::json!({
                "name": name,
                "granted": diff.granted,
                "revoked": diff.revoked,
            }),
        )
        .await;
}

/// A membership change [`RoleService::assign_in`] or
/// [`RoleService::remove_in`] made, for its audit row once it commits.
#[derive(Debug, Clone)]
pub struct MembershipChange {
    pub role_id: Uuid,
    /// The role's name, as `user.roles_changed` recorded it.
    pub name: String,
    /// `added` or `removed`.
    pub change: &'static str,
}

/// What changed in a role's grants, for its events and its audit row.
struct GrantChange {
    name: String,
    diff: GrantDiff,
}

impl RoleService {
    /// Create a new role service.
    pub fn new(pool: PgPool, permissions: PermissionService, audit: AuditTrail) -> Self {
        Self {
            inner: Arc::new(RoleServiceInner {
                pool,
                permissions,
                audit,
            }),
        }
    }

    /// Record a committed role write as a content audit row.
    async fn record_role(&self, action: &str, role_id: Uuid, name: &str) {
        record_role(
            &self.inner.audit,
            crate::tenant_scope::write_tenant(),
            action,
            role_id,
            name,
        )
        .await;
    }

    /// Write `role.permissions_changed` for `diff` (what a write on `tx`
    /// changed), there, unless it changed nothing. Returns the change, for
    /// [`Self::record_grants`] once it has committed.
    ///
    /// The lists are what the write's own statements changed, not a
    /// comparison of the grants before and after it: a grant another
    /// transaction makes meanwhile is that transaction's to record.
    async fn grants_event_in(
        &self,
        tx: &mut sqlx::PgConnection,
        role_id: Uuid,
        diff: GrantDiff,
    ) -> Result<Option<GrantChange>> {
        if diff.is_empty() {
            return Ok(None);
        }
        let name = Role::find_by_id(&mut *tx, role_id)
            .await?
            .map(|r| r.name)
            .unwrap_or_default();
        grants_event_in(&self.inner.audit, tx, role_id, &name, &diff).await?;
        Ok(Some(GrantChange { name, diff }))
    }

    /// Record a committed change to a role's grants as a content audit row.
    async fn record_grants(&self, role_id: Uuid, change: Option<GrantChange>) {
        let Some(change) = change else { return };
        record_grants(
            &self.inner.audit,
            crate::tenant_scope::write_tenant(),
            role_id,
            &change.name,
            &change.diff,
        )
        .await;
    }

    /// Change a role's grants with `apply`, on one transaction that also
    /// writes the event recording what `apply` changed, then invalidate the
    /// cache and write the audit row.
    async fn change_grants<F>(&self, role_id: Uuid, apply: F) -> Result<()>
    where
        F: for<'c> FnOnce(
            &'c mut sqlx::PgConnection,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<GrantDiff>> + Send + 'c>,
        >,
    {
        let mut tx = self.inner.pool.begin().await?;
        let diff = apply(&mut tx).await?;
        let change = self.grants_event_in(&mut tx, role_id, diff).await?;
        tx.commit().await?;
        self.inner.permissions.invalidate_all();
        // A permission change is site-wide (B303): what any page lets a
        // viewer see or do can depend on it.
        crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
        self.record_grants(role_id, change).await;
        Ok(())
    }

    /// After a committed [`revoke_everywhere_in`]: every server drops the
    /// access it has cached, and each role that lost a permission has its
    /// audit row.
    pub(crate) async fn revoked(&self, roles: &[RevokedGrants]) {
        if roles.is_empty() {
            return;
        }
        self.inner.permissions.invalidate_all();
        crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
        for role in roles {
            record_grants(
                &self.inner.audit,
                crate::tenant_scope::write_tenant(),
                role.role_id,
                &role.name,
                &role.diff,
            )
            .await;
        }
    }

    /// Find a role by ID.
    pub async fn find_by_id(&self, id: Uuid) -> Result<Option<Role>> {
        Role::find_by_id(&self.inner.pool, id).await
    }

    /// Find a role by its machine name.
    pub async fn find_by_machine_name(&self, machine_name: &str) -> Result<Option<Role>> {
        Role::find_by_machine_name(&self.inner.pool, machine_name).await
    }

    /// Find a role by its label.
    pub async fn find_by_name(&self, name: &str) -> Result<Option<Role>> {
        Role::find_by_name(&self.inner.pool, name).await
    }

    /// List all roles.
    pub async fn list(&self) -> Result<Vec<Role>> {
        Role::list(&self.inner.pool).await
    }

    /// Create a new role. The role and `role.created` commit together.
    pub async fn create(&self, name: &str) -> Result<Role> {
        self.create_role(None, name, false).await
    }

    /// Create a new role with the every permission setting (`is_admin`) as
    /// given. The role and `role.created` commit together.
    pub async fn create_with(&self, name: &str, is_admin: bool) -> Result<Role> {
        self.create_role(None, name, is_admin).await
    }

    /// Create a role, with the machine name given or one derived from the
    /// label and the every permission setting (`is_admin`) as given, and
    /// record it once. The role and `role.created` commit together.
    pub async fn create_role(
        &self,
        machine_name: Option<&str>,
        label: &str,
        is_admin: bool,
    ) -> Result<Role> {
        self.create_role_requiring(machine_name, label, is_admin, None)
            .await
    }

    /// [`Self::create_role`], requiring a second factor of the role's holders
    /// when `requires_second_factor` says so, and when it does not say, as a
    /// new role does by default ([`crate::models::role::requires_factor_by_default`]).
    /// A role made requiring one requires it by default (B676).
    pub async fn create_role_requiring(
        &self,
        machine_name: Option<&str>,
        label: &str,
        is_admin: bool,
        requires_second_factor: Option<bool>,
    ) -> Result<Role> {
        let mut tx = self.inner.pool.begin().await?;
        let mut role = match machine_name {
            Some(machine_name) => {
                Role::create_with_machine_name(&mut *tx, machine_name, label).await?
            }
            None => Role::create(&mut *tx, label).await?,
        };
        if is_admin && let Some(set) = Role::set_is_admin(&mut *tx, role.id, true).await? {
            role = set;
        }
        let mut event = role_event(SecurityEventKind::RoleCreated, role.id, &role.name);
        let required = requires_second_factor.unwrap_or_else(|| {
            crate::models::role::requires_factor_by_default(&role.machine_name, is_admin, false)
        });
        if required {
            Role::require_factor_by_default(&mut *tx, role.id).await?;
            role.requires_second_factor = Some(true);
            role.second_factor_by_default = true;
            event = event.detail("requires_second_factor_now", true);
        }
        self.inner.audit.security_in(&mut tx, event).await?;
        tx.commit().await?;
        info!(role_id = %role.id, machine_name = %role.machine_name, name = %role.name, "role created");
        self.record_role("create", role.id, &role.name).await;
        Ok(role)
    }

    /// Create a role with the machine name given. The role and `role.created`
    /// commit together.
    pub async fn create_with_machine_name(&self, machine_name: &str, label: &str) -> Result<Role> {
        self.create_role(Some(machine_name), label, false).await
    }

    /// Change a role's label. The machine name stays, so nothing that refers
    /// to the role is affected. The rename and `role.changed` commit together.
    pub async fn update(&self, id: Uuid, name: &str) -> Result<Option<Role>> {
        self.update_with(id, name, None).await
    }

    /// Update a role's name and, when `is_admin` is given, its every
    /// permission setting. Unticking the setting on the last role that gives
    /// an active user every permission is refused ([`AdminGuard`]); the
    /// change, its event and the check commit together.
    pub async fn update_with(
        &self,
        id: Uuid,
        name: &str,
        is_admin: Option<bool>,
    ) -> Result<Option<Role>> {
        self.update_requiring(id, name, is_admin, None).await
    }

    /// [`Self::update_with`], and whether the role requires a second factor
    /// when `requires_second_factor` is given. That one setting changes no
    /// session: it is read when somebody signs in.
    pub async fn update_requiring(
        &self,
        id: Uuid,
        name: &str,
        is_admin: Option<bool>,
        requires_second_factor: Option<bool>,
    ) -> Result<Option<Role>> {
        // The two implicit roles are held by nobody's assignment, so a role
        // property read from assignments would never reach their holders:
        // refuse it rather than advertise authority it cannot give.
        if is_admin == Some(true)
            && (id == crate::models::role::well_known::ANONYMOUS_ROLE_ID
                || id == crate::models::role::well_known::AUTHENTICATED_ROLE_ID)
        {
            anyhow::bail!(
                "the every permission setting cannot be turned on for a built-in role, \
                 which nobody is assigned"
            );
        }
        let mut tx = self.inner.pool.begin().await?;
        let guard = AdminGuard::begin(&mut tx).await?;
        let mut role = Role::update(&mut *tx, id, name).await?;
        // Set when the every permission setting changed, for the audit event.
        let mut property_change: Option<(bool, bool)> = None;
        if let (Some(is_admin), Some(current)) = (is_admin, role.as_ref())
            && current.is_admin != is_admin
        {
            property_change = Some((current.is_admin, is_admin));
            role = Role::set_is_admin(&mut *tx, id, is_admin).await?;
            if !is_admin {
                guard
                    .finish(
                        &mut tx,
                        "unticking the every permission setting on this role",
                    )
                    .await?;
            }
        }
        let mut factor_change: Option<(bool, bool)> = None;
        if let (Some(required), Some(current)) = (requires_second_factor, role.as_ref())
            && current.requires_factor() != required
        {
            factor_change = Some((!required, required));
            role = Role::set_requires_second_factor(&mut *tx, id, required).await?;
        } else if requires_second_factor.is_none()
            && property_change == Some((false, true))
            && let Some(current) = role.as_mut()
            && !current.requires_factor()
        {
            // A role given every permission requires a second factor, as one
            // made with it does, unless the same change says otherwise (B676).
            factor_change = Some((false, true));
            Role::require_factor_by_default(&mut *tx, id).await?;
            current.requires_second_factor = Some(true);
            current.second_factor_by_default = true;
        }
        if let Some(ref r) = role {
            let mut event = role_event(SecurityEventKind::RoleChanged, r.id, &r.name);
            if let Some((was, now)) = factor_change {
                event = event
                    .detail("requires_second_factor_was", was)
                    .detail("requires_second_factor_now", now);
            }
            if let Some((was, now)) = property_change {
                event = event.detail("was_admin", was).detail("is_admin", now);
            }
            self.inner.audit.security_in(&mut tx, event).await?;
        }
        tx.commit().await?;
        if let Some(ref r) = role {
            // Cached access carries machine names, which a rename leaves; the
            // cache is dropped anyway so nothing shows the old label.
            self.inner.permissions.invalidate_all();
            info!(role_id = %r.id, name = %r.name, "role updated");
            self.record_role("update", r.id, &r.name).await;
        }
        Ok(role)
    }

    /// Delete a role.
    ///
    /// Prevents deletion of well-known roles (anonymous, authenticated).
    /// Invalidates the entire permission cache because any user with this
    /// role will have different effective permissions after deletion. The
    /// delete and `role.deleted` commit together.
    pub async fn delete(&self, id: Uuid) -> Result<bool> {
        let mut tx = self.inner.pool.begin().await?;
        let guard = AdminGuard::begin(&mut tx).await?;
        let name = Role::find_by_id(&mut *tx, id)
            .await?
            .map(|r| r.name)
            .unwrap_or_default();
        let deleted = Role::delete(&mut *tx, id).await?;
        if deleted {
            guard.finish(&mut tx, "deleting this role").await?;
            self.inner
                .audit
                .security_in(
                    &mut tx,
                    role_event(SecurityEventKind::RoleDeleted, id, &name),
                )
                .await?;
        }
        tx.commit().await?;
        if deleted {
            self.inner.permissions.invalidate_all();
            info!(role_id = %id, "role deleted, permission cache invalidated");
            self.record_role("delete", id, &name).await;
        }
        Ok(deleted)
    }

    /// How many users hold a role.
    pub async fn member_count(&self, role_id: Uuid) -> Result<i64> {
        Role::member_count(&self.inner.pool, role_id).await
    }

    /// Get all permissions for a role.
    pub async fn get_permissions(&self, role_id: Uuid) -> Result<Vec<String>> {
        Role::get_permissions(&self.inner.pool, role_id).await
    }

    /// Add a permission to a role and invalidate the permission cache.
    pub async fn add_permission(&self, role_id: Uuid, permission: &str) -> Result<()> {
        let permission = permission.to_string();
        self.change_grants(role_id, move |tx| {
            Box::pin(async move {
                let added = Role::add_permission(tx, role_id, &permission).await?;
                Ok(GrantDiff {
                    granted: added.then_some(permission).into_iter().collect(),
                    revoked: Vec::new(),
                })
            })
        })
        .await
    }

    /// Remove a permission from a role and invalidate the permission cache.
    pub async fn remove_permission(&self, role_id: Uuid, permission: &str) -> Result<()> {
        let permission = permission.to_string();
        self.change_grants(role_id, move |tx| {
            Box::pin(async move {
                let removed = Role::remove_permission(tx, role_id, &permission).await?;
                Ok(GrantDiff {
                    granted: Vec::new(),
                    revoked: removed.then_some(permission).into_iter().collect(),
                })
            })
        })
        .await
    }

    /// Bulk-update permissions for a role.
    ///
    /// Computes the diff between current and desired permissions, applies
    /// adds/removes, and invalidates the permission cache once. The grants
    /// and `role.permissions_changed` commit together.
    pub async fn save_permissions(&self, role_id: Uuid, desired: &[String]) -> Result<()> {
        // The set arithmetic lives on the model, because `config import` needs the
        // same replace semantics and two implementations of it would drift. What
        // this wrapper adds is the cache invalidation, which is a service concern:
        // the import CLI runs in its own process and has no cache to invalidate.
        let desired = desired.to_vec();
        self.change_grants(role_id, move |tx| {
            Box::pin(async move { Role::set_permissions(tx, role_id, &desired).await })
        })
        .await
    }

    /// Update a role's permissions **within a known subset**, leaving any
    /// permission outside `rendered` exactly as it was.
    ///
    /// What the permission grid saves with. See
    /// [`Role::set_permissions_within`] for why a partial view of the
    /// permission universe must not replace the whole set.
    pub async fn save_permissions_within(
        &self,
        role_id: Uuid,
        desired: &[String],
        rendered: &std::collections::HashSet<String>,
    ) -> Result<()> {
        let desired = desired.to_vec();
        let rendered = rendered.clone();
        self.change_grants(role_id, move |tx| {
            Box::pin(async move {
                Role::set_permissions_within(tx, role_id, &desired, Some(&rendered)).await
            })
        })
        .await
    }

    /// [`Self::save_permissions_within`] for several roles at once, as the
    /// permission grid saves: every role's grants and every
    /// `role.permissions_changed` commit together, so a save either changes
    /// what the form asked for on every role or changes nothing.
    ///
    /// # Errors
    ///
    /// When any write or event fails; then no role's grants changed.
    pub async fn save_grid(
        &self,
        desired: &[(Uuid, Vec<String>)],
        rendered: &std::collections::HashSet<String>,
    ) -> Result<()> {
        let mut tx = self.inner.pool.begin().await?;
        let mut changes = Vec::new();
        for (role_id, wanted) in desired {
            let diff =
                Role::set_permissions_within(&mut tx, *role_id, wanted, Some(rendered)).await?;
            changes.push((
                *role_id,
                self.grants_event_in(&mut tx, *role_id, diff).await?,
            ));
        }
        tx.commit().await?;
        self.inner.permissions.invalidate_all();
        // A permission change is site-wide (B303): what any page lets a
        // viewer see or do can depend on it.
        crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
        for (role_id, change) in changes {
            self.record_grants(role_id, change).await;
        }
        Ok(())
    }

    /// Revoke the field permissions of a deleted field (or, with `None`, of
    /// all of a type's fields) from the roles it concerned (B531): on a site's
    /// own host that site's, else [`Role::revoke_field_permissions`] says
    /// which.
    pub async fn revoke_field_permissions(
        &self,
        item_type: &str,
        field: Option<&str>,
    ) -> Result<()> {
        let site = crate::tenant_scope::site_host_tenant();
        let mut tx = self.inner.pool.begin().await?;
        // A site being made copies the network's roles, their field grants
        // with them, which this cannot see until it commits. A network
        // field's deletion waits for every one under way and holds off the
        // next, as a network type's does (`ItemType::delete`), so no copy
        // keeps a grant of the field.
        if site.is_none() {
            sqlx::query("SELECT pg_advisory_xact_lock(96, 2)")
                .execute(&mut *tx)
                .await
                .context("failed to wait for the sites being made")?;
        }
        let revoked = Role::revoke_field_permissions(&mut *tx, item_type, field, site).await?;
        tx.commit().await?;
        if revoked > 0 {
            self.inner.permissions.invalidate_all();
            // A field a role could see may be gone from its pages (B644).
            crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
        }
        Ok(())
    }

    /// Get all roles for a user.
    pub async fn get_user_roles(&self, user_id: Uuid) -> Result<Vec<Role>> {
        Role::get_user_roles(&self.inner.pool, user_id).await
    }

    /// Assign a role to a user and invalidate that user's permission cache.
    /// The assignment and `user.roles_changed` commit together.
    pub async fn assign_to_user(&self, user_id: Uuid, role_id: Uuid) -> Result<()> {
        let mut tx = self.inner.pool.begin().await?;
        let change = self.assign_in(&mut tx, user_id, role_id).await?;
        tx.commit().await?;
        self.membership_committed(user_id, change.as_ref()).await;
        Ok(())
    }

    /// Remove a role from a user and invalidate that user's permission cache.
    /// The removal and `user.roles_changed` commit together.
    pub async fn remove_from_user(&self, user_id: Uuid, role_id: Uuid) -> Result<()> {
        let mut tx = self.inner.pool.begin().await?;
        let change = self.remove_in(&mut tx, user_id, role_id).await?;
        tx.commit().await?;
        self.membership_committed(user_id, change.as_ref()).await;
        Ok(())
    }

    /// The roles the People screens offer here: the network's, or on a
    /// site's own host the ones that site may give
    /// ([`site_roles::assignable_roles`]).
    ///
    /// # Errors
    ///
    /// When the roles cannot be read.
    pub async fn offered(&self) -> Result<Vec<Role>> {
        match people::site() {
            Some(site) => site_roles::assignable_roles(&self.inner.pool, site).await,
            None => self.list().await,
        }
    }

    /// The ids of the roles `user_id` holds, of those [`Self::offered`]
    /// here.
    ///
    /// # Errors
    ///
    /// When the roles cannot be read.
    pub async fn held(&self, user_id: Uuid) -> Result<std::collections::HashSet<Uuid>> {
        Ok(match people::site() {
            Some(site) => site_roles::held_roles(&self.inner.pool, site, &[user_id])
                .await?
                .into_iter()
                .map(|(_, role)| role)
                .collect(),
            None => self
                .get_user_roles(user_id)
                .await?
                .into_iter()
                .map(|r| r.id)
                .collect(),
        })
    }

    /// The label of every role each of `users` holds here, as `(account,
    /// label)` by label, in one query for a page of the people list.
    ///
    /// # Errors
    ///
    /// When the roles cannot be read.
    pub async fn labels_for(
        &self,
        users: &[Uuid],
        offered: &[Role],
    ) -> Result<Vec<(Uuid, String)>> {
        let Some(site) = people::site() else {
            return Role::names_for_users(&self.inner.pool, users).await;
        };
        let held = site_roles::held_roles(&self.inner.pool, site, users).await?;
        // By the offered roles' order, which is by label.
        Ok(offered
            .iter()
            .flat_map(|role| {
                held.iter()
                    .filter(|(_, id)| *id == role.id)
                    .map(|(user, _)| (*user, role.name.clone()))
            })
            .collect())
    }

    /// Give or take `role`, one [`Self::offered`] here, on `tx`: the
    /// network's role through [`Self::assign_in`] or [`Self::remove_in`], a
    /// site's own through its membership, with the same event. The last
    /// administrator and the last owner of a site are refused.
    ///
    /// # Errors
    ///
    /// When a statement fails or the change is refused; the caller's
    /// transaction must then roll back.
    pub async fn set_membership_in(
        &self,
        tx: &mut sqlx::PgConnection,
        user_id: Uuid,
        role: &Role,
        wanted: bool,
    ) -> Result<Option<MembershipChange>> {
        let Some(site) = people::site() else {
            return if wanted {
                self.assign_in(tx, user_id, role.id).await
            } else {
                self.remove_in(tx, user_id, role.id).await
            };
        };
        let changed = if wanted {
            site_roles::give_role_in(&mut *tx, site, user_id, role.id).await?
        } else {
            site_roles::take_role_in(&mut *tx, site, user_id, role.id).await?
        };
        if !changed {
            return Ok(None);
        }
        let change = if wanted { "added" } else { "removed" };
        named_membership_event_in(&self.inner.audit, tx, user_id, role.id, &role.name, change)
            .await?;
        Ok(Some(MembershipChange {
            role_id: role.id,
            name: role.name.clone(),
            change,
        }))
    }

    /// Assign a role to a user on `tx`, the caller's transaction, writing
    /// `user.roles_changed` there when this assigned it. Whether it did is the
    /// insert's own answer, not an earlier read, so a membership a concurrent
    /// request removed meanwhile is still recorded when this puts it back.
    ///
    /// Returns the change, for [`Self::membership_committed`] once `tx` has
    /// committed; `None` when the user already held the role.
    pub async fn assign_in(
        &self,
        tx: &mut sqlx::PgConnection,
        user_id: Uuid,
        role_id: Uuid,
    ) -> Result<Option<MembershipChange>> {
        if !Role::assign_to_user(&mut *tx, user_id, role_id).await? {
            return Ok(None);
        }
        let name = membership_event_in(&self.inner.audit, tx, user_id, role_id, "added").await?;
        Ok(Some(MembershipChange {
            role_id,
            name,
            change: "added",
        }))
    }

    /// [`Self::assign_in`] for a removal: `user.roles_changed` is written
    /// when this removed the role, and `None` returned when the user did not
    /// hold it.
    pub async fn remove_in(
        &self,
        tx: &mut sqlx::PgConnection,
        user_id: Uuid,
        role_id: Uuid,
    ) -> Result<Option<MembershipChange>> {
        let guard = AdminGuard::begin(tx).await?;
        if !Role::remove_from_user(&mut *tx, user_id, role_id).await? {
            return Ok(None);
        }
        guard
            .finish(tx, "removing this role from this user")
            .await?;
        let name = membership_event_in(&self.inner.audit, tx, user_id, role_id, "removed").await?;
        Ok(Some(MembershipChange {
            role_id,
            name,
            change: "removed",
        }))
    }

    /// What follows a committed membership change made with
    /// [`Self::assign_in`] or [`Self::remove_in`]: the user's permission cache
    /// is dropped, and the content audit row written.
    pub async fn membership_committed(&self, user_id: Uuid, change: Option<&MembershipChange>) {
        self.inner.permissions.invalidate_user(user_id);
        if let Some(change) = change {
            record_membership(
                &self.inner.audit,
                user_id,
                change.role_id,
                &change.name,
                change.change,
            )
            .await;
        }
    }

    /// Get all permissions for a user (aggregated from all their roles).
    pub async fn get_user_permissions(&self, user_id: Uuid) -> Result<Vec<String>> {
        Role::get_user_permissions(&self.inner.pool, user_id).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use crate::models::role::well_known;

    #[test]
    fn well_known_role_ids_are_distinct() {
        assert_ne!(
            well_known::ANONYMOUS_ROLE_ID,
            well_known::AUTHENTICATED_ROLE_ID
        );
    }

    /// The set arithmetic `save_permissions` performs, tested against the real
    /// function.
    ///
    /// Both of these tests used to reimplement the diff in their own bodies, which
    /// meant they asserted that two `HashSet` differences agree with each other
    /// and would have passed with `save_permissions` deleted.
    #[test]
    fn permission_diff_adds_and_revokes() {
        let current = strings(&["read", "write", "delete"]);
        let desired = strings(&["read", "execute"]);

        let (to_add, to_remove) = crate::models::role::permission_diff(&current, &desired);

        assert_eq!(to_add, strings(&["execute"]));
        assert_eq!(
            to_remove,
            strings(&["delete", "write"]),
            "both dropped permissions are revoked, and the order is deterministic"
        );
    }

    #[test]
    fn permission_diff_of_an_unchanged_set_is_empty() {
        let current = strings(&["read", "write"]);
        let desired = strings(&["write", "read"]);

        let (to_add, to_remove) = crate::models::role::permission_diff(&current, &desired);

        assert!(to_add.is_empty(), "no permissions should be added");
        assert!(to_remove.is_empty(), "no permissions should be removed");
    }

    /// Replace semantics: an empty desired set revokes everything.
    #[test]
    fn permission_diff_to_an_empty_set_revokes_all() {
        let current = strings(&["read", "write"]);
        let (to_add, to_remove) = crate::models::role::permission_diff(&current, &[]);
        assert!(to_add.is_empty());
        assert_eq!(to_remove, strings(&["read", "write"]));
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| (*v).to_string()).collect()
    }
}
