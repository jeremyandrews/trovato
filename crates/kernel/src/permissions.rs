//! Permission checking service with TTL-based caching.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use moka::sync::Cache;
use sqlx::PgPool;
use uuid::Uuid;

use crate::cache::generation::{CacheKind, bump};
use crate::metrics::{CacheName, Metrics};
use crate::models::role::well_known;
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::models::{Role, User};

/// Maximum entries in the permission cache.
const MAX_CAPACITY: u64 = 10_000;

/// What a user's roles give them: the permissions, and the names of the roles
/// themselves.
///
/// Loaded and cached as one entry, because both are read on the same requests
/// (every render builds a [`UserContext`](crate::tap::UserContext) carrying
/// both) and both change on the same writes.
#[derive(Debug, Clone)]
pub struct UserAccess {
    /// Every permission the user's roles grant (no administrator bypass).
    pub permissions: HashSet<String>,
    /// The names of the user's roles: `anonymous user` for the anonymous user;
    /// every assigned role plus `authenticated user` for anyone signed in.
    /// On a site these are the user's effective roles there: the network wide
    /// ones plus those assigned on that site (hosted tenancy part 8).
    pub roles: Arc<Vec<String>>,
    /// The network wide roles alone (with `authenticated user` or `anonymous
    /// user`), whatever site the request is for: what network settings that
    /// name roles (the per-user rate limit) read, so a site role named like a
    /// network role is never mistaken for it there.
    pub network_roles: Arc<Vec<String>>,
    /// Whether the user holds a role with `is_admin`, and so every
    /// permission. Outside a site that is a network role; on a site's host
    /// only a role of that site counts, never a network role (hosted tenancy
    /// V5). Cached with the rest, so it costs no query of its own.
    pub is_admin: bool,
    /// Whether `is_admin` came from one of the site's own roles, on a site's
    /// host: then the user holds everything a site role may hold there and no
    /// network only permission ([`crate::models::role::administrator_holds`]).
    pub site_admin: bool,
}

/// Permission service with TTL-based cached lookups.
#[derive(Clone)]
pub struct PermissionService {
    inner: Arc<PermissionServiceInner>,
}

struct PermissionServiceInner {
    /// Cache of (site, user_id) -> permissions and role names (TTL-bounded).
    ///
    /// Read by context building on every request, and by the per-user rate
    /// limit, which runs on every authenticated request and must not cost a
    /// query each. The site is [`crate::tenant_scope::tenant`], `None`
    /// outside a `host` mode request, so what a user was found to hold on one
    /// site is never answered on another (hosted tenancy part 4).
    user_cache: Cache<(Option<Uuid>, Option<Uuid>), UserAccess>,

    /// Database pool for cache misses.
    pool: PgPool,

    /// Counts `user_cache` hits and misses.
    metrics: Arc<Metrics>,
}

impl PermissionService {
    /// Create a new permission service.
    pub fn new(pool: PgPool, ttl: Duration, metrics: Arc<Metrics>) -> Self {
        Self {
            inner: Arc::new(PermissionServiceInner {
                user_cache: Cache::builder()
                    .max_capacity(MAX_CAPACITY)
                    .time_to_live(ttl)
                    .support_invalidation_closures()
                    .build(),
                pool,
                metrics,
            }),
        }
    }

    /// Check if a user has a specific permission.
    ///
    /// - Admin users always return true.
    /// - Anonymous users check only the anonymous role (on a site's own host,
    ///   the site's own, with the network's network only grants).
    /// - Authenticated users check their assigned roles + authenticated role
    ///   (on a site's own host, the site's own, likewise).
    pub async fn user_has_permission(&self, user: &User, permission: &str) -> Result<bool> {
        // The decision is `permission_model::Principal::allows`; this loads
        // only what it needs. A token reads the roles fresh, so
        // a role removed in another process takes effect on the very next
        // call.
        let access = if user.credential_grant.is_some() {
            self.user_access_fresh(user).await?
        } else {
            self.user_access(user).await?
        };
        let principal = principal_of_user(user, access.is_admin);
        if access.site_admin && !crate::models::role::administrator_holds(permission) {
            // A site's administrator holds nothing of the network's by that
            // role, whatever credential they use; only what the roles list.
            return Ok(principal.in_scope(permission) && access.permissions.contains(permission));
        }
        if principal.is_admin() {
            return Ok(true);
        }
        if !principal.in_scope(permission) {
            return Ok(false);
        }
        if matches!(principal.kind, crate::permission_model::Kind::Admin { .. }) {
            // An administrator through a narrower token holds the scope.
            return Ok(true);
        }
        Ok(principal.allows(|p| access.permissions.contains(p), permission))
    }

