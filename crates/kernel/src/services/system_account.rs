//! The `system` service account: who background work acts as.
//!
//! Cron, the queue worker and plugin background calls act as a real account, a
//! blocked `users` row marked `service_kind = 'system'`, one per tenant. It
//! holds the `system` role (or, on a blog, the blog's own `system` role) and
//! only what that role grants: being background bypasses nothing. An operator
//! changes what background work may do by editing the role like any other.
//!
//! [`context`] builds the principal. It costs two statements (the account, and
//! its role grants) and is built per background dispatch or per job drain, never
//! per web request.

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::user::{ServiceKind, User};
use crate::tap::UserContext;

/// The permissions the `system` account of `tenant` holds, read from its roles.
///
/// On the network (the default tenant) they are its network roles'; on a blog,
/// the blog's own `system` role, which only that blog's `system` account holds.
/// A network account's roles grant nothing on a blog, whose own `system` account
/// is the one that acts there.
async fn grants(conn: &mut sqlx::PgConnection, account: Uuid, tenant: Uuid) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT rp.permission FROM role_permissions rp \
           JOIN user_roles ur ON ur.role_id = rp.role_id \
          WHERE ur.user_id = $1 AND $2 = $3 \
            AND EXISTS (SELECT 1 FROM users u WHERE u.id = $1 AND u.tenant_id = $2) \
         UNION \
         SELECT rp.permission FROM role_permissions rp \
           JOIN roles r ON r.id = rp.role_id \
          WHERE r.tenant_id = $2 AND r.local_name = 'system' AND $2 <> $3 \
            AND EXISTS (SELECT 1 FROM users u WHERE u.id = $1 AND u.tenant_id = $2 AND u.service_kind = 'system')",
    )
    .bind(account)
    .bind(tenant)
    .bind(crate::models::tenant::DEFAULT_TENANT_ID)
    .fetch_all(conn)
    .await
    .context("failed to read the system role's grants")
}

/// The principal of background work for the request's tenant (the network
/// outside a blog scope): the `system` account holding its role's grants.
///
/// # Errors
///
/// Fails when the account or its grants cannot be read, or the account cannot
/// be created for a tenant that has none.
pub async fn context(pool: &PgPool) -> Result<UserContext> {
    let tenant = crate::tenant_scope::write_tenant();
    let mut conn = pool
        .acquire()
        .await
        .context("failed to acquire a connection for the system account")?;
    let account = User::service_account_id(&mut conn, tenant, ServiceKind::System).await?;
    let permissions = grants(&mut conn, account, tenant).await?;
    Ok(UserContext::system(account, permissions))
}

/// The id of `tenant`'s `system` account, for a write that names an author.
///
/// # Errors
///
/// Fails when the account cannot be read or created.
pub async fn account_id(pool: &PgPool, tenant: Uuid) -> Result<Uuid> {
    let mut conn = pool
        .acquire()
        .await
        .context("failed to acquire a connection for the system account")?;
    User::service_account_id(&mut conn, tenant, ServiceKind::System).await
}

/// [`context`], or the unloaded system principal when it cannot be built.
///
/// The failure is logged and fails closed: the unloaded principal holds no
/// permission, so background work that could not load its account does nothing
/// it was not granted rather than something it should not.
pub async fn context_or_unloaded(pool: &PgPool) -> UserContext {
    match context(pool).await {
        Ok(context) => context,
        Err(e) => {
            tracing::warn!(error = %e, "could not load the system account, background work holds no permission");
            UserContext::system_unloaded()
        }
    }
}

/// The principal for the service account `account` acting on `tenant`: it
/// holds what its roles grant there, and nothing at all when the account belongs
/// to another tenant. A network `system` account therefore grants nothing on a
/// blog's host (BG56 isolation); the blog's own `system` account is the one that
/// acts there.
///
/// # Errors
///
/// Fails when the grants cannot be read.
pub async fn context_of(pool: &PgPool, account: Uuid, tenant: Uuid) -> Result<UserContext> {
    let mut conn = pool
        .acquire()
        .await
        .context("failed to acquire a connection for the system account")?;
    let permissions = grants(&mut conn, account, tenant).await?;
    Ok(UserContext::system(account, permissions))
}
