//! Per-request state for WASM plugin execution.
//!
//! Each tap invocation gets a fresh `RequestState` attached to the Wasmtime `Store`.
//! This provides plugins with access to request context, user info, and services.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use moka::sync::Cache;
use sqlx::PgPool;
use uuid::Uuid;

use crate::cache::CacheLayer;
use crate::content::ItemService;
use crate::gather::GatherService;
use crate::lockout::LockoutService;
use crate::models::stage::LIVE_STAGE_ID;
use crate::plugin::PluginRuntime;
use crate::services::ai_provider::AiProviderService;
use crate::services::ai_token_budget::AiTokenBudgetService;
use crate::services::crypto_keys::CryptoKeyRegistry;

/// Build a field-access decision cache with the canonical FR-8 sizing
/// (10k entries, 5-minute TTL — design §3).
///
/// One shared instance is created in `AppState`, threaded through both
/// [`RequestServices`] and `ItemService`, so a plugin config write
/// (`variables::set`) can flush the *same* cache the read paths consult
/// (design amendment α — config-driven field-rule changes take effect on the
/// next request instead of riding the ≤5-minute TTL).
pub fn new_field_access_cache() -> Cache<(Option<Uuid>, String), bool> {
    Cache::builder()
        .max_capacity(10_000)
        .time_to_live(Duration::from_secs(300))
        .build()
}

/// Who is acting: the explicit principal behind every request and background job.
///
/// Never inferred from an id: an anonymous visitor has no account, a person is
/// their account, and background work is the `system` service account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    /// A visitor who is not signed in. No account, never an author or owner.
    Anonymous,
    /// A signed in person, acting as their account.
    User(Uuid),
    /// Background work (cron, the queue worker, plugin background calls),
    /// acting as the `system` service account with the given id.
    System(Uuid),
}

impl Actor {
    /// The account the actor acts as: `None` for the anonymous visitor.
    pub fn account_id(&self) -> Option<Uuid> {
        match self {
            Actor::Anonymous => None,
            Actor::User(id) | Actor::System(id) => Some(*id),
        }
    }

    /// Whether this actor is the author (or owner) named by `author`.
    ///
    /// The one ownership check. False for every actor that is not a signed in
    /// person, so an anonymous visitor or a background job is never the author
    /// of an item and the "own" grants never reach them.
    pub fn is_author(&self, author: Uuid) -> bool {
        matches!(self, Actor::User(id) if *id == author)
    }
}

/// The value of [`UserContext::id`] for the anonymous visitor, who has no
/// account. A placeholder only: never stored, never compared (use
/// [`UserContext::actor`]).
const ANONYMOUS_PLACEHOLDER: Uuid = Uuid::nil();

/// User context for the current request.
#[derive(Debug, Clone)]
pub struct UserContext {
    /// The account id the context acts as, for binding into a row.
    ///
    /// Meaningful only when [`UserContext::actor`] is [`Actor::User`] or
    /// [`Actor::System`]. For the anonymous visitor it is a placeholder that
    /// names no account, is never stored and is never compared: who is acting
    /// is [`UserContext::actor`], not this value.
    pub id: Uuid,
    /// Whether the user is authenticated.
    pub authenticated: bool,
    /// Cached permissions for the user.
    pub permissions: Vec<String>,
    /// Who is acting. [`Actor::System`] is the kernel's background work, acting
    /// as the `system` service account and holding only what its role grants;
    /// it is built only by [`UserContext::system`], never by a web, session or
    /// auth path. It also gates background AI (`ai-request`, with the
    /// `ai_background` manifest capability, D-41) and the `item_background`
    /// capabilities, which are separate from access: they say a plugin may ask,
    /// not what the account may do.
    actor: Actor,

    /// Whether the user holds a role with `is_admin`, carried rather than inferred.
    ///
    /// Set only by [`UserContext::administrator`], which
    /// [`context_from_permissions`](crate::permissions::context_from_permissions)
    /// calls when the loaded user holds such a role. It is the *same* administrator
    /// flag `require_admin` and `require_permission` read, so the kernel has
    /// one notion of administrator instead of two.
    ///
    /// Before this it was inferred from an `"administer site"` string in
    /// `permissions`, and the context builder pushed that string in for a
    /// column administrator. The two notions then disagreed in both
    /// directions: a role granted `administer site` and nothing else passed
    /// `is_admin()` and so passed every bypass below, while a column
    /// administrator's context carried the marker as its whole permission set
    /// on the plugin side, so a plugin's own check refused them everything but
    /// the marker itself (BL-33).
    ///
    /// `administer site` is now an ordinary permission with no structural
    /// meaning: it gates the structure and configuration screens (#92) and
    /// nothing else.
    is_admin: bool,

    /// Whether `is_admin` came from one of a site's own roles, on that site's
    /// host: such an administrator holds what a site role may hold there and
    /// no network only permission. Set by the permission service; an operator
    /// context built by hand holds everything wherever it acts.
    site_admin: bool,

    /// The names of the user's roles, as [`PermissionService`](crate::permissions::PermissionService)
    /// loaded and cached them with the permissions.
    ///
    /// `anonymous user` for the anonymous visitor; every assigned role plus
    /// `authenticated user` for a signed-in user built through the permission
    /// service. Empty for a context assembled by hand (tests, the background
    /// principal). Carried for the template `viewer`, never consulted for an
    /// access decision: permissions decide, not role names.
    roles: Vec<String>,