    /// Whether `user` holds a role with `is_admin` and so every permission
    /// here, from the cached access. The one answer to "is this an
    /// administrator" for the handlers that gate on it.
    ///
    /// A request that came in by an API token without `full` is not an
    /// administrator here (the token narrows the rights, B419c). Fails
    /// closed: an access that cannot be loaded is `false`.
    pub async fn is_administrator(&self, user: &User) -> bool {
        if user.is_service() {
            return false;
        }
        if let Some(grant) = &user.credential_grant
            && !grant.is_full()
        {
            return false;
        }
        let access = if user.credential_grant.is_some() {
            self.user_access_fresh(user).await
        } else {
            self.user_access(user).await
        };
        // A site's own administrator role is not the network's: the gates that
        // ask this (`require_admin`) guard the install, not one site.
        access.map(|a| a.is_admin && !a.site_admin).unwrap_or(false)
    }

    /// All permissions for a user, served from the TTL cache when it is warm.
    ///
    /// The same set [`load_user_permissions`](Self::load_user_permissions)
    /// returns, memoized for the cache TTL and invalidated by `RoleService` on
    /// every role or permission change (the invariant list in `services::role`
    /// enumerates them).
    ///
    /// Context building goes through here rather than straight to the database
    /// because one request needs the viewer's permissions more than once: a read
    /// handler builds a context for its access check, and `inject_site_context`
    /// builds one to filter navigation. Neither should pay a second round trip
    /// for an answer the other just fetched — a loader that is expensive to call
    /// is a loader someone eventually replaces with a literal permission list.
    pub async fn user_permissions(&self, user: &User) -> Result<HashSet<String>> {
        Ok(self.user_access(user).await?.permissions)
    }

    /// The anonymous role's permissions, through the same cache as everyone's:
    /// on a site's own host what the anonymous visitor holds there (the
    /// site's own `anonymous user` role, BG52b).
    pub async fn anonymous_permissions(&self) -> Result<HashSet<String>> {
        Ok(self.access_for(None).await?.permissions)
    }

    /// A user's permissions and role names, served from the TTL cache when it
    /// is warm, loaded together when it is not.
    ///
    /// Same lifetime and invalidation as [`user_permissions`](Self::user_permissions),
    /// which reads the same entry: a warm cache costs no query for either.
    pub async fn user_access(&self, user: &User) -> Result<UserAccess> {
        self.access_for(Some(user.id)).await
    }

    /// The cached entry for `user_id`, loading it on a miss.
    async fn access_for(&self, account: Option<Uuid>) -> Result<UserAccess> {
        let key = (crate::tenant_scope::tenant(), account);
        if let Some(cached) = self
            .inner
            .metrics
            .cache_lookup(CacheName::Permissions, self.inner.user_cache.get(&key))
        {
            return Ok(cached);
        }

        self.load_access(account).await
    }

    /// A user's access read from the database now, bypassing the cache and
    /// refreshing it. A token request uses this, so a role removed in another
    /// process takes effect on the very next call, not when the cache entry
    /// or the cross process invalidation catches up.
    pub async fn user_access_fresh(&self, user: &User) -> Result<UserAccess> {
        self.load_access(Some(user.id)).await
    }

    /// The anonymous visitor's access read from the database now, bypassing
    /// the cache and refreshing it.
    pub async fn anonymous_access_fresh(&self) -> Result<UserAccess> {
        self.load_access(None).await
    }

    async fn load_access(&self, account: Option<Uuid>) -> Result<UserAccess> {
        crate::shallow::shallow(self.load_access_boxed(account)).await
    }

