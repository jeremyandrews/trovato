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
    /// On a blog these are the user's effective roles there: the network wide
    /// ones plus those assigned on that blog (hosted tenancy part 8).
    pub roles: Arc<Vec<String>>,
    /// The network wide roles alone (with `authenticated user` or `anonymous
    /// user`), whatever blog the request is for: what network settings that
    /// name roles (the per-user rate limit) read, so a blog role named like a
    /// network role is never mistaken for it there.
    pub network_roles: Arc<Vec<String>>,
}

/// Permission service with TTL-based cached lookups.
#[derive(Clone)]
pub struct PermissionService {
    inner: Arc<PermissionServiceInner>,
}

struct PermissionServiceInner {
    /// Cache of (blog, user_id) -> permissions and role names (TTL-bounded).
    ///
    /// Read by context building on every request, and by the per-user rate
    /// limit, which runs on every authenticated request and must not cost a
    /// query each. The blog is [`crate::tenant_scope::tenant`], `None`
    /// outside a `host` mode request, so what a user was found to hold on one
    /// blog is never answered on another (hosted tenancy part 4).
    user_cache: Cache<(Option<Uuid>, Uuid), UserAccess>,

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
    /// - Anonymous users check only the anonymous role (on a blog's own host,
    ///   the blog's own, with the network's network only grants).
    /// - Authenticated users check their assigned roles + authenticated role
    ///   (on a blog's own host, the blog's own, likewise).
    pub async fn user_has_permission(&self, user: &User, permission: &str) -> Result<bool> {
        // The decision is `permission_model::Principal::allows`; this loads
        // only what it needs. A token without `full` reads the roles fresh, so
        // a role removed in another process takes effect on the very next
        // call.
        let principal = principal_of_user(user);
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
        let access = if user.credential_grant.as_ref().is_some_and(|g| !g.is_full()) {
            self.user_access_fresh(user).await?
        } else {
            self.user_access(user).await?
        };
        Ok(principal.allows(|p| access.permissions.contains(p), permission))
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
    /// on a blog's own host what the anonymous visitor holds there (the
    /// blog's own `anonymous user` role, BG52b).
    pub async fn anonymous_permissions(&self) -> Result<HashSet<String>> {
        Ok(self
            .access_for(crate::models::user::ANONYMOUS_USER_ID, true)
            .await?
            .permissions)
    }

    /// A user's permissions and role names, served from the TTL cache when it
    /// is warm, loaded together when it is not.
    ///
    /// Same lifetime and invalidation as [`user_permissions`](Self::user_permissions),
    /// which reads the same entry: a warm cache costs no query for either.
    pub async fn user_access(&self, user: &User) -> Result<UserAccess> {
        self.access_for(user.id, user.is_anonymous()).await
    }

    /// The cached entry for `user_id`, loading it on a miss.
    async fn access_for(&self, user_id: Uuid, anonymous: bool) -> Result<UserAccess> {
        let key = (crate::tenant_scope::tenant(), user_id);
        if let Some(cached) = self
            .inner
            .metrics
            .cache_lookup(CacheName::Permissions, self.inner.user_cache.get(&key))
        {
            return Ok(cached);
        }

        self.load_access(user_id, anonymous).await
    }

    /// A user's access read from the database now, bypassing the cache and
    /// refreshing it. A token request uses this, so a role removed in another
    /// process takes effect on the very next call, not when the cache entry
    /// or the cross process invalidation catches up.
    pub async fn user_access_fresh(&self, user: &User) -> Result<UserAccess> {
        self.load_access(user.id, user.is_anonymous()).await
    }

    async fn load_access(&self, user_id: Uuid, anonymous: bool) -> Result<UserAccess> {
        let key = (crate::tenant_scope::tenant(), user_id);
        let on_blog = self.blog_assignments(user_id, anonymous).await?;
        let mut permissions = self.load_permissions(user_id, anonymous).await?;
        let network_roles = if anonymous {
            vec![well_known::ANONYMOUS_ROLE_NAME.to_string()]
        } else {
            let mut names: Vec<String> = Role::get_user_roles(&self.inner.pool, user_id)
                .await?
                .into_iter()
                .map(|role| role.name)
                .collect();
            names.push(well_known::AUTHENTICATED_ROLE_NAME.to_string());
            names
        };
        let network_roles = Arc::new(network_roles);
        let roles = match on_blog {
            Some(on_blog) => {
                permissions.extend(on_blog.permissions);
                let mut names = network_roles.to_vec();
                for role in on_blog.roles {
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
    /// On a blog the set includes what the user is assigned there, exactly as
    /// the cached [`user_permissions`](Self::user_permissions) does.
    pub async fn load_user_permissions(&self, user: &User) -> Result<HashSet<String>> {
        let anonymous = user.is_anonymous();
        let on_blog = self.blog_assignments(user.id, anonymous).await?;
        let mut permissions = self.load_permissions(user.id, anonymous).await?;
        if let Some(on_blog) = on_blog {
            permissions.extend(on_blog.permissions);
        }
        Ok(permissions)
    }

    /// The blog of the request, `None` outside a blog: a single site and the
    /// network host's default tenant, which holds no blog roles.
    fn blog() -> Option<Uuid> {
        crate::tenant_scope::tenant().filter(|blog| *blog != DEFAULT_TENANT_ID)
    }

    /// What a signed in user holds on the request's blog from the blog's own
    /// roles (its `authenticated user` role and their assignments there), or
    /// `None` outside a blog and for an anonymous visitor: then nothing is
    /// read, so a single site's load is exactly the statements it always ran.
    async fn blog_assignments(
        &self,
        user_id: Uuid,
        anonymous: bool,
    ) -> Result<Option<crate::models::role::BlogAssignments>> {
        match Self::blog() {
            Some(blog) if !anonymous => Ok(Some(
                Role::blog_assignments(&self.inner.pool, user_id, blog).await?,
            )),
            _ => Ok(None),
        }
    }

    /// The permission set behind [`load_user_permissions`](Self::load_user_permissions),
    /// keyed by id so the cache can load it for a caller holding only an id.
    async fn load_permissions(&self, user_id: Uuid, anonymous: bool) -> Result<HashSet<String>> {
        let mut permissions = HashSet::new();

        // Note: Uses Role model directly (not RoleService) because
        // PermissionService is initialized before RoleService in AppState.
        // These are read-only lookups with no cache invalidation needed.
        //
        // On a blog's own host the two implicit roles are the blog's own
        // (BG52b): the network's grant only what no blog role may hold there,
        // and the blog's roles the rest, read in the statement the network's
        // role is read in off a blog (the anonymous visitor) or in
        // `blog_assignments` (a signed in account), so a load costs the
        // statements it always did.
        let blog = Self::blog();
        if anonymous {
            let anon_perms = match blog {
                Some(blog) => Role::blog_anonymous_permissions(&self.inner.pool, blog).await?,
                None => {
                    Role::get_permissions(&self.inner.pool, well_known::ANONYMOUS_ROLE_ID).await?
                }
            };
            permissions.extend(anon_perms);
        } else {
            // The user's own network roles, on every blog alike.
            let user_perms = Role::get_user_permissions(&self.inner.pool, user_id).await?;
            permissions.extend(user_perms);

            // Every signed in user also holds the network's authenticated
            // role: everything it grants off a blog, its network only
            // permissions on one.
            let auth_perms =
                Role::get_permissions(&self.inner.pool, well_known::AUTHENTICATED_ROLE_ID).await?;
            permissions.extend(auth_perms.into_iter().filter(|permission| {
                blog.is_none_or(|blog| {
                    crate::models::role::implicit_grant_holds_on_blog(true, blog, permission)
                })
            }));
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
    /// - An administrator carries the `users.is_admin` column on the context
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
        Ok(context_from_permissions(user, access.permissions).with_roles(access.roles.to_vec()))
    }

    /// A user's permissions as the cache holds them.
    pub async fn user_context(&self, user: &User) -> Result<crate::tap::UserContext> {
        let access = self.user_access(user).await?;
        Ok(context_from_permissions(user, access.permissions).with_roles(access.roles.to_vec()))
    }

    /// The names of the network wide roles a user holds: every role assigned
    /// to them network wide, plus the `authenticated user` role every
    /// signed-in user has. Never a role assigned on one blog: its caller, the
    /// per-user rate limit, reads network settings that name roles.
    ///
    /// Read from the same cache entry as the permissions, because its caller is
    /// the per-user rate limit, which runs on every authenticated request.
    pub async fn user_role_names(&self, user_id: Uuid) -> Result<Arc<Vec<String>>> {
        let anonymous = user_id == crate::models::user::ANONYMOUS_USER_ID;
        Ok(self.access_for(user_id, anonymous).await?.network_roles)
    }

    /// Invalidate the cache for a specific user, here and on every other server.
    ///
    /// Call this when a user's roles or permissions change, after the write
    /// commits. Every blog's entry for the user goes. Other servers clear
    /// their whole permission cache.
    pub fn invalidate_user(&self, user_id: Uuid) {
        // Infallible: the cache is built with invalidation closures.
        let _ = self
            .inner
            .user_cache
            .invalidate_entries_if(move |(_, user), _| *user == user_id);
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
    }

    /// Clear this server's cache of one blog's entries, and no other blog's:
    /// what another server's `bump_tenant` does here. Entries made outside
    /// any blog's request (no blog in the key) go too: they cannot be told
    /// from the blog's.
    pub fn clear_local_tenant(&self, tenant: Uuid) {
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
/// (and the blog's), and hands that set to the decision.
pub fn principal_of_user(user: &User) -> crate::permission_model::Principal {
    use crate::permission_model::{Kind, Principal};
    let kind = if user.is_anonymous() {
        Kind::Anonymous
    } else if user.is_admin || user.underlying_admin {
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
) -> crate::tap::UserContext {
    use crate::tap::UserContext;

    if user.is_anonymous() {
        // Anonymous web caller carrying the anonymous role's permissions.
        // Built from `anonymous()` so it can never be the kernel background
        // principal (P11c / D-40): that marker is private and set only by
        // `UserContext::background()`.
        let mut ctx = UserContext::anonymous();
        ctx.permissions = permissions.into_iter().collect();
        return ctx;
    }

    // The permission set is the user's honest role set: nothing is added, and
    // in particular no `"administer site"` marker. The administrator column
    // travels as itself, so `has_permission` keeps answering what the roles
    // grant while `can()` answers what the user may do.
    let permissions: Vec<String> = permissions.into_iter().collect();
    let ctx = if user.is_admin || user.underlying_admin {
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

    fn user(id: Uuid, is_admin: bool) -> User {
        User {
            id,
            name: "u".to_string(),
            pass: String::new(),
            mail: "u@example.com".to_string(),
            display_name: String::new(),
            is_admin,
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
            underlying_admin: false,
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
            &user(Uuid::now_v7(), false),
            perms(&["access content", "post comments"]),
        );

        assert!(ctx.authenticated);
        assert!(ctx.has_permission("access content"));
        assert!(ctx.has_permission("post comments"));
        assert!(!ctx.is_admin());
    }

    #[test]
    fn admin_context_carries_the_column_and_its_real_permissions() {
        let ctx = context_from_permissions(&user(Uuid::now_v7(), true), perms(&["moderate feeds"]));

        // The column is what `is_admin()` reads. The permission set is the
        // administrator's own roles, untouched.
        assert!(ctx.is_admin());
        assert!(ctx.has_permission("moderate feeds"));
        assert!(ctx.can("anything at all"));
    }

    #[test]
    fn administer_site_alone_does_not_make_an_administrator() {
        // BL-33: the string was the marker `is_admin()` read, so a role holding
        // it passed every bypass keyed on the column. It is now an ordinary
        // permission.
        let ctx =
            context_from_permissions(&user(Uuid::now_v7(), false), perms(&["administer site"]));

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
        let ctx = context_from_permissions(&user(Uuid::now_v7(), true), perms(&["moderate feeds"]));

        assert!(!ctx.has_permission("administer site"));
        assert_eq!(ctx.permissions, vec!["moderate feeds".to_string()]);
    }

    #[test]
    fn anonymous_context_is_never_authenticated_or_background() {
        let ctx = context_from_permissions(&user(Uuid::nil(), false), perms(&["access content"]));

        assert!(!ctx.authenticated);
        assert!(!ctx.is_background());
        assert!(ctx.has_permission("access content"));
    }

    #[test]
    fn an_administrator_whose_role_grants_the_permission_keeps_it_once() {
        let ctx =
            context_from_permissions(&user(Uuid::now_v7(), true), perms(&["administer site"]));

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