    /// The account name (`users.name`) of a signed-in user, loaded with the
    /// user record the context was built from.
    ///
    /// `None` for the anonymous visitor, the background principal and a context
    /// assembled by hand. Carried only so the page template can print who is
    /// signed in (`user_name`) without loading the user a second time; never
    /// consulted for an access decision.
    name: Option<String>,

    /// The scope ceiling of an administrator acting through a credential that
    /// does not carry `full` (B419c): `Some(scope)` means the user is an
    /// administrator by the column but may do only what `scope` grants. Set only
    /// by [`crate::auth_scope::effective_rights`]; `is_admin` is then `false`.
    admin_ceiling: Option<crate::auth_scope::Scope>,

    /// Whether a credential narrower than `full` limited this context. A
    /// plugin grant on a comment never opens past it.
    scope_limited: bool,
}

impl UserContext {
    /// Create context for anonymous user.
    pub fn anonymous() -> Self {
        Self {
            id: ANONYMOUS_PLACEHOLDER,
            authenticated: false,
            permissions: Vec::new(),
            actor: Actor::Anonymous,
            is_admin: false,
            site_admin: false,
            roles: vec![crate::models::role::well_known::ANONYMOUS_MACHINE_NAME.to_string()],
            name: None,
            admin_ceiling: None,
            scope_limited: false,
        }
    }

    /// Create context for authenticated user.
    ///
    /// Not an administrator: a permission list, however powerful, does not
    /// make one. A user holding a role with `is_admin` is built with
    /// [`UserContext::administrator`] instead.
    pub fn authenticated(id: Uuid, permissions: Vec<String>) -> Self {
        Self {
            id,
            authenticated: true,
            permissions,
            actor: Actor::User(id),
            is_admin: false,
            site_admin: false,
            roles: Vec::new(),
            name: None,
            admin_ceiling: None,
            scope_limited: false,
        }
    }

    /// Create context for an authenticated user who carries the
    /// a role with `is_admin`.
    ///
    /// The permissions are still the user's own role set, and they still
    /// matter: [`has_permission`](Self::has_permission) answers from that set
    /// alone, and only [`can`](Self::can) and the bypasses keyed on
    /// [`is_admin`](Self::is_admin) look past it.
    pub fn administrator(id: Uuid, permissions: Vec<String>) -> Self {
        Self {
            id,
            authenticated: true,
            permissions,
            actor: Actor::User(id),
            is_admin: true,
            site_admin: false,
            roles: Vec::new(),
            name: None,
            admin_ceiling: None,
            scope_limited: false,
        }
    }

    /// The kernel's background principal: the `system` service account
    /// acting with `permissions`, what its role grants.
    ///
    /// Carried by cron, the queue worker and plugin background calls. It holds
    /// **only** the permissions passed in; being background bypasses nothing.
    /// It does not satisfy the `use ai` permission plane; its AI authority is
    /// the separate `ai_background` capability a plugin declares (D-41). Built
    /// from the account row by [`crate::services::system_account`]; never
    /// construct this from a web, session or auth path.
    pub fn system(account_id: Uuid, permissions: Vec<String>) -> Self {
        Self {
            id: account_id,
            authenticated: true,
            permissions,
            actor: Actor::System(account_id),
            is_admin: false,
            site_admin: false,
            roles: vec![crate::models::role::well_known::SYSTEM_MACHINE_NAME.to_string()],
            name: Some(crate::models::user::SYSTEM_ACCOUNT_NAME.to_string()),
            admin_ceiling: None,
            scope_limited: false,
        }
    }

    /// This context marked as an administrator through a site's own role (or
    /// not): see the field's documentation.
    pub fn with_site_admin(mut self, site_admin: bool) -> Self {
        self.site_admin = site_admin;
        self
    }

    /// A system principal whose account is not loaded: it holds no
    /// permission and its id names no row, so anything it writes is refused.
    /// For the gates that only ask *who* is acting (the background AI plane,
    /// the `item_background` capability) and for tests of them.
    pub fn system_unloaded() -> Self {
        Self::system(Uuid::now_v7(), Vec::new())
    }

    /// Who is acting. The one answer to "who", never derived from an id.
    pub fn actor(&self) -> Actor {
        self.actor
    }

    /// Whether this context is the author of a row whose author is `author`.
    ///
    /// True only for a signed in person acting as that account: false for the
    /// anonymous visitor and for the system principal, whatever the stored id
    /// (B378).
    pub fn is_author(&self, author: Uuid) -> bool {
        self.actor.is_author(author)
    }

    /// Whether the anonymous visitor is acting.
    pub fn is_anonymous(&self) -> bool {
        self.actor == Actor::Anonymous
    }

    /// This context carrying `roles` as the names of the user's roles.
    ///
    /// Called by the permission service's context builders, which load the
    /// names with the permissions; see the field's documentation.
    pub fn with_roles(mut self, roles: Vec<String>) -> Self {
        self.roles = roles;
        self
    }

    /// The names of the user's roles. See [`with_roles`](Self::with_roles).
    pub fn roles(&self) -> &[String] {
        &self.roles
    }