    /// `load_access`'s body, boxed by it (`crate::shallow`).
    async fn load_access_boxed(&self, account: Option<Uuid>) -> Result<UserAccess> {
        let key = (crate::tenant_scope::tenant(), account);
        let on_site = self.site_assignments(account).await?;
        let mut permissions = self.load_permissions(account).await?;
        let mut network_admin = false;
        let network_roles = if let Some(user_id) = account {
            let held = Role::get_user_roles(&self.inner.pool, user_id).await?;
            network_admin = held.iter().any(|role| role.is_admin);
            let mut names: Vec<String> = held.into_iter().map(|role| role.machine_name).collect();
            names.push(well_known::AUTHENTICATED_MACHINE_NAME.to_string());
            names
        } else {
            vec![well_known::ANONYMOUS_MACHINE_NAME.to_string()]
        };
        // A network role with `is_admin` holds everything outside a site and
        // nothing on a site's host; a site's own role with it holds
        // everything on that site only.
        // A network role held by an account that itself belongs to the site holds
        // on that site as the account flag did; a network account visiting
        // grants nothing. Live data cannot reach this (a site's account cannot
        // be given a network role, `user_roles_network_account`); it is the state
        // a test makes by moving an administrator onto a site. Read only for a
        // holder of such a role on a site, so no other load pays for it.
        let home_account = match (Self::site(), account) {
            (Some(site), Some(user_id)) if network_admin => {
                sqlx::query_scalar::<_, bool>("SELECT tenant_id = $2 FROM users WHERE id = $1")
                    .bind(user_id)
                    .bind(site)
                    .fetch_optional(&self.inner.pool)
                    .await?
                    .unwrap_or(false)
            }
            _ => false,
        };
        let mut is_admin = (Self::site().is_none() || home_account) && network_admin;
        let mut site_admin = false;
        let network_roles = Arc::new(network_roles);
        let roles = match on_site {
            Some(on_site) => {
                is_admin |= on_site.is_admin;
                site_admin = on_site.is_admin;
                permissions.extend(on_site.permissions);
                let mut names = network_roles.to_vec();
                for role in on_site.roles {
                    if !names.contains(&role) {
                        names.push(role);
                    }
                }
                Arc::new(names)
            }
            None => Arc::clone(&network_roles),
        };
        let access = UserAccess {
            permissions,
            roles,
            network_roles,
            is_admin,
            site_admin,
        };
        self.inner.user_cache.insert(key, access.clone());
        Ok(access)
    }

    /// Load all permissions for a user from the database, bypassing the cache.
    ///
    /// Returns the raw role-based permission set (does **not** include the
    /// implicit admin bypass). Callers building a
    /// [`UserContext`](crate::tap::UserContext) for an administrator pass the
    /// set to [`UserContext::administrator`](crate::tap::UserContext::administrator),
    /// which carries the column rather than adding anything to the set.
    ///
    /// On a site the set includes what the user is assigned there, exactly as
    /// the cached [`user_permissions`](Self::user_permissions) does.
    pub async fn load_user_permissions(&self, user: &User) -> Result<HashSet<String>> {
        let on_site = self.site_assignments(Some(user.id)).await?;
        let mut permissions = self.load_permissions(Some(user.id)).await?;
        if let Some(on_site) = on_site {
            permissions.extend(on_site.permissions);
        }
        Ok(permissions)
    }

    /// The site of the request, `None` outside a site: a single site and the
    /// network host's default tenant, which holds no site roles.
    fn site() -> Option<Uuid> {
        crate::tenant_scope::tenant().filter(|site| *site != DEFAULT_TENANT_ID)
    }

    /// What a signed in user holds on the request's site from the site's own
    /// roles (its `authenticated user` role and their assignments there), or
    /// `None` outside a site and for an anonymous visitor: then nothing is
    /// read, so a single site's load is exactly the statements it always ran.
    async fn site_assignments(
        &self,
        account: Option<Uuid>,
    ) -> Result<Option<crate::models::role::SiteAssignments>> {
        match (Self::site(), account) {
            (Some(site), Some(user_id)) => Ok(Some(
                Role::site_assignments(&self.inner.pool, user_id, site).await?,
            )),
            _ => Ok(None),
        }
    }

