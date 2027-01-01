//! User service with tap integration and TTL-based caching.
//!
//! Centralizes user CRUD operations with automatic tap invocations
//! for plugin taps (register, update, delete, login, logout) and
//! an in-process cache for `find_by_id` lookups.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use moka::sync::Cache;
use serde::Serialize;
use sqlx::PgPool;
use tracing::info;
use uuid::Uuid;

use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::cache::generation::{CacheKind, bump};
use crate::metrics::{CacheName, Metrics};
use crate::models::{CreateUser, UpdateUser, User};
use crate::routes::helpers::validate_username;
use crate::services::audit::AuditTrail;
use crate::tap::{RequestServices, RequestState, TapDispatcher, UserContext};

/// [`validate_username`] as the `Result` every create or rename returns, so
/// every caller refuses the same names with the same message: registration,
/// the installer, and the admin forms already call it themselves to build a
/// field-level error before the write; this is the backstop for any caller
/// (CLI, a future API) that reaches the service directly without one.
fn check_username(name: &str) -> Result<()> {
    validate_username(name).map_err(anyhow::Error::msg)
}

/// Permission that gates a profile link beside an author's name (item page,
/// gather row). Declared in [`crate::models::role`]; granted to no role by
/// any migration, so until a site grants it nobody gets a link — only a name.
pub const VIEW_PROFILES_PERMISSION: &str = "access user profiles";

/// An item's author as a template may show it: the display name, and a
/// profile link only when the viewer may see one. Never carries `mail`,
/// the account's other fields, or anything beyond what this already is.
#[derive(Debug, Clone, Serialize)]
pub struct AuthorView {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Maximum entries in the user cache.
const MAX_CAPACITY: u64 = 10_000;

/// Service for user CRUD operations with tap integration and caching.
///
/// Always present in [`AppState`](crate::state::AppState) as `Arc<UserService>`.
/// The cache deduplicates `find_by_id` lookups that are called repeatedly
/// across route helpers (`require_login`, `require_admin`, author info in
/// list pages, etc.).
///
/// Entries expire automatically after the configured TTL so external changes
/// (direct SQL, second server instance) become visible without a restart.
#[derive(Clone)]
pub struct UserService {
    inner: Arc<UserServiceInner>,
}

struct UserServiceInner {
    pool: PgPool,
    dispatcher: Arc<TapDispatcher>,
    tap_services: RequestServices,
    files: Arc<crate::file::FileService>,
    cache: Cache<Uuid, User>,
    /// Counts `cache` hits and misses.
    metrics: Arc<Metrics>,
    audit: AuditTrail,
    release_policies: Arc<super::anonymous_release::AnonymousReleasePolicies>,
    /// Bound once the state has one ([`UserService::set_lockout`]).
    lockout: std::sync::OnceLock<crate::lockout::LockoutService>,
}

/// Set `user_id`'s password from the command line, where no site is running,
/// and audit it as every other password change is: `password.changed` (or
/// `password.set`) with `details.via = "cli"`, and a content audit row when
/// `trovato_audit_log` is enabled.
///
/// The password and its security event commit together: when the event
/// cannot be written, the password is not changed.
pub async fn reset_password_offline(pool: &PgPool, user_id: Uuid, password: &str) -> Result<bool> {
    let audit = AuditTrail::offline(pool.clone()).await;
    // Hash before BEGIN: Argon2 takes a while, and a pooled connection must
    // not sit idle in a transaction meanwhile.
    let hashed = crate::models::user::hash_password(password)?;
    let same_password = User::has_password(pool, user_id, password).await?;
    let mut tx = pool.begin().await?;
    let Some(had_password) =
        User::replace_password(&mut *tx, user_id, &hashed, same_password).await?
    else {
        return Ok(false);
    };
    audit
        .security_in(&mut tx, password_event(user_id, None, had_password, "cli"))
        .await?;
    let site: Uuid = sqlx::query_scalar("SELECT tenant_id FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    audit
        .record_on(
            site,
            "password",
            "user",
            user_id,
            None,
            serde_json::json!({ "via": "cli" }),
        )
        .await;
    Ok(true)
}

/// `password.set` when the account had no password, `password.changed` when
/// it had one: the event every path that writes a password emits. `via`
/// names the path (`self_service`, `password_reset`, `recovery`, `admin`,
/// `cli`, `import`); `actor` is named only when it is someone else.
pub(crate) fn password_event(
    user_id: Uuid,
    actor: Option<Uuid>,
    had_password: bool,
    via: &str,
) -> SecurityEvent {
    let kind = if had_password {
        SecurityEventKind::PasswordChanged
    } else {
        SecurityEventKind::PasswordSet
    };
    SecurityEvent::new(kind)
        .user(user_id)
        .maybe_actor(actor.filter(|a| *a != user_id))
        .detail("via", via)
}

/// `account.created`, as every path that makes an account writes it.
///
/// `path` names where (`registration`, `admin`, `installer`, `cli`,
/// `import`, `generate`), `active` whether the account starts usable.
/// `details.by` is the acting account's id when one is authenticated;
/// otherwise `"operator"` for the installer, the command line, an import and
/// `trovato generate`, where no site is running to have an authenticated
/// acting user at all, and `"self"` for a visitor registering their own
/// account.
pub(crate) fn account_created_event(
    user_id: Uuid,
    actor: Option<Uuid>,
    path: &str,
    active: bool,
) -> SecurityEvent {
    let by = match actor {
        Some(actor) => actor.to_string(),
        None if matches!(path, "cli" | "installer" | "import" | "generate") => {
            "operator".to_string()
        }
        None => "self".to_string(),
    };
    SecurityEvent::new(SecurityEventKind::AccountCreated)
        .user(user_id)
        .maybe_actor(actor.filter(|a| *a != user_id))
        .detail("path", path)
        .detail("active", active)
        .detail("by", by)
}

/// `account.deleted`, as [`UserService::delete`] writes it, for a path that
/// writes the account's own delete in its own transaction and queues this
/// for after commit (`import`'s `delete` record): `subject`, not `user`,
/// since the row is gone by the time this is written; `actor_decided` for
/// the same reason `UserService::delete` sets it, so nothing fills an actor
/// back in from a since-erased id; no reattribution counts, because the
/// caller refuses the delete rather than reattribute anything.
pub(crate) fn account_deleted_event(user_id: Uuid) -> SecurityEvent {
    SecurityEvent::new(SecurityEventKind::AccountDeleted)
        .subject(&user_id.to_string())
        .actor_decided()
        .detail("by", "operator")
        .detail("items_deleted", 0)
        .detail("comments_deleted", 0)
        .detail("comments_tombstoned", 0)
        .detail("files_deleted", 0)
        .detail("revisions_anonymized", 0)
        .detail("translations_anonymized", 0)
}

/// An account [`UserService::update_in`] changed: the account as it is now,
/// and its event fields as they were, for [`UserService::updated`].
pub(crate) struct AccountUpdate {
    pub(crate) user: User,
    pub(crate) before: crate::models::user::AccountBefore,
}

/// The fields of an account a change to which is a security event.
pub(crate) struct AccountFields<'a> {
    pub(crate) name: &'a str,
    pub(crate) mail: &'a str,
    pub(crate) status: i16,
}

impl<'a> From<&'a User> for AccountFields<'a> {
    fn from(user: &'a User) -> Self {
        Self {
            name: &user.name,
            mail: &user.mail,
            status: user.status,
        }
    }
}