    /// This context carrying `name` as the signed-in user's account name.
    ///
    /// Called by [`context_from_permissions`](crate::permissions::context_from_permissions)
    /// for every signed-in user it builds; see the field's documentation.
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// This administrator, limited to what `ceiling` grants: the administrator
    /// flag is dropped, so no bypass built on it opens, and [`can`](Self::can)
    /// answers only for the scope (`None`: for nothing). A context that is not
    /// an administrator is returned unchanged.
    pub(crate) fn limited_to(mut self, ceiling: Option<crate::auth_scope::Scope>) -> Self {
        self.scope_limited = true;
        if self.is_admin {
            self.is_admin = false;
            self.admin_ceiling = ceiling;
        }
        self
    }

    /// The signed-in user's account name. See [`with_name`](Self::with_name).
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Whether this user's own roles grant a permission.
    ///
    /// The **raw** set membership test: it does not consider the administrator
    /// column. Nearly every caller wants [`can`](Self::can), which is this
    /// question plus the one bypass. Reach for this one only to ask what a
    /// user's roles actually grant, independently of who they are.
    pub fn has_permission(&self, permission: &str) -> bool {
        self.permissions.iter().any(|p| p == permission)
    }

    /// Whether this user may do a thing: the **effective** permission.
    ///
    /// A site administrator (a user holding a role with `is_admin`) holds everything;
    /// everyone else holds what their roles grant. This is the one place the
    /// administrator bypass lives for context-based checks, so a call site
    /// cannot forget it or spell it differently, which is how the two notions
    /// of administrator drifted apart (BL-33).
    pub fn can(&self, permission: &str) -> bool {
        // Whatever credential a site's administrator uses, that role gives
        // them nothing of the network's; only what their roles list.
        if self.site_admin && !crate::models::role::administrator_holds(permission) {
            return self.has_permission(permission);
        }
        self.principal()
            .allows(|p| self.has_permission(p), permission)
    }

    /// This context as the pure model's principal: the one value
    /// [`can`](Self::can) asks. Assigned roles and an
    /// ordinary user's token are not carried: `permissions` is already the
    /// roles filtered by the scope, so `can` is exact, but `may` and
    /// `effective_permissions` on this value need the role grants passed in. See [`crate::permission_model`].
    pub fn principal(&self) -> crate::permission_model::Principal {
        use crate::permission_model::{Kind, Principal};
        let kind = if self.is_background() {
            Kind::System {
                roles: Default::default(),
            }
        } else if self.is_admin || self.admin_ceiling.is_some() {
            Kind::Admin {
                roles: Default::default(),
            }
        } else if self.authenticated {
            Kind::User {
                roles: Default::default(),
            }
        } else {
            Kind::Anonymous
        };
        let principal = Principal { kind, token: None };
        match self.admin_ceiling {
            Some(ceiling) => principal.with_token([ceiling]),
            None => principal,
        }
    }

    /// Whether a credential narrower than `full` limited this context.
    pub fn is_scope_limited(&self) -> bool {
        self.scope_limited
    }

    /// Whether this user holds a role with `is_admin`.
    ///
    /// The site administrator, not a permission holder. A check that is really
    /// "may this person do X" wants [`can`](Self::can) instead; this one is for
    /// the bypasses that have no permission to name.
    pub fn is_admin(&self) -> bool {
        self.is_admin
    }

    /// Whether this user holds a network role with `is_admin`, and not only a
    /// site's own. A site administrator holds everything on its site, so
    /// [`is_admin`](Self::is_admin) is true for it there; the bypasses that
    /// reach across tenants (another site's batch, a profile the network
    /// restricts) ask this instead.
    pub fn is_network_admin(&self) -> bool {
        self.is_admin && !self.site_admin
    }

    /// Whether this is the kernel-internal background principal (P11c / D-40).
    ///
    /// `true` only for contexts built by [`UserContext::system`]; every
    /// web-constructed context returns `false`.
    pub fn is_background(&self) -> bool {
        matches!(self.actor, Actor::System(_))
    }
}

impl Default for UserContext {
    fn default() -> Self {
        Self::anonymous()
    }
}

/// The running state, while there is one.
pub(crate) type VoteState = Arc<dyn Fn() -> Option<crate::state::AppState> + Send + Sync>;