    /// The permission set behind [`load_user_permissions`](Self::load_user_permissions),
    /// keyed by id so the cache can load it for a caller holding only an id.
    async fn load_permissions(&self, account: Option<Uuid>) -> Result<HashSet<String>> {
        let mut permissions = HashSet::new();

        // Note: Uses Role model directly (not RoleService) because
        // PermissionService is initialized before RoleService in AppState.
        // These are read-only lookups with no cache invalidation needed.
        //
        // On a site's own host the two implicit roles are the site's own
        // (BG52b): the network's grant only what no site role may hold there,
        // and the site's roles the rest, read in the statement the network's
        // role is read in off a site (the anonymous visitor) or in
        // `site_assignments` (a signed in account), so a load costs the
        // statements it always did.
        let site = Self::site();
        if let Some(user_id) = account {
            // The user's own network roles, on every site alike, but for what
            // each site decides for itself.
            let user_perms = Role::get_user_permissions(&self.inner.pool, user_id).await?;
            permissions.extend(user_perms.into_iter().filter(|permission| {
                site.is_none() || crate::models::role::network_role_reaches_sites(permission)
            }));

            // Every signed in user also holds the network's authenticated
            // role: everything it grants off a site, its network only
            // permissions on one.
            let auth_perms =
                Role::get_permissions(&self.inner.pool, well_known::AUTHENTICATED_ROLE_ID).await?;
            permissions.extend(auth_perms.into_iter().filter(|permission| {
                site.is_none_or(|site| {
                    crate::models::role::implicit_grant_holds_on_site(true, site, permission)
                })
            }));
        } else {
            let anon_perms = match site {
                Some(site) => Role::site_anonymous_permissions(&self.inner.pool, site).await?,
                None => {
                    Role::get_permissions(&self.inner.pool, well_known::ANONYMOUS_ROLE_ID).await?
                }
            };
            permissions.extend(anon_perms);
        }

        Ok(permissions)
    }

    /// Build a request-scoped [`UserContext`](crate::tap::UserContext) carrying
    /// this user's **real** permissions.
    ///
    /// This is the one place that turns a loaded [`User`] into a context, and
    /// every request path should reach a context through it (directly, or
    /// through the `routes::helpers` wrappers that add the session lookup and
    /// the web failure policy). Building a context from a literal permission
    /// list instead is the defect class that broke the front page for every
    /// logged-out visitor: the list looks like a permission model and is not
    /// one.
    ///
    /// Three things it gets right that a literal list cannot:
    ///
    /// - The permissions are the user's own, loaded from their roles, and
    ///   nothing else: an administrator's set is not replaced or padded, so a
    ///   plugin asking what this user's roles grant gets the truth.
    /// - An administrator carries the role property on the context
    ///   itself, through
    ///   [`UserContext::administrator`](crate::tap::UserContext::administrator).
    ///   [`UserContext::can`](crate::tap::UserContext::can) is what reads it.
    /// - The anonymous user's context is built from
    ///   [`UserContext::anonymous`](crate::tap::UserContext::anonymous) rather
    ///   than `authenticated`, so it can never be mistaken for the kernel
    ///   background principal (P11c / D-40).
    ///
    /// **Fails closed**: a permission-load error is returned, not swallowed
    /// into an empty set. Callers that cannot propagate an error must choose a
    /// policy explicitly and say so — see
    /// [`routes::helpers::permissions_or_deny_all`](crate::routes::helpers::permissions_or_deny_all).
    /// [`user_context`](Self::user_context) read from the database, not the
    /// cache: for a credential whose rights must be current on every call.
    pub async fn user_context_fresh(&self, user: &User) -> Result<crate::tap::UserContext> {
        let access = self.user_access_fresh(user).await?;
        Ok(
            context_from_permissions(user, access.permissions, access.is_admin)
                .with_site_admin(access.site_admin)
                .with_roles(access.roles.to_vec()),
        )
    }

    /// A user's permissions as the cache holds them.
    pub async fn user_context(&self, user: &User) -> Result<crate::tap::UserContext> {
        let access = self.user_access(user).await?;
        Ok(
            context_from_permissions(user, access.permissions, access.is_admin)
                .with_site_admin(access.site_admin)
                .with_roles(access.roles.to_vec()),
        )
    }

