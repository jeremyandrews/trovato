//! The `system` service account: who background work acts as.
//!
//! Cron, the queue worker and plugin background calls act as a real account, a
//! blocked `users` row marked `service_kind = 'system'`, one per tenant. It
//! holds the `system` role (or, on a site, the site's own `system` role) and
//! only what that role grants: being background bypasses nothing. An operator
//! changes what background work may do by editing the role like any other.
//!
//! [`context`] builds the principal. It costs two statements (the account, and
//! its role grants); [`context_or_unloaded`], which background dispatches use,
//! reuses it per tenant until the permission cache is cleared, so a dispatch on
//! the request path costs none once warm.

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::user::{ServiceKind, User};
use crate::tap::UserContext;

/// The permissions the `system` account of `tenant` holds, read from its roles.
///
/// On the network (the default tenant) they are its network roles'; on a site,
/// the site's own `system` role, which only that site's `system` account holds.
/// A network account's roles grant nothing on a site, whose own `system` account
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
          WHERE r.tenant_id = $2 AND r.machine_name = 'system' AND $2 <> $3 \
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
/// outside a site scope): the `system` account holding its role's grants.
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
/// Reused from a per tenant cache, so a dispatch on the request path costs no
/// statement once warm; cleared whenever the permission cache is. The failure
/// is logged and fails closed: the unloaded principal holds no permission, so
/// background work that could not load its account does nothing it was not
/// granted rather than something it should not. It is not cached.
pub async fn context_or_unloaded(pool: &PgPool) -> UserContext {
    let key = key(pool, crate::tenant_scope::write_tenant());
    if let Some(hit) = cached(&key) {
        return hit;
    }
    match context(pool).await {
        Ok(context) => {
            remember(key, &context);
            context
        }
        Err(e) => {
            tracing::warn!(error = %e, "could not load the system account, background work holds no permission");
            UserContext::system_unloaded()
        }
    }
}

/// The principal for the service account `account` acting on `tenant`: it
/// holds what its roles grant there, and nothing at all when the account belongs
/// to another tenant. A network `system` account therefore grants nothing on a
/// site's host (BG56 isolation); the site's own `system` account is the one that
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

/// How long a built principal is reused when no permission change clears it
/// sooner: a backstop for a grant edited by hand in the database.
const CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// The built principal of each tenant's `system` account, so background
/// dispatches on the request path (a vote's tap, a ranked gather, a group
/// event, an upload's scan) cost no statement once warm. Cleared with the
/// permission cache ([`clear_cached`]), here and, through the generation
/// bump, on every other server.
static CACHED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<CacheKey, (std::time::Instant, UserContext)>>,
> = std::sync::LazyLock::new(Default::default);

/// A cache entry's key: the database (a process may hold pools on more than
/// one, as tests do) and the tenant.
type CacheKey = (Option<String>, Uuid);

fn key(pool: &PgPool, tenant: Uuid) -> CacheKey {
    (
        pool.connect_options().get_database().map(str::to_string),
        tenant,
    )
}

fn cached(key: &CacheKey) -> Option<UserContext> {
    let map = CACHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.get(key)
        .filter(|(at, _)| at.elapsed() < CACHE_TTL)
        .map(|(_, context)| context.clone())
}

fn remember(key: CacheKey, context: &UserContext) {
    CACHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, (std::time::Instant::now(), context.clone()));
}

/// Forget every built `system` principal: a role's grants changed. Called by
/// the permission service whenever it clears its own cache.
pub fn clear_cached() {
    CACHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

/// Forget `tenant`'s built `system` principal: a site's grants changed.
pub fn clear_cached_tenant(tenant: Uuid) {
    CACHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|(_, t), _| *t != tenant);
}