/// Services available to plugins during tap execution.
///
/// Services are shared via Arc for efficient cloning into each Store.
/// All fields are `Clone`-cheap (PgPool wraps Arc, CacheLayer wraps Arc, etc.).
#[derive(Clone)]
pub struct RequestServices {
    /// Database connection pool.
    pub db: PgPool,
    /// Two-tier cache (Moka L1 + Redis L2). None in test/background contexts.
    pub cache: Option<CacheLayer>,
    /// Lockout service for rate limiting (None in background/cron contexts).
    pub lockout: Option<Arc<LockoutService>>,
    /// AI provider service for making AI requests from plugins.
    pub ai_providers: Option<Arc<AiProviderService>>,
    /// Token budget service for tracking and enforcing AI usage limits.
    pub ai_budgets: Option<Arc<AiTokenBudgetService>>,
    /// Shared HTTP client for outbound requests from plugins.
    pub http: reqwest::Client,
    /// The operator allowlist (`PLUGIN_HTTP_PRIVATE_ALLOW`) letting one named
    /// plugin reach one named private/loopback destination over `http`.
    /// Defaults to empty (today's behaviour: no plugin reaches one);
    /// production dispatch paths attach the one built from `Config` via
    /// [`RequestServices::with_http_allow`].
    pub(crate) http_allow: Arc<crate::host::http::PluginHttpAllowRuntime>,
    /// The operator allowlist (`PLUGIN_MAIL_ADDRESS_ALLOW`) naming the plugins
    /// that may call `mail.send-to-address`. Defaults to empty (no plugin may);
    /// production dispatch paths attach the one built from `Config` via
    /// [`RequestServices::with_mail_address_allow`].
    pub(crate) mail_address_allow: Arc<crate::plugin_mail_allow::PluginMailAddressAllow>,
    /// Plugin runtime handle, enabling plugin-to-plugin invocation (FR-4a) from
    /// host functions. `None` in serviceless/test contexts; populated via
    /// [`RequestServices::with_plugin_runtime`] on production dispatch paths. When
    /// absent, `plugin-api::invoke` resolves no targets.
    pub plugin_runtime: Option<Arc<PluginRuntime>>,
    /// Shared field-access decision cache (design amendment α). The **same**
    /// instance `ItemService` reads/writes on the field-access read paths, so the
    /// `variables::set` host function can flush it on a plugin config write and
    /// have the next request reflect the change. Each constructor defaults to a
    /// fresh cache; production overrides it with the one shared instance via
    /// [`RequestServices::with_field_access_cache`] on the `AppState` template.
    pub field_access_cache: Arc<Cache<(Option<Uuid>, String), bool>>,
    /// Email delivery, for the `mail` host interface.
    ///
    /// `None` when the site has no `SMTP_HOST` configured, which is the same
    /// condition that makes `AppState::email` `None` — it is the *same*
    /// `EmailService`, so a plugin's mail goes through the SMTP transport, the
    /// circuit breaker and the `from` address the kernel's own mail uses. A
    /// plugin cannot configure its own delivery.
    ///
    /// Populated via [`RequestServices::with_email`] on production dispatch
    /// paths; `None` in serviceless and test contexts, where the host function
    /// reports it rather than pretending to send.
    pub email: Option<Arc<crate::services::email::EmailService>>,

    /// Text message queue, for the `message` host interface (B318).
    ///
    /// The same `MessageService` the kernel's own sends use, so a plugin meets the
    /// same provider check and the same daily and per recipient caps. `None` in
    /// serviceless and test contexts, where the host function reports
    /// `ERR_NO_SERVICES` rather than pretending to queue.
    pub message: Option<Arc<crate::services::message::MessageService>>,

    /// The item service, for the access decision the `item-api` host functions
    /// make — and for nothing else.
    ///
    /// **`Weak` on purpose.** `ItemService` holds a `RequestServices` of its
    /// own (`inner.tap_services`, which it clones for every tap dispatch), so
    /// an `Arc` here would close a reference cycle that never frees: the
    /// service would keep the services alive and the services the service.
    /// A `Weak` handle, set once by `AppState` after the service is built,
    /// breaks it. The host function upgrades per call and reports
    /// `ERR_NO_SERVICES` when it cannot, which is the same answer a
    /// serviceless context already gives.
    ///
    /// A `OnceLock` because the binding is late and happens once: `AppState`
    /// builds the services template before it builds the service, the same
    /// ordering `GatherService` and `CronService` resolve with their own
    /// `set_item_service`. Theirs take `Arc`, correctly — neither of them is
    /// held by `ItemService` in turn.
    pub(crate) item_service: Arc<std::sync::OnceLock<std::sync::Weak<ItemService>>>,

    /// The gather service, for the `query` host interface and for nothing else.
    ///
    /// `Weak` and late-bound for the reason [`Self::item_service`] is: the
    /// gather service holds the item service, which holds a `RequestServices`.
    pub(crate) gather_service: Arc<std::sync::OnceLock<std::sync::Weak<GatherService>>>,

    /// The search service, for the `search-items` host call (B257): weak and
    /// late-bound like [`Self::item_service`].
    pub(crate) search_service:
        Arc<std::sync::OnceLock<std::sync::Weak<crate::search::SearchService>>>,

    /// The group service, for the `group-api` host interface (B298c). `Weak` and
    /// late-bound for the reason [`Self::item_service`] is.
    pub(crate) group_service: Arc<std::sync::OnceLock<std::sync::Weak<crate::group::GroupService>>>,

    /// The geocoding service, for the `geo` host interface (B320). `Weak` and
    /// late-bound for the reason [`Self::item_service`] is.
    pub(crate) geo_service:
        Arc<std::sync::OnceLock<std::sync::Weak<crate::services::geo::GeoService>>>,

    /// The document conversion service, for the `doc-convert` host interface
    /// (B297c). `Weak` and late-bound for the reason [`Self::item_service`] is.
    pub(crate) doc_convert_service:
        Arc<std::sync::OnceLock<std::sync::Weak<crate::services::doc_convert::DocConvertService>>>,

    /// The running state, for the `vote` host interface and for nothing else: a
    /// vote is decided by `votes::service`, the same code the REST routes run,
    /// and it needs the comments, the limiter and the dispatcher at once. The
    /// closure holds the state weakly, for the reason [`Self::item_service`] is
    /// weak.
    pub(crate) vote_state: Arc<std::sync::OnceLock<VoteState>>,