    /// The names of the network wide roles a user holds: every role assigned
    /// to them network wide, plus the `authenticated user` role every
    /// signed-in user has. Never a role assigned on one site: its caller, the
    /// per-user rate limit, reads network settings that name roles.
    ///
    /// Read from the same cache entry as the permissions, because its caller is
    /// the per-user rate limit, which runs on every authenticated request.
    pub async fn user_role_names(&self, user_id: Uuid) -> Result<Arc<Vec<String>>> {
        Ok(self.access_for(Some(user_id)).await?.network_roles)
    }

    /// Invalidate the cache for a specific user, here and on every other server.
    ///
    /// Call this when a user's roles or permissions change, after the write
    /// commits. Every site's entry for the user goes. Other servers clear
    /// their whole permission cache.
    pub fn invalidate_user(&self, user_id: Uuid) {
        // Infallible: the cache is built with invalidation closures.
        let _ = self
            .inner
            .user_cache
            .invalidate_entries_if(move |(_, user), _| *user == Some(user_id));
        bump(CacheKind::Permissions);
    }

    /// Invalidate the entire cache, here and on every other server.
    ///
    /// Call this when role permissions change, after the write commits.
    pub fn invalidate_all(&self) {
        self.clear_local();
        bump(CacheKind::Permissions);
    }

    /// Clear this server's cache only: what another server's bump does here.
    pub fn clear_local(&self) {
        self.inner.user_cache.invalidate_all();
        crate::services::system_account::clear_cached();
    }

    /// Clear this server's cache of one site's entries, and no other site's:
    /// what another server's `bump_tenant` does here. Entries made outside
    /// any site's request (no site in the key) go too: they cannot be told
    /// from the site's.
    pub fn clear_local_tenant(&self, tenant: Uuid) {
        crate::services::system_account::clear_cached_tenant(tenant);
        // Infallible: the cache is built with invalidation closures.
        let _ = self
            .inner
            .user_cache
            .invalidate_entries_if(move |(entry_tenant, _), _| {
                entry_tenant.is_none_or(|t| t == tenant)
            });
    }

    /// Get the number of cached entries (for monitoring).
    pub fn cache_size(&self) -> usize {
        self.inner.user_cache.entry_count() as usize
    }
}

/// The [`Principal`](crate::permission_model::Principal) a loaded user is,
/// carrying their credential's scopes when the request came through a token.
///
/// The roles are left out: the permission service loads the union of them
/// (and the site's), and hands that set to the decision.
pub fn principal_of_user(user: &User, is_admin: bool) -> crate::permission_model::Principal {
    use crate::permission_model::{Kind, Principal};
    let kind = if is_admin {
        Kind::Admin {
            roles: Default::default(),
        }
    } else {
        Kind::User {
            roles: Default::default(),
        }
    };
    Principal {
        kind,
        token: user
            .credential_grant
            .as_ref()
            .map(|grant| grant.scopes.iter().copied().collect()),
    }
}