/// The security events a change from `before` to `after` writes: the
/// username (`user.name_changed`, the names only hashed), the e-mail address
/// (`user.mail_changed`, never the addresses) and the blocked state
/// (`user.status_changed`). A role change is its own event. Shared by every
/// path that changes an account, so each records a change the same way.
pub(crate) fn account_change_events(
    user_id: Uuid,
    actor: Option<Uuid>,
    before: &AccountFields<'_>,
    after: &AccountFields<'_>,
) -> Vec<SecurityEvent> {
    let other_actor = actor.filter(|a| *a != user_id);
    let mut events = Vec::new();
    if before.name != after.name {
        events.push(
            SecurityEvent::new(SecurityEventKind::UserNameChanged)
                .user(user_id)
                .maybe_actor(other_actor)
                .detail("from_hash", crate::audit::hash_subject(before.name))
                .detail("to_hash", crate::audit::hash_subject(after.name)),
        );
    }
    if before.mail != after.mail {
        events.push(
            SecurityEvent::new(SecurityEventKind::UserMailChanged)
                .user(user_id)
                .maybe_actor(other_actor),
        );
    }
    if before.status != after.status {
        events.push(
            SecurityEvent::new(SecurityEventKind::UserStatusChanged)
                .user(user_id)
                .maybe_actor(other_actor)
                .detail("from", before.status)
                .detail("to", after.status)
                .detail("blocked", after.status == 0),
        );
    }
    events
}

/// The actor a `UserContext` names, for an audit row: `None` for anonymous.
fn actor_of(acting_user: &UserContext) -> Option<Uuid> {
    // A person only: background work and the command line (the `system`
    // account) are the operator, not a signed in user.
    match acting_user.actor() {
        crate::tap::Actor::User(id) => Some(id),
        _ => None,
    }
}

/// Purge every page that shows `user`'s name or picture: any write that may
/// change either (the account form, the admin form, the API and tools all
/// reach [`UserService::updated`]; an import purges everything).
pub(crate) fn account_shown_changed(user: &User) {
    crate::edge_cache::purge_in(
        crate::edge_cache::PurgeScope::of_tenant(user.tenant_id),
        [crate::edge_cache::tags::user_tag(user.id)],
    );
}

impl UserService {
    /// Create a new user service.
    pub fn new(
        pool: PgPool,
        dispatcher: Arc<TapDispatcher>,
        tap_services: RequestServices,
        ttl: Duration,
        metrics: Arc<Metrics>,
        audit: AuditTrail,
        files: Arc<crate::file::FileService>,
    ) -> Self {
        Self {
            inner: Arc::new(UserServiceInner {
                pool,
                dispatcher,
                tap_services,
                files,
                cache: Cache::builder()
                    .max_capacity(MAX_CAPACITY)
                    .time_to_live(ttl)
                    .build(),
                metrics,
                audit,
                release_policies: Arc::default(),
                lockout: std::sync::OnceLock::new(),
            }),
        }
    }

    /// Bind the sign in locks a new password clears
    /// (`password_updated`). The first binding stands.
    pub fn set_lockout(&self, lockout: crate::lockout::LockoutService) {
        let _ = self.inner.lockout.set(lockout);
    }

    /// Find a user by ID (cached).
    pub async fn find_by_id(&self, id: Uuid) -> Result<Option<User>> {
        // Check cache first
        if let Some(user) = self
            .inner
            .metrics
            .cache_lookup(CacheName::User, self.inner.cache.get(&id))
        {
            if user.in_scope() {
                return Ok(Some(user));
            }
            // One cache serves every tenant: an account of another site is
            // nobody here, whatever cookie brought the session. It is asked
            // for all the same, so it takes as long as an id nobody has.
            if id.is_nil() {
                return Ok(None);
            }
        }

        let user = User::find_by_id(&self.inner.pool, id).await?;

        if let Some(ref u) = user {
            self.inner.cache.insert(id, u.clone());
        }

        Ok(user.filter(User::in_scope))
    }