    /// The site's rate limiter, for the per-plugin `mail` bucket.
    ///
    /// Carried on **every** dispatch path rather than only the request one,
    /// because the bucket it serves is checked inside the `mail` host function
    /// and has to apply from `tap_cron` and `tap_queue_worker` too. `None` in
    /// serviceless and test contexts, where the host function allows the send:
    /// the limiter fails open on a Redis error for the same reason, and a mail
    /// bucket that refuses when it cannot count would take mail down with Redis.
    pub rate_limiter: Option<Arc<crate::middleware::RateLimiter>>,

    /// The registry of operator-held signing keys, for `crypto-api`'s
    /// `sign-jwt-es256` (B273). `None` in serviceless and test contexts, where
    /// the host function reports the key as unmapped rather than pretending
    /// one is configured — see [`CryptoKeyRegistry`].
    pub crypto_keys: Option<Arc<CryptoKeyRegistry>>,
}

impl RequestServices {
    /// Create services for tap dispatch from request-handling contexts.
    ///
    /// Includes the cache layer for plugin cache host functions.
    pub fn for_request(
        db: PgPool,
        cache: Option<CacheLayer>,
        ai_providers: Option<Arc<AiProviderService>>,
        ai_budgets: Option<Arc<AiTokenBudgetService>>,
        http: reqwest::Client,
    ) -> Self {
        Self {
            db,
            cache,
            lockout: None,
            ai_providers,
            ai_budgets,
            http,
            http_allow: Arc::new(crate::host::http::PluginHttpAllowRuntime::empty()),
            mail_address_allow: Arc::default(),
            plugin_runtime: None,
            field_access_cache: Arc::new(new_field_access_cache()),
            email: None,
            message: None,
            rate_limiter: None,
            item_service: Arc::new(std::sync::OnceLock::new()),
            gather_service: Arc::new(std::sync::OnceLock::new()),
            search_service: Arc::new(std::sync::OnceLock::new()),
            group_service: Arc::new(std::sync::OnceLock::new()),
            geo_service: Arc::new(std::sync::OnceLock::new()),
            doc_convert_service: Arc::new(std::sync::OnceLock::new()),
            vote_state: Arc::new(std::sync::OnceLock::new()),
            crypto_keys: None,
        }
    }

    /// Create services for background tasks (cron, batch) — no lockout or cache.
    pub fn for_background(
        db: PgPool,
        ai_providers: Option<Arc<AiProviderService>>,
        ai_budgets: Option<Arc<AiTokenBudgetService>>,
        http: reqwest::Client,
    ) -> Self {
        Self {
            db,
            cache: None,
            lockout: None,
            ai_providers,
            ai_budgets,
            http,
            http_allow: Arc::new(crate::host::http::PluginHttpAllowRuntime::empty()),
            mail_address_allow: Arc::default(),
            plugin_runtime: None,
            field_access_cache: Arc::new(new_field_access_cache()),
            email: None,
            message: None,
            rate_limiter: None,
            item_service: Arc::new(std::sync::OnceLock::new()),
            gather_service: Arc::new(std::sync::OnceLock::new()),
            search_service: Arc::new(std::sync::OnceLock::new()),
            group_service: Arc::new(std::sync::OnceLock::new()),
            geo_service: Arc::new(std::sync::OnceLock::new()),
            doc_convert_service: Arc::new(std::sync::OnceLock::new()),
            vote_state: Arc::new(std::sync::OnceLock::new()),
            crypto_keys: None,
        }
    }

    /// Attach a plugin runtime handle, enabling plugin-to-plugin invocation
    /// (FR-4a) from this request's host functions. Builder-style: applied on
    /// production dispatch paths after the runtime `Arc` exists.
    #[must_use]
    pub fn with_plugin_runtime(mut self, runtime: Arc<PluginRuntime>) -> Self {
        self.plugin_runtime = Some(runtime);
        self
    }

    /// Attach the shared field-access cache (design amendment α). Builder-style:
    /// the `AppState` template sets the one shared instance here so every
    /// production tap dispatch — and the `variables::set` flush — operate on the
    /// same cache `ItemService` reads.
    #[must_use]
    pub fn with_field_access_cache(
        mut self,
        cache: Arc<Cache<(Option<Uuid>, String), bool>>,
    ) -> Self {
        self.field_access_cache = cache;
        self
    }

    /// Attach the site's email service, enabling the `mail` host interface.
    ///
    /// Builder-style, applied on the `AppState` template so every production tap
    /// dispatch shares the one `EmailService` — and therefore its circuit
    /// breaker, whose whole purpose is to stop hammering an SMTP host that is
    /// failing. A per-call service would give each plugin its own breaker and
    /// defeat that.
    #[must_use]
    pub fn with_email(mut self, email: Arc<crate::services::email::EmailService>) -> Self {
        self.email = Some(email);
        self
    }

    /// Attach the site's message service, enabling the `message` host interface.
    #[must_use]
    pub fn with_message(mut self, message: Arc<crate::services::message::MessageService>) -> Self {
        self.message = Some(message);
        self
    }