/// Assemble a [`UserContext`](crate::tap::UserContext) from a user and an
/// already-loaded permission set.
///
/// Split out of [`PermissionService::user_context`] so the callers that hold a
/// permission set and their own failure policy (the web loader, which degrades
/// rather than propagating) assemble the context exactly the same way.
pub fn context_from_permissions(
    user: &User,
    permissions: HashSet<String>,
    is_admin: bool,
) -> crate::tap::UserContext {
    use crate::tap::UserContext;

    // The permission set is the user's honest role set: nothing is added, and
    // in particular no `"administer site"` marker. The administrator column
    // travels as itself, so `has_permission` keeps answering what the roles
    // grant while `can()` answers what the user may do.
    let permissions: Vec<String> = permissions.into_iter().collect();
    let ctx = if is_admin {
        UserContext::administrator(user.id, permissions)
    } else {
        UserContext::authenticated(user.id, permissions)
    };
    // The account name rides on the user record already loaded, so a page can
    // say who is signed in without a query of its own. The name shown to the
    // user is the same one shown to readers: display name when set, else the
    // login name.
    ctx.with_name(user.shown_name().to_string())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn user(id: Uuid) -> User {
        User {
            id,
            name: "u".to_string(),
            pass: String::new(),
            mail: "u@example.com".to_string(),
            display_name: String::new(),
            created: chrono::Utc::now(),
            access: None,
            login: None,
            status: 1,
            timezone: None,
            language: None,
            data: serde_json::Value::Null,
            consent_given: None,
            consent_date: None,
            consent_version: None,
            data_retention_days: None,
            credential_grant: None,
            service_kind: None,
            pass_changed: None,
            tenant_id: crate::models::tenant::DEFAULT_TENANT_ID,
        }
    }

    fn perms(list: &[&str]) -> HashSet<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn context_carries_the_users_own_permissions() {
        let ctx = context_from_permissions(
            &user(Uuid::now_v7()),
            perms(&["access content", "post comments"]),
            false,
        );

        assert!(ctx.authenticated);
        assert!(ctx.has_permission("access content"));
        assert!(ctx.has_permission("post comments"));
        assert!(!ctx.is_admin());
    }

    #[test]
    fn admin_context_carries_the_column_and_its_real_permissions() {
        let ctx = context_from_permissions(&user(Uuid::now_v7()), perms(&["moderate feeds"]), true);

        // The role property is what `is_admin()` reads. The permission set is the
        // administrator's own roles, untouched.
        assert!(ctx.is_admin());
        assert!(ctx.has_permission("moderate feeds"));
        assert!(ctx.can("anything at all"));
    }

    #[test]
    fn a_site_administrator_is_not_the_network_administrator() {
        // The bypasses keyed on `is_network_admin()` reach across tenants (another
        // site's batch, a profile the network restricts), so a site's own
        // administrator role does not open them.
        let ctx =
            context_from_permissions(&user(Uuid::now_v7()), perms(&[]), true).with_site_admin(true);

        assert!(ctx.is_admin());
        assert!(!ctx.is_network_admin());
        assert!(ctx.can("access content"));
    }

    /// Nothing of the network's comes with a site's administrator role: not
    /// outside the site's scope, and not through a narrowed token (B656).
    #[test]
    fn a_site_administrator_holds_nothing_of_the_networks() {
        let whole =
            context_from_permissions(&user(Uuid::now_v7()), perms(&[]), true).with_site_admin(true);
        let narrowed = whole
            .clone()
            .limited_to(Some(crate::auth_scope::Scope::ContentRead));
        for permission in crate::models::role::NETWORK_ONLY_PERMISSIONS {
            assert!(!whole.can(permission), "{permission}");
            assert!(!narrowed.can(permission), "{permission}");
        }
        assert!(narrowed.can("access content"));
        assert!(!narrowed.can("create page content"));
    }

    #[test]
    fn administer_site_alone_does_not_make_an_administrator() {
        // BL-33: the string was the marker `is_admin()` read, so a role holding
        // it passed every bypass keyed on the column. It is now an ordinary
        // permission.
        let ctx =
            context_from_permissions(&user(Uuid::now_v7()), perms(&["administer site"]), false);

        assert!(!ctx.is_admin());
        assert!(ctx.has_permission("administer site"));
        assert!(!ctx.can("edit any article content"));
    }

    #[test]
    fn an_administrators_permission_set_is_not_padded_with_the_marker() {
        // The other half of BL-33: the builder used to push `administer site`
        // onto a column administrator's set, and `current-user-has-permission`
        // answered from that set literally, so a plugin's own check saw the
        // marker and nothing the administrator's roles really granted.
        let ctx = context_from_permissions(&user(Uuid::now_v7()), perms(&["moderate feeds"]), true);

        assert!(!ctx.has_permission("administer site"));
        assert_eq!(ctx.permissions, vec!["moderate feeds".to_string()]);
    }

    #[test]
    fn anonymous_context_is_never_authenticated_or_background() {
        // A loaded account row is never anonymous: the visitor has no row, and is
        // built by `UserContext::anonymous()`.
        let mut ctx = crate::tap::UserContext::anonymous();
        ctx.permissions = vec!["access content".to_string()];

        assert!(!ctx.authenticated);
        assert!(ctx.is_anonymous());
        assert!(!ctx.is_background());
        assert!(ctx.has_permission("access content"));
    }

    #[test]
    fn an_administrator_whose_role_grants_the_permission_keeps_it_once() {
        let ctx =
            context_from_permissions(&user(Uuid::now_v7()), perms(&["administer site"]), true);

        assert!(ctx.is_admin());
        assert_eq!(
            ctx.permissions
                .iter()
                .filter(|p| *p == "administer site")
                .count(),
            1
        );
    }
}