    /// The names of the users among `ids`, in one query whatever their number.
    ///
    /// For pages that name many authors at once (the revision history), where
    /// a cached `find_by_id` per author would be one query per author on a
    /// cold cache.
    pub async fn names_by_ids(
        &self,
        ids: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, String>> {
        User::names_by_ids(&self.inner.pool, ids).await
    }

    /// The users among `ids`, through the same cache as [`Self::find_by_id`]:
    /// every id the cache holds costs no query, and the rest cost one query
    /// together however many there are. A lone miss takes `find_by_id`'s own
    /// statement. An id with no row is absent from the map.
    pub async fn find_many(&self, ids: &[Uuid]) -> Result<HashMap<Uuid, User>> {
        let mut found = HashMap::with_capacity(ids.len());
        let mut missing = Vec::new();
        for &id in ids {
            if found.contains_key(&id) || missing.contains(&id) {
                continue;
            }
            match self
                .inner
                .metrics
                .cache_lookup(CacheName::User, self.inner.cache.get(&id))
            {
                Some(user) => {
                    if user.in_scope() {
                        found.insert(id, user);
                    }
                }
                None => missing.push(id),
            }
        }
        let loaded = match missing.as_slice() {
            [] => Vec::new(),
            [one] => User::find_by_id(&self.inner.pool, *one)
                .await?
                .into_iter()
                .collect(),
            many => User::find_by_ids(&self.inner.pool, many).await?,
        };
        for user in loaded {
            self.inner.cache.insert(user.id, user.clone());
            found.insert(user.id, user);
        }
        Ok(found)
    }

    /// Resolve `ids` to [`AuthorView`]s for a template: the item page and a
    /// gather row. `/api/item`'s `include=author` resolves the same id
    /// through the same user cache ([`Self::find_by_id`]).
    ///
    /// Every id goes through [`Self::find_many`]: an id the user cache holds
    /// costs no query, so a warm item page or listing adds none. A cold item
    /// page pays the one `find_by_id` statement any author lookup would; a
    /// cold gather pays one query for all of its uncached authors together —
    /// a 20-row gather never queries once per row.
    ///
    /// An id with no row (the kernel's own anonymous account normally has
    /// one — see `20260212000001_create_users.sql` — so this is a genuinely
    /// unresolvable id, not the common "author deleted their account" case)
    /// gets [`crate::models::user::ANONYMOUS_DISPLAY_NAME`] and no link. The
    /// anonymous account itself, and every id when `viewer` may not hold
    /// [`VIEW_PROFILES_PERMISSION`], gets a name and no link either: there is
    /// no profile to send a visitor to, and no permission to send them there.
    pub async fn author_views(
        &self,
        ids: &[Uuid],
        viewer: &UserContext,
    ) -> HashMap<Uuid, AuthorView> {
        let mut unique: Vec<Uuid> = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();

        let found: HashMap<Uuid, (String, bool)> = match self.find_many(&unique).await {
            Ok(users) => users
                .into_iter()
                .map(|(id, u)| (id, (u.shown_name().to_string(), u.is_service())))
                .collect(),
            Err(e) => {
                tracing::warn!(error = %e, "failed to load author names");
                HashMap::new()
            }
        };

        let may_link = viewer.can(VIEW_PROFILES_PERMISSION);
        unique
            .into_iter()
            .map(|id| {
                let view = match found.get(&id) {
                    Some((name, false)) => AuthorView {
                        name: name.clone(),
                        url: may_link.then(|| format!("/user/{id}")),
                    },
                    other => AuthorView {
                        name: other.map(|(name, _)| name.clone()).unwrap_or_else(|| {
                            crate::models::user::ANONYMOUS_DISPLAY_NAME.to_string()
                        }),
                        url: None,
                    },
                };
                (id, view)
            })
            .collect()
    }

    /// Find a user by username (not cached — used for uniqueness checks).
    pub async fn find_by_name(&self, name: &str) -> Result<Option<User>> {
        User::find_by_name(&self.inner.pool, name).await
    }

    /// Find a user by email (not cached — used for uniqueness checks).
    pub async fn find_by_mail(&self, mail: &str) -> Result<Option<User>> {
        User::find_by_mail(&self.inner.pool, mail).await
    }

    /// Create a new active user with `tap_user_register` invocation.
    ///
    /// `path` names where the account came from (`registration`, `admin`,
    /// `installer`, `cli`), for [`SecurityEventKind::AccountCreated`].
    ///
    /// The account and its `account.created` commit together: when the event
    /// cannot be written, no account is created and this returns the error.
    pub async fn create(
        &self,
        input: CreateUser,
        acting_user: &UserContext,
        path: &str,
    ) -> Result<User> {
        let pass = crate::models::user::stored_password(&input.password)?;
        let mut tx = self.inner.pool.begin().await?;
        let user = self
            .create_in(&mut tx, input, &pass, 1, acting_user, path)
            .await?;
        tx.commit().await?;
        self.created_with_status(&user, 1, acting_user).await;
        Ok(user)
    }

    /// Insert an account on `tx`, the caller's transaction, and write its
    /// `account.created` there. `pass` is what `users.pass` holds, hashed
    /// before the transaction began; `status` and `path` are as
    /// [`Self::create_with_status`].
    ///
    /// Once `tx` has committed, the caller calls [`Self::created_with_status`]
    /// for what follows a new account.
    pub(crate) async fn create_in(
        &self,
        tx: &mut sqlx::PgConnection,
        input: CreateUser,
        pass: &str,
        status: i16,
        acting_user: &UserContext,
        path: &str,
    ) -> Result<User> {
        check_username(&input.name)?;
        let user = User::insert_hashed(&mut *tx, input, pass, status).await?;
        self.audit_created_in(tx, &user, acting_user, path, status == 1)
            .await?;
        Ok(user)
    }

    /// Create a new user with a specific status and `tap_user_register` invocation.
    ///
    /// Use `status = 0` for inactive accounts pending email verification.
    /// `path` is as [`Self::create`].
    pub async fn create_with_status(
        &self,
        input: CreateUser,
        status: i16,
        acting_user: &UserContext,
        path: &str,
    ) -> Result<User> {
        check_username(&input.name)?;
        let pass = crate::models::user::stored_password(&input.password)?;
        let mut tx = self.inner.pool.begin().await?;
        let user = User::insert_hashed(&mut *tx, input, &pass, status).await?;
        self.audit_created_in(&mut tx, &user, acting_user, path, status == 1)
            .await?;
        tx.commit().await?;
        self.created_with_status(&user, status, acting_user).await;
        Ok(user)
    }

    /// [`Self::create_with_status`], queueing the mail `mail` builds for the new
    /// account in the same transaction as the insert (BG18): a registration
    /// that rolls back sends nothing, and one that commits always sends.
    ///
    /// `path` is as [`Self::create`].
    ///
    /// # Errors
    ///
    /// When the insert, queueing a message or writing `account.created`
    /// fails; then none of them happened.
    pub async fn create_with_status_and_mail(
        &self,
        input: CreateUser,
        status: i16,
        acting_user: &UserContext,
        email: &crate::services::email::EmailService,
        mail: impl FnOnce(&User) -> Vec<crate::services::email::NewMail>,
        path: &str,
    ) -> Result<User> {
        check_username(&input.name)?;
        // Hash before BEGIN: Argon2 takes a while, and a pooled connection
        // must not sit idle in a transaction meanwhile.
        let pass = crate::models::user::stored_password(&input.password)?;
        let mut tx = self.inner.pool.begin().await?;
        let user = User::insert_hashed(&mut *tx, input, &pass, status).await?;
        for message in mail(&user) {
            email.queue(&mut *tx, message).await?;
        }
        self.audit_created_in(&mut tx, &user, acting_user, path, status == 1)
            .await?;
        tx.commit().await?;
        email.wake();
        self.created_with_status(&user, status, acting_user).await;
        Ok(user)
    }

    /// What follows a committed insert: cache, `tap_user_register`, the
    /// content audit row.
    pub(crate) async fn created_with_status(
        &self,
        user: &User,
        status: i16,
        acting_user: &UserContext,
    ) {
        self.inner.cache.insert(user.id, user.clone());
        bump(CacheKind::Users);
        self.dispatch_tap("tap_user_register", user.id, acting_user)
            .await;
        info!(user_id = %user.id, name = %user.name, status, "user created with status");
        self.record_created(user, acting_user).await;
    }

    /// Update a user with `tap_user_update` invocation.
    ///
    /// **`acting_user` is the tap principal, not an authorization subject.** This
    /// method performs no access check of its own: it writes the update and then
    /// dispatches `tap_user_update` with `acting_user` as the request context
    /// every listening plugin sees. Authorization belongs to the caller — the
    /// admin routes gate on `require_admin`, and the self-service routes in
    /// `routes::auth` and `routes::recovery` gate on the session user's identity
    /// or a verified token, then pass that same user as the principal.
    ///
    /// Because the principal reaches plugins, it must carry the acting user's
    /// **real** permissions (`routes::helpers::user_context_for`). Passing
    /// `authenticated(id, vec![])` tells every listener that a permission-less
    /// user acted, which is both false and the thing that makes a plugin's own
    /// permission check deny an entitled user.
    ///
    /// The update and the security events it writes (a changed username,
    /// e-mail address, blocked state or administrator role) commit together: when
    /// an event cannot be written, the account is not changed and this
    /// returns the error.
    pub async fn update(
        &self,
        id: Uuid,
        input: UpdateUser,
        acting_user: &UserContext,
    ) -> Result<Option<User>> {
        let mut tx = self.inner.pool.begin().await?;
        let Some(updated) = self.update_in(&mut tx, id, input, acting_user).await? else {
            return Ok(None);
        };
        tx.commit().await?;
        self.updated(&updated, acting_user).await;
        Ok(Some(updated.user))
    }

    /// [`Self::update`] on `tx`, the caller's transaction: the update and the
    /// events it writes go there, and the caller calls [`Self::updated`] once
    /// `tx` has committed. `None` when there is no such account.
    pub(crate) async fn update_in(
        &self,
        tx: &mut sqlx::PgConnection,
        id: Uuid,
        input: UpdateUser,
        acting_user: &UserContext,
    ) -> Result<Option<AccountUpdate>> {
        if let Some(ref name) = input.name {
            check_username(name)?;
        }
        let Some((user, before)) = User::update_returning_before(&mut *tx, id, input).await? else {
            return Ok(None);
        };
        let actor = actor_of(acting_user);
        let before_fields = AccountFields {
            name: &before.name,
            mail: &before.mail,
            status: before.status,
        };
        self.inner
            .audit
            .security_all_in(
                tx,
                account_change_events(id, actor, &before_fields, &(&user).into()),
            )
            .await?;
        Ok(Some(AccountUpdate { user, before }))
    }

    /// What follows a committed [`Self::update_in`]: the cache,
    /// `tap_user_update`, the content audit row.
    pub(crate) async fn updated(&self, updated: &AccountUpdate, acting_user: &UserContext) {
        let AccountUpdate { user, before } = updated;
        let id = user.id;
        self.inner.cache.insert(id, user.clone());
        bump(CacheKind::Users);
        // Every page that shows the account's name or picture (B644): the
        // account's site, or every site for an account of the network's own.
        account_shown_changed(user);
        // What lists or shows the account's profile follows the account's state;
        // no other listing does. (The options of a filter that are kept do not:
        // they hold a profile's values for the person and who administers accounts
        // alone, who see a blocked one's too. Those a site opened to others are
        // never kept: `FacetAccess::rows_by`.)
        if user.status != before.status {
            crate::edge_cache::purge([crate::edge_cache::tags::PROFILES]);
            // And what shows it by its id, as a reference to it does.
            let profile: Result<Option<uuid::Uuid>, _> =
                sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
                    .bind(id)
                    .fetch_optional(&self.inner.pool)
                    .await;
            match profile {
                Ok(profile) => {
                    crate::edge_cache::purge(profile.map(crate::edge_cache::tags::item_tag));
                }
                Err(e) => {
                    tracing::warn!(error = %e, user_id = %id, "pages that refer to the profile are not refreshed");
                }
            }
        }
        self.dispatch_tap("tap_user_update", id, acting_user).await;
        info!(user_id = %id, "user updated");
        let before_fields = AccountFields {
            name: &before.name,
            mail: &before.mail,
            status: before.status,
        };
        self.record_updated(&before_fields, user, acting_user).await;
    }

    /// Update a user's password with `tap_user_update` invocation.
    ///
    /// As with [`update`](Self::update), `acting_user` is the tap principal and
    /// not an authorization subject: this method authorizes nothing, and the
    /// caller (password change past a verified current password, or a spent
    /// recovery grant) is what gates it.
    ///
    /// Emits `password.set` when the account had no password and
    /// `password.changed` when it had one, with `via` (`self_service`,
    /// `password_reset`, `recovery`, `admin`) as the event's `details.via`.
    /// The password and its event commit together: when the event cannot be
    /// written, the password is not changed and this returns the error.
    pub async fn update_password(
        &self,
        id: Uuid,
        new_password: &str,
        acting_user: &UserContext,
        via: &str,
    ) -> Result<bool> {
        self.update_password_recorded(id, new_password, acting_user, via, Vec::new())
            .await
    }

    /// [`Self::update_password`], also writing `also` (events the caller
    /// built, exactly as it built them) in the password's transaction, when
    /// there is an account to change: a step whose stored change is this
    /// password, recovery's `recovery.completed`, commits with it.
    pub async fn update_password_recorded(
        &self,
        id: Uuid,
        new_password: &str,
        acting_user: &UserContext,
        via: &str,
        also: Vec<SecurityEvent>,
    ) -> Result<bool> {
        // Hash before BEGIN: Argon2 takes a while, and a pooled connection
        // must not sit idle in a transaction meanwhile.
        let hashed = crate::models::user::hash_password(new_password)?;
        let same_password = User::has_password(&self.inner.pool, id, new_password).await?;
        let mut tx = self.inner.pool.begin().await?;
        if !self
            .update_password_in(&mut tx, id, &hashed, same_password, acting_user, via)
            .await?
        {
            return Ok(false);
        }
        for event in also {
            self.inner
                .audit
                .security_as_built_in(&mut tx, event)
                .await?;
        }
        tx.commit().await?;
        self.password_updated(id, acting_user, via).await;
        Ok(true)
    }

    /// Store `hashed` (from `hash_password`, made before `tx` began) as the
    /// account's password on `tx`, the caller's transaction, writing
    /// `password.set` or `password.changed` there. `same_password` says it is
    /// the password the account already had (`User::has_password`), which
    /// keeps that password's age rather than renewing it. Returns whether there was
    /// such an account; the caller calls [`Self::password_updated`] once `tx`
    /// has committed.
    pub(crate) async fn update_password_in(
        &self,
        tx: &mut sqlx::PgConnection,
        id: Uuid,
        hashed: &str,
        same_password: bool,
        acting_user: &UserContext,
        via: &str,
    ) -> Result<bool> {
        let Some(had_password) =
            User::replace_password(&mut *tx, id, hashed, same_password).await?
        else {
            return Ok(false);
        };
        let actor = actor_of(acting_user);
        self.inner
            .audit
            .security_in(tx, password_event(id, actor, had_password, via))
            .await?;
        Ok(true)
    }

    /// What follows a committed [`Self::update_password_in`]: the cache, the
    /// account's sign in locks, `tap_user_update`, the content audit row.
    ///
    /// Every way a running site sets a password ends here (the reset link,
    /// recovery, the account's own page, the admin form), so this is where a
    /// new password lifts the lock wrong guesses at the old one made.
    pub(crate) async fn password_updated(&self, id: Uuid, acting_user: &UserContext, via: &str) {
        let actor = actor_of(acting_user);
        self.invalidate(id);
        self.clear_sign_in_lock(id).await;
        self.dispatch_tap("tap_user_update", id, acting_user).await;
        info!(user_id = %id, "user password updated");
        self.inner
            .audit
            .record(
                "password",
                "user",
                id,
                actor,
                serde_json::json!({ "via": via }),
            )
            .await;
    }

    /// Clear the sign in locks wrong passwords left. The password is stored by now, so a
    /// Redis that cannot be reached is logged: the lock then ends by itself.
    async fn clear_sign_in_lock(&self, id: Uuid) {
        let Some(lockout) = self.inner.lockout.get() else {
            return;
        };
        let cleared = match User::find_by_id(&self.inner.pool, id).await {
            Ok(Some(user)) => lockout.clear_passwords(&user).await.map(|_| ()),
            Ok(None) => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = cleared {
            tracing::warn!(error = %e, user_id = %id, "a new password did not clear the sign in lock");
        }
    }

    /// Remove a user's password with `tap_user_update` invocation, as
    /// [`update_password`](Self::update_password) changes one.
    ///
    /// Authorizes nothing: the caller decides that the account keeps a way in
    /// without it.
    ///
    /// Writes `event` (the caller's `password.removed`, as it built it) in
    /// the same transaction as the change: when the event cannot be written,
    /// the password stays and this returns the error.
    pub async fn remove_password(
        &self,
        id: Uuid,
        acting_user: &UserContext,
        event: SecurityEvent,
    ) -> Result<bool> {
        let mut tx = self.inner.pool.begin().await?;
        let removed = User::clear_password(&mut *tx, id).await?;
        if removed {
            self.inner
                .audit
                .security_as_built_in(&mut tx, event)
                .await?;
        }
        tx.commit().await?;

        if removed {
            self.invalidate(id);
            self.dispatch_tap("tap_user_update", id, acting_user).await;
            info!(user_id = %id, "user password removed");
            self.inner
                .audit
                .record(
                    "password_removed",
                    "user",
                    id,
                    actor_of(acting_user),
                    serde_json::json!({}),
                )
                .await;
        }

        Ok(removed)
    }

    /// Delete a user with `tap_user_delete` invocation (before delete).
    ///
    /// The tap fires **before** the row goes, which is the only order that works: a
    /// plugin cleaning up its own user-keyed rows needs the user to still exist while
    /// it does so, and a plugin table with a foreign key onto `users` could not be
    /// cleaned afterwards at all.
    ///
    /// Erase authored content and record its disposition in the same transaction.
    ///
    /// Ends every session the account holds, everywhere (through `sessions`,
    /// the site's session registry): no session is worth keeping for an
    /// account that no longer exists. They live in Redis, which cannot roll
    /// back with the delete, so they are ended just before its transaction
    /// opens, and any session that began meanwhile once it has committed.
    ///
    /// Emits `account.deleted`, whoever called this — self-service and
    /// administrator deletion both go through here, so both are recorded the
    /// same way rather than each keeping its own copy of the emit. Its
    /// `sessions_revoked` counts the sessions just ended. The event commits
    /// with the delete: when it cannot be written, the account stays (signed
    /// out of the sessions already ended) and this returns the error.
    pub async fn delete(
        &self,
        id: Uuid,
        acting_user: &UserContext,
        sessions: &crate::services::session_registry::SessionRegistry,
    ) -> Result<bool> {
        self.delete_account(id, acting_user, sessions, false, false)
            .await
    }

    /// [`Self::delete`] for a person who chose to release their content as
    /// anonymous. Every item and comment nothing forbids releasing (see
    /// [`super::anonymous_release`]) is kept under the anonymous author; the
    /// rest is deleted as in [`Self::delete`].
    pub async fn delete_releasing(
        &self,
        id: Uuid,
        acting_user: &UserContext,
        sessions: &crate::services::session_registry::SessionRegistry,
    ) -> Result<bool> {
        self.delete_account(id, acting_user, sessions, false, true)
            .await
    }

    /// The providers that may forbid a release as anonymous.
    pub fn release_policies(&self) -> &Arc<super::anonymous_release::AnonymousReleasePolicies> {
        &self.inner.release_policies
    }

    /// What releasing `id`'s content as anonymous would keep and what it would
    /// still delete, for the confirmation screens. Writes nothing.
    ///
    /// `None` when there is no account `id` (deleted since the page loaded
    /// it); an error only when the database fails.
    pub async fn release_preview(
        &self,
        id: Uuid,
    ) -> Result<Option<super::anonymous_release::ReleaseCounts>> {
        let mut conn = self.inner.pool.acquire().await?;
        super::anonymous_release::release(&mut conn, id, &self.inner.release_policies, false).await
    }

    pub(crate) async fn delete_account(
        &self,
        id: Uuid,
        acting_user: &UserContext,
        sessions: &crate::services::session_registry::SessionRegistry,
        reassign: bool,
        release: bool,
    ) -> Result<bool> {
        let mut tx = self.inner.pool.begin().await?;
        // A site's last owner is refused first: once the plugins have been
        // told and the sessions ended, a refusal would be too late.
        super::site_roles::OwnerGuard::begin(&mut tx)
            .await?
            .refuse_losing(&mut tx, id, "deleting this account")
            .await?;
        super::user_erasure::begin_end_of(&mut tx, id).await?;
        // A service account (`system`, `deleted user`, the anonymous marker) is
        // refused by what it is, read with the lock, never by its id.
        // Not the whole lock yet: a writer of a new item of the account's may hold a
        // menu and wait for its share of this row, while this waits for the menu.
        let found: Option<(Option<String>, Uuid)> = sqlx::query_as(
            "SELECT service_kind, tenant_id FROM users WHERE id=$1 FOR NO KEY UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((service, site)) = found else {
            return Ok(false);
        };
        anyhow::ensure!(service.is_none(), "cannot delete a service account");
        let requests = self
            .inner
            .dispatcher
            .dispatch(
                "tap_user_delete",
                &serde_json::json!({"user_id": id}).to_string(),
                RequestState::new(acting_user.clone(), self.inner.tap_services.clone()),
            )
            .await;

        // Ended before the transaction opens, so `account.deleted` can say
        // how many were: Redis cannot join the transaction, and a count taken
        // any other way would be of sessions listed, not of sessions ended.
        let sessions_revoked = match sessions.revoke_all_except(id, None).await {
            Ok(ended) => ended.len(),
            Err(e) => {
                tracing::error!(
                    error = %e,
                    user_id = %id,
                    "failed to end a deleted account's sessions"
                );
                0
            }
        };

        let actor = actor_of(acting_user).filter(|a| *a != id);
        let by = if actor.is_some() { "admin" } else { "self" };
        // Before the first item row this deletion locks, and not before the plugins
        // are told: one that changes a link of these menus would wait for this
        // transaction, which waits for it.
        // Then the whole lock: no new item of the account's from here.
        super::user_erasure::hold_whole(&mut tx, id).await?;
        super::user_erasure::plugin_rows(&mut tx, id, &requests).await?;
        // The person's profile goes whatever becomes of their posts, and before
        // these are handed on.
        crate::content::profile_kind::delete_of(&mut tx, id).await?;
        let item_service = self.inner.tap_services.item_service();
        if reassign {
            User::reattribute_content(&mut tx, id).await?;
        }
        let released = if release && !reassign {
            // The row is locked above (`FOR UPDATE`), so the account is there.
            super::anonymous_release::release(&mut tx, id, &self.inner.release_policies, true)
                .await?
                .ok_or_else(|| anyhow::anyhow!("account {id} vanished under its row lock"))?
        } else {
            Default::default()
        };
        let affected_types: Vec<String> =
            sqlx::query_scalar("SELECT machine_name FROM group_type g WHERE EXISTS (SELECT 1 FROM item i WHERE i.type=g.machine_name AND i.author_id=$1)")
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
        // The items whose pages show a vote of this account, to purge once the
        // recount commits.
        let voted_items: Vec<Option<Uuid>> =
            crate::models::Comment::items_voted_by(&mut tx, id).await?;
        // The files that stop being served with the account's media items.
        let files = crate::content::media::file_tags(&mut *tx, None, Some(id)).await?;
        let counts = super::user_erasure::erase(
            &mut tx,
            id,
            item_service.as_deref().map(|svc| (svc, acting_user)),
        )
        .await?;
        let (audit_kept, audit_erased) = super::user_erasure::handle_audit(
            &mut tx,
            id,
            actor,
            self.inner.audit.content_enabled_on(site).then_some(site),
        )
        .await?;
        let deleted = User::delete_row(&mut tx, id).await?;
        if deleted {
            // The id and its site, so a restored backup can be erased again.
            super::user_erasure::record_erasure(&mut tx, id, site).await?;
            // Deliberately **no** `.user(...)`: `security_audit_log.user_id`
            // references `users` with `ON DELETE SET NULL`, and by now the
            // account is gone, so an insert naming its id would fail the
            // foreign key. The hashed subject is the only identity the row
            // carries, which is also the point: an audit row naming the raw id
            // of an account just erased would undercut the erasure.
            //
            // `actor_decided()` for the same reason: a self-deletion's signed-in
            // user *is* the account that just vanished, and without it
            // `with_request_context` would fill that erased id back in as the
            // actor and the insert would fail the same foreign key.
            //
            // Written in the delete's own transaction: when it cannot be
            // written, the account is not deleted.
            let event = SecurityEvent::new(SecurityEventKind::AccountDeleted)
                .subject(&id.to_string())
                .maybe_actor(actor)
                .actor_decided()
                .detail("by", by)
                .detail("items_deleted", counts.items)
                .detail("comments_deleted", counts.comments - counts.tombstones)
                .detail("comments_tombstoned", counts.tombstones)
                .detail("files_deleted", counts.files)
                .detail("revisions_anonymized", counts.revisions)
                .detail("translations_anonymized", counts.translations)
                .detail("audit_rows_pseudonymized", audit_kept)
                .detail("audit_rows_erased", audit_erased)
                .detail("sessions_revoked", sessions_revoked)
                .detail("anonymous_release_opt_in", release && !reassign)
                .detail("items_released", released.items)
                .detail("comments_released", released.comments);
            if actor.is_some() {
                self.inner.audit.security_in(&mut tx, event).await?;
            } else {
                // A fresh request IP on this final event would identify the erased account again.
                self.inner
                    .audit
                    .security_as_built_in(&mut tx, event)
                    .await?;
            }
        }
        tx.commit()
            .await
            .map_err(anyhow::Error::from)
            .map_err(|e| e.context("failed to commit the account deletion"))?;

        if deleted {
            self.invalidate(id);
            if let Some(items) = item_service {
                items.clear_erased_account_caches(id, &affected_types).await;
            } else {
                bump(CacheKind::Items);
            }
            bump(CacheKind::Gather);
            crate::menu::invalidate_config_menus();
            crate::edge_cache::purge([crate::edge_cache::tags::ITEMS.to_owned()]);
            // The account's own site, wherever the deletion was made from: its
            // name, its items and its comments leave every page there (B644).
            crate::edge_cache::purge_everything_in(crate::edge_cache::PurgeScope::of_tenant(site));
            crate::edge_cache::purge_in(
                crate::edge_cache::PurgeScope::of_tenant(site),
                [crate::edge_cache::tags::user_tag(id)],
            );
            crate::edge_cache::purge(files);
            crate::edge_cache::purge(
                voted_items
                    .into_iter()
                    .flatten()
                    .map(crate::edge_cache::tags::item_tag),
            );
            if let Err(error) = self.inner.files.erase_pending_files().await {
                tracing::error!(%error, "account files remain queued for erasure");
            }
            info!(user_id = %id, "user deleted");

            // A session that began between the revoke above and the commit:
            // ended without a per-session audit row, as those were, since the
            // audit log's `user_id` references `users` and the account is gone.
            if let Err(e) = sessions.revoke_all_except(id, None).await {
                tracing::error!(
                    error = %e,
                    user_id = %id,
                    "failed to end a deleted account's sessions"
                );
            }
        }

        Ok(deleted)
    }

    /// How many active administrators the site has, excluding the anonymous
    /// sentinel.
    ///
    /// The guard behind "the last administrator cannot delete their own account": a
    /// site with no administrator cannot be administered back into having one.
    pub async fn active_admin_count(&self) -> Result<i64> {
        User::active_admin_count(&self.inner.pool).await
    }

    /// Record a successful login: update timestamps and dispatch `tap_user_login`.
    ///
    /// The tap fires with an empty-permission `UserContext` because this runs
    /// during the login flow before the session is fully established. Plugins
    /// that need the user's permissions should load them from the database.
    pub async fn record_login(&self, user: &User) -> Result<()> {
        User::touch_login(&self.inner.pool, user.id).await?;
        self.invalidate(user.id);
        let user_ctx = UserContext::authenticated(user.id, vec![]);
        self.dispatch_tap("tap_user_login", user.id, &user_ctx)
            .await;
        Ok(())
    }

    /// Record a logout: dispatch `tap_user_logout`.
    ///
    /// The tap fires with an empty-permission `UserContext` because the
    /// session is being destroyed. Plugins should use the user ID for
    /// any post-logout processing.
    pub async fn record_logout(&self, user_id: Uuid) -> Result<()> {
        let user_ctx = UserContext::authenticated(user_id, vec![]);
        self.dispatch_tap("tap_user_logout", user_id, &user_ctx)
            .await;
        Ok(())
    }

    /// List all users.
    pub async fn list(&self) -> Result<Vec<User>> {
        User::list(&self.inner.pool).await
    }

    /// One page of the admin people listing, and how many accounts match
    /// (see [`User::admin_page`]).
    pub async fn admin_page(
        &self,
        like: Option<&str>,
        role: Option<Uuid>,
        status: Option<i16>,
        order_by: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<User>, i64)> {
        User::admin_page(
            &self.inner.pool,
            like,
            role,
            status,
            order_by,
            limit,
            offset,
        )
        .await
    }

    /// List users with pagination.
    pub async fn list_paginated(&self, limit: i64, offset: i64) -> Result<Vec<User>> {
        User::list_paginated(&self.inner.pool, limit, offset).await
    }

    /// Count all users.
    pub async fn count(&self) -> Result<i64> {
        User::count(&self.inner.pool).await
    }

    /// Update the user's last access time (no tap, no cache invalidation).
    pub async fn touch_access(&self, id: Uuid) -> Result<()> {
        User::touch_access(&self.inner.pool, id).await
    }

    /// Verify a password against a user's hash.
    pub fn verify_password(user: &User, password: &str) -> bool {
        user.verify_password(password)
    }

    /// After a successful password sign in with a Drupal hash an import
    /// stored (`User::has_legacy_password`), store Argon2id's hash of the
    /// same password in its place and drop the cached copy.
    ///
    /// No security event: the credential is unchanged, so neither
    /// `password.set` nor `password.changed` would be true.
    pub async fn upgrade_legacy_password(&self, user: &User, password: &str) -> Result<()> {
        if User::upgrade_legacy_password(&self.inner.pool, user.id, &user.pass, password).await? {
            self.invalidate(user.id);
        }
        Ok(())
    }

    /// Invalidate a cached user, here and on every other server (which clear
    /// their whole user cache). Call it after the write commits.
    pub fn invalidate(&self, id: Uuid) {
        self.inner.cache.invalidate(&id);
        bump(CacheKind::Users);
    }

    /// Clear all cached users, here and on every other server.
    pub fn clear_cache(&self) {
        self.clear_local();
        bump(CacheKind::Users);
    }

    /// Clear this server's cache only: what another server's bump does here.
    pub fn clear_local(&self) {
        self.inner.cache.invalidate_all();
    }

    /// Get cache size.
    pub fn cache_size(&self) -> usize {
        self.inner.cache.entry_count() as usize
    }

    /// Write `account.created` (see [`account_created_event`]), the
    /// security event every creation path shares, inside the creating
    /// transaction.
    async fn audit_created_in(
        &self,
        tx: &mut sqlx::PgConnection,
        user: &User,
        acting_user: &UserContext,
        path: &str,
        active: bool,
    ) -> Result<()> {
        self.inner
            .audit
            .security_in(
                tx,
                account_created_event(user.id, actor_of(acting_user), path, active),
            )
            .await
    }

    /// Record a committed account creation as a content audit row.
    async fn record_created(&self, user: &User, acting_user: &UserContext) {
        self.inner
            .audit
            .record(
                "create",
                "user",
                user.id,
                actor_of(acting_user),
                serde_json::json!({ "name": user.name, "status": user.status }),
            )
            .await;
    }

    /// Record a committed account update as a content audit row, naming the
    /// fields among the username, the e-mail address, the blocked state and
    /// the administrator flag that changed.
    async fn record_updated(
        &self,
        before: &AccountFields<'_>,
        after: &User,
        acting_user: &UserContext,
    ) {
        let mut changed = Vec::new();
        if before.name != after.name {
            changed.push("name");
        }
        if before.mail != after.mail {
            changed.push("mail");
        }
        if before.status != after.status {
            changed.push("status");
        }
        self.inner
            .audit
            .record(
                "update",
                "user",
                after.id,
                actor_of(acting_user),
                serde_json::json!({ "name": after.name, "changed": changed }),
            )
            .await;
    }

    /// Dispatch a user tap hook with standard `{ "user_id": "..." }` payload.
    async fn dispatch_tap(&self, tap_name: &str, user_id: Uuid, acting_user: &UserContext) {
        let json = serde_json::json!({ "user_id": user_id.to_string() });
        let state = RequestState::new(acting_user.clone(), self.inner.tap_services.clone());
        let _ = self
            .inner
            .dispatcher
            .dispatch(tap_name, &json.to_string(), state)
            .await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn user_tap_payload_format() {
        let id = Uuid::now_v7();
        let json = serde_json::json!({ "user_id": id.to_string() });
        let s = json.to_string();
        assert!(s.contains(&id.to_string()));
    }

    /// Everything an item template's `author` and a gather row's `row.author`
    /// carry is this serialization: a field added to `AuthorView` (a mail
    /// address, a login name) reaches every theme, rendered or not, so the
    /// key set is pinned here.
    #[test]
    fn an_author_view_serializes_only_its_name_and_url() {
        let keys = |view: &AuthorView| -> Vec<String> {
            let mut keys: Vec<String> = serde_json::to_value(view)
                .unwrap()
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            keys.sort();
            keys
        };
        let linked = AuthorView {
            name: "Jeremy".to_string(),
            url: Some("/user/x".to_string()),
        };
        let unlinked = AuthorView {
            name: "Jeremy".to_string(),
            url: None,
        };
        assert_eq!(keys(&linked), ["name", "url"]);
        assert_eq!(keys(&unlinked), ["name"]);
    }

    fn make_test_user(id: Uuid, name: &str) -> User {
        User {
            id,
            name: name.to_string(),
            pass: String::new(),
            mail: format!("{name}@test.com"),
            display_name: String::new(),
            status: 1,
            created: chrono::Utc::now(),
            access: None,
            login: None,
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

    #[test]
    fn cache_insert_and_retrieve() {
        let cache: Cache<Uuid, User> = Cache::builder().max_capacity(100).build();
        let id = Uuid::now_v7();
        let user = make_test_user(id, "test");

        cache.insert(id, user);
        cache.run_pending_tasks();
        assert_eq!(cache.entry_count(), 1);

        let cached = cache.get(&id).unwrap();
        assert_eq!(cached.name, "test");
        assert_eq!(cached.mail, "test@test.com");
    }

    #[test]
    fn cache_invalidate_removes_entry() {
        let cache: Cache<Uuid, User> = Cache::builder().max_capacity(100).build();
        let id = Uuid::now_v7();
        cache.insert(id, make_test_user(id, "test"));
        assert!(cache.get(&id).is_some());

        cache.invalidate(&id);
        assert!(cache.get(&id).is_none());
    }

    #[test]
    fn cache_clear_removes_all() {
        let cache: Cache<Uuid, User> = Cache::builder().max_capacity(100).build();
        for i in 0..5 {
            let id = Uuid::now_v7();
            cache.insert(id, make_test_user(id, &format!("user_{i}")));
        }
        cache.run_pending_tasks();
        assert_eq!(cache.entry_count(), 5);

        cache.invalidate_all();
        // Moka invalidate_all is lazy; run_pending_tasks ensures eviction
        cache.run_pending_tasks();
        assert_eq!(cache.entry_count(), 0);
    }

    #[test]
    fn cache_update_replaces_entry() {
        let cache: Cache<Uuid, User> = Cache::builder().max_capacity(100).build();
        let id = Uuid::now_v7();
        cache.insert(id, make_test_user(id, "original"));
        assert_eq!(cache.get(&id).unwrap().name, "original");

        // Simulate update: insert new version
        cache.insert(id, make_test_user(id, "updated"));
        assert_eq!(cache.get(&id).unwrap().name, "updated");
    }
}