    /// Attach the site's rate limiter, arming the per-plugin `mail` bucket.
    ///
    /// Builder-style, applied on the `AppState` template and on every background
    /// dispatch path. Without it the `mail` host function is unbounded, which is
    /// what this exists to stop.
    /// Late-bind the item service the `item-api` host functions decide with.
    ///
    /// Called once by `AppState::new` after `ItemService` is constructed, on
    /// the template every production dispatch clones. A second call is a no-op
    /// (first binding wins), so wiring is idempotent — the same contract
    /// `GatherService::set_item_service` has.
    ///
    /// Takes an `Arc` and stores a `Weak`: see the field's own note for why the
    /// strong reference cannot live here.
    pub fn set_item_service(&self, items: &Arc<ItemService>) {
        let _ = self.item_service.set(Arc::downgrade(items));
    }

    /// Late-bind the gather service the `query` host interface runs with.
    /// Same contract as [`Self::set_item_service`]: once, first wins, weak.
    pub fn set_gather_service(&self, gather: &Arc<GatherService>) {
        let _ = self.gather_service.set(Arc::downgrade(gather));
    }

    /// Late-bind the search service the `search-items` host call runs with.
    pub fn set_search_service(&self, search: &Arc<crate::search::SearchService>) {
        let _ = self.search_service.set(Arc::downgrade(search));
    }

    /// The search service, `None` in a context that never wired one.
    pub fn search_service(&self) -> Option<Arc<crate::search::SearchService>> {
        self.search_service.get().and_then(std::sync::Weak::upgrade)
    }

    /// Late-bind the group service the `group-api` host interface runs with.
    pub fn set_group_service(&self, groups: &Arc<crate::group::GroupService>) {
        let _ = self.group_service.set(Arc::downgrade(groups));
    }

    /// Late-bind the geocoding service the `geo` host interface runs with.
    pub fn set_geo_service(&self, geo: &Arc<crate::services::geo::GeoService>) {
        let _ = self.geo_service.set(Arc::downgrade(geo));
    }

    /// Late-bind the conversion service the `doc-convert` host interface runs with.
    pub fn set_doc_convert_service(
        &self,
        service: &Arc<crate::services::doc_convert::DocConvertService>,
    ) {
        let _ = self.doc_convert_service.set(Arc::downgrade(service));
    }

    /// Late-bind the state the `vote` host interface runs with.
    pub(crate) fn set_vote_state(&self, state: VoteState) {
        let _ = self.vote_state.set(state);
    }

    /// The state votes are decided with, if one was bound and is still alive.
    pub(crate) fn vote_state(&self) -> Option<crate::state::AppState> {
        self.vote_state.get().and_then(|state| state())
    }

    /// The conversion service, if one was bound and is still alive.
    pub fn doc_convert_service(
        &self,
    ) -> Option<Arc<crate::services::doc_convert::DocConvertService>> {
        self.doc_convert_service
            .get()
            .and_then(std::sync::Weak::upgrade)
    }

    /// The geocoding service, if one was bound and is still alive.
    pub fn geo_service(&self) -> Option<Arc<crate::services::geo::GeoService>> {
        self.geo_service.get().and_then(std::sync::Weak::upgrade)
    }

    /// The group service, if one was bound and is still alive.
    pub fn group_service(&self) -> Option<Arc<crate::group::GroupService>> {
        self.group_service.get().and_then(std::sync::Weak::upgrade)
    }

    /// The gather service, if one was bound and is still alive.
    pub fn gather_service(&self) -> Option<Arc<GatherService>> {
        self.gather_service.get().and_then(std::sync::Weak::upgrade)
    }

    /// The item service, if one was bound and is still alive.
    ///
    /// `None` in a serviceless or test context that never wired one, and after
    /// `AppState` is dropped. Callers refuse rather than deciding without it.
    pub fn item_service(&self) -> Option<Arc<ItemService>> {
        self.item_service.get().and_then(std::sync::Weak::upgrade)
    }

    #[must_use]
    pub fn with_rate_limiter(mut self, limiter: Arc<crate::middleware::RateLimiter>) -> Self {
        self.rate_limiter = Some(limiter);
        self
    }

    /// Attach the site's `PLUGIN_HTTP_PRIVATE_ALLOW` runtime, so a plugin named
    /// in it reaches the one destination and port it grants.
    ///
    /// Builder-style, applied on the `AppState` template and on every
    /// background dispatch path, the same way [`Self::with_rate_limiter`] is.
    /// Without it [`Self::http_allow`] stays empty, which is today's
    /// behaviour: no plugin reaches a private or loopback address.
    #[must_use]
    pub(crate) fn with_http_allow(
        mut self,
        allow: Arc<crate::host::http::PluginHttpAllowRuntime>,
    ) -> Self {
        self.http_allow = allow;
        self
    }

    /// Attach the site's `PLUGIN_MAIL_ADDRESS_ALLOW` list. Builder-style,
    /// applied everywhere [`Self::with_http_allow`] is. Without it no plugin
    /// may call `mail.send-to-address`.
    #[must_use]
    pub(crate) fn with_mail_address_allow(
        mut self,
        allow: Arc<crate::plugin_mail_allow::PluginMailAddressAllow>,
    ) -> Self {
        self.mail_address_allow = allow;
        self
    }

    /// Attach the registry of operator-held signing keys, enabling
    /// `crypto-api`'s `sign-jwt-es256` (B273).
    ///
    /// Builder-style, applied on the `AppState` template so every production
    /// tap dispatch shares the one registry — and therefore its parsed-key
    /// cache, the same reason [`Self::with_email`] shares one `EmailService`.
    #[must_use]
    pub fn with_crypto_keys(mut self, crypto_keys: Arc<CryptoKeyRegistry>) -> Self {
        self.crypto_keys = Some(crypto_keys);
        self
    }

    /// Get the plugin runtime handle, if one was attached.
    pub fn plugin_runtime(&self) -> Option<&Arc<PluginRuntime>> {
        self.plugin_runtime.as_ref()
    }
}

impl std::fmt::Debug for RequestServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestServices")
            .field("db", &"PgPool")
            .field("cache", &self.cache.as_ref().map(|_| "CacheLayer"))
            .field("lockout", &self.lockout.as_ref().map(|_| "LockoutService"))
            .field(
                "ai_providers",
                &self.ai_providers.as_ref().map(|_| "AiProviderService"),
            )
            .field(
                "ai_budgets",
                &self.ai_budgets.as_ref().map(|_| "AiTokenBudgetService"),
            )
            .field("http", &"reqwest::Client")
            .field("http_allow", &"PluginHttpAllowRuntime")
            .field("mail_address_allow", &self.mail_address_allow)
            .field(
                "plugin_runtime",
                &self.plugin_runtime.as_ref().map(|_| "PluginRuntime"),
            )
            .field("field_access_cache", &"Cache<(Option<Uuid>, String), bool>")
            .field("email", &self.email.as_ref().map(|_| "EmailService"))
            .field("message", &self.message.as_ref().map(|_| "MessageService"))
            .field(
                "crypto_keys",
                &self.crypto_keys.as_ref().map(|_| "CryptoKeyRegistry"),
            )
            .finish()
    }
}

/// Per-request state passed to WASM Store.
///
/// Created fresh for each tap invocation. Provides:
/// - User context (ID, authentication status, permissions)
/// - Request-scoped key-value context
/// - Access to shared services (db, cache, etc.)
///
/// # Example
///
/// ```ignore
/// let state = RequestState::new(user_context, services);
/// let mut store = Store::new(&engine, state);
/// // Execute WASM with this store
/// ```
#[derive(Debug, Clone)]
pub struct RequestState {
    /// User context for this request.
    pub user: UserContext,
    /// Per-request key-value store for plugin communication.
    pub context: HashMap<String, String>,
    /// Shared services.
    services: Option<RequestServices>,
    /// Plugin-to-plugin invocation depth for the FR-4a recursion bound (Story 2.3).
    ///
    /// The originating request runs at depth `0`; `plugin-api::invoke` carries
    /// `parent + 1` into the child's cloned state and rejects a dispatch once it
    /// would reach the kernel's invocation-depth cap (`MAX_INVOCATION_DEPTH`).
    /// Because Story 2.2 clones `RequestState` per call, each frame owns its clone
    /// and there is no shared counter to decrement.
    ///
    /// `pub(crate)` by design: the kernel sets it, and **no host function reads or
    /// resets it**, so a plugin cannot escape the bound. (The `context` map a
    /// plugin *can* write through the request-context host function is a separate
    /// field — the depth deliberately does not live there.)
    pub(crate) invocation_depth: u32,
    /// The plugin whose `invoke` is dispatching this state, for the one call it
    /// starts. `PluginState::with_db_policy` takes it out, so a tap or invoke the
    /// callee starts in turn sees its own caller, never this one.
    pub(crate) invoked_by: Option<String>,
    /// Where to publish the id of the plugin call this state is dispatched into.
    ///
    /// The queue drain sets this before dispatching a job so that, if it later
    /// has to give up waiting on that job, it can ask the host-call registry
    /// which host function the job was sitting in. Nothing reads it back out of
    /// the state; the kernel writes the id here at `Store` construction and the
    /// drain holds the other end of the `Arc`.
    pub(crate) invocation_sink: Option<Arc<AtomicU64>>,
    /// The stages a read made for this request draws on, Live where the
    /// dispatch site has no request to resolve them from (cron, the queue, a tap
    /// dispatched by a service). Set from the one stage resolver
    /// (`routes::helpers::read_stages`) by the dispatch sites that have one.
    /// The `query` host interface reads it; a plugin cannot set it.
    pub(crate) read_stages: Vec<Uuid>,
    /// The language the page is rendered in, where the dispatch site knows it.
    /// `None` is the site's base language, with no translation overlay.
    pub(crate) language: Option<String>,
}

impl RequestState {
    /// Create a new request state with user context and services.
    pub fn new(user: UserContext, services: RequestServices) -> Self {
        Self {
            user,
            context: HashMap::new(),
            services: Some(services),
            invocation_depth: 0,
            invoked_by: None,
            invocation_sink: None,
            read_stages: vec![LIVE_STAGE_ID],
            language: None,
        }
    }

    /// Publish this call's invocation id into `sink` when the `Store` is built.
    ///
    /// Used by the queue drain, which needs a way back from "this job is taking
    /// too long" to "and it is inside this host call".
    pub(crate) fn with_invocation_sink(mut self, sink: Arc<AtomicU64>) -> Self {
        self.invocation_sink = Some(sink);
        self
    }

    /// Set the stages and language a read made for this request uses.
    ///
    /// Called by a dispatch site that resolved them for the request it is
    /// serving; everything else reads Live in the base language. An empty
    /// `stages` keeps Live, so a read never runs on no stage at all.
    #[must_use]
    pub fn with_read_context(mut self, stages: Vec<Uuid>, language: Option<String>) -> Self {
        if !stages.is_empty() {
            self.read_stages = stages;
        }
        self.language = language;
        self
    }

    /// The stages a read made for this request draws on.
    pub fn read_stages(&self) -> &[Uuid] {
        &self.read_stages
    }

    /// The language a read made for this request is rendered in.
    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// Create request state without services (for testing).
    pub fn without_services(user: UserContext) -> Self {
        Self {
            user,
            context: HashMap::new(),
            services: None,
            invocation_depth: 0,
            invoked_by: None,
            invocation_sink: None,
            read_stages: vec![LIVE_STAGE_ID],
            language: None,
        }
    }

    /// Get the database pool.
    ///
    /// # Panics
    ///
    /// Panics if services were not provided (test mode).
    #[allow(clippy::expect_used)]
    pub fn db(&self) -> &PgPool {
        &self.services.as_ref().expect("services not initialized").db
    }

    /// Get the lockout service (None in background/cron contexts or test mode).
    pub fn lockout(&self) -> Option<&LockoutService> {
        self.services.as_ref().and_then(|s| s.lockout.as_deref())
    }

    /// Check if services are available.
    pub fn has_services(&self) -> bool {
        self.services.is_some()
    }

    /// Get shared services (None in test mode or serviceless contexts).
    pub fn services(&self) -> Option<&RequestServices> {
        self.services.as_ref()
    }

    /// Get a context value.
    pub fn get_context(&self, key: &str) -> Option<&str> {
        self.context.get(key).map(|s| s.as_str())
    }

    /// Set a context value.
    pub fn set_context(&mut self, key: String, value: String) {
        self.context.insert(key, value);
    }

    /// Get current user ID as string (for WASM interop).
    pub fn user_id_string(&self) -> String {
        self.user.id.to_string()
    }
}

impl Default for RequestState {
    fn default() -> Self {
        Self::without_services(UserContext::anonymous())
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_user_context() {
        let ctx = UserContext::anonymous();
        assert_eq!(ctx.actor(), Actor::Anonymous);
        assert_eq!(ctx.actor().account_id(), None);
        assert!(!ctx.authenticated);
        assert!(ctx.permissions.is_empty());
        assert!(!ctx.has_permission("admin"));
    }

    #[test]
    fn authenticated_user_context() {
        let id = Uuid::new_v4();
        let perms = vec!["admin".to_string(), "edit".to_string()];
        let ctx = UserContext::authenticated(id, perms);

        assert_eq!(ctx.id, id);
        assert!(ctx.authenticated);
        assert!(ctx.has_permission("admin"));
        assert!(ctx.has_permission("edit"));
        assert!(!ctx.has_permission("delete"));
    }

    #[test]
    fn background_principal_marker_only_from_system_ctor() {
        // P11c / D-40 structural invariant: the background marker is set by
        // `UserContext::system` and by *no* web-constructible constructor.
        let account = Uuid::now_v7();
        assert!(UserContext::system(account, Vec::new()).is_background());
        assert!(!UserContext::anonymous().is_background());
        assert!(
            !UserContext::authenticated(Uuid::now_v7(), vec!["use ai".to_string()]).is_background(),
            "an authenticated web user, even one holding 'use ai', is never a background principal"
        );
        assert!(!UserContext::default().is_background());

        // The system principal is a real account that holds only what its role
        // grants: it must not satisfy the `use ai` permission plane on its own.
        let bg = UserContext::system(account, vec!["access content".to_string()]);
        assert_eq!(bg.actor(), Actor::System(account));
        assert!(!bg.has_permission("use ai"));
        assert!(!bg.can("use ai"), "being background bypasses nothing");
        assert!(bg.can("access content"));
    }

    #[test]
    fn only_a_signed_in_person_is_ever_an_author() {
        let id = Uuid::now_v7();
        assert!(UserContext::authenticated(id, Vec::new()).is_author(id));
        assert!(UserContext::administrator(id, Vec::new()).is_author(id));
        assert!(!UserContext::authenticated(id, Vec::new()).is_author(Uuid::now_v7()));
        assert!(!UserContext::anonymous().is_author(id));
        assert!(!UserContext::anonymous().is_author(Uuid::nil()));
        assert!(!UserContext::system(id, Vec::new()).is_author(id));
    }

    #[test]
    fn request_state_default() {
        let state = RequestState::default();
        assert_eq!(state.user.actor(), Actor::Anonymous);
        assert!(!state.user.authenticated);
        assert!(!state.has_services());
    }

    #[test]
    fn request_state_context() {
        let mut state = RequestState::default();
        assert!(state.get_context("foo").is_none());

        state.set_context("foo".to_string(), "bar".to_string());
        assert_eq!(state.get_context("foo"), Some("bar"));
    }

    #[test]
    fn request_state_user_id_string() {
        let id = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap();
        let ctx = UserContext::authenticated(id, vec![]);
        let state = RequestState::without_services(ctx);

        assert_eq!(
            state.user_id_string(),
            "550e8400-e29b-41d4-a716-446655440000"
        );
    }
}
