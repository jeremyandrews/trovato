//! Application state shared across all handlers.

use crate::redis_conn::BoundedRedis;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use redis::Client as RedisClient;
use sqlx::PgPool;

use tracing::{debug, error, info, warn};

use crate::middleware::language::LanguageSet;

use crate::assistant::AssistantRegistry;
use crate::batch::BatchService;
use crate::cache::CacheLayer;
use crate::config::Config;
use crate::config_storage::{ConfigStorage, DirectConfigStorage};
use crate::content::page_builder_components::LIVE_TAP;
use crate::content::{ContentTypeRegistry, ItemService, RecordTypeRegistry};
use crate::cron::CronService;
use crate::db;
use crate::file::FileService;
use crate::form::FormService;
use crate::gather::{
    CategoryService, GatherExtensionDeclaration, GatherExtensionRegistry, GatherService,
};
use crate::lockout::LockoutService;
use crate::menu::MenuRegistry;
use crate::metrics::Metrics;
use crate::middleware::{RateLimitConfig, RateLimiter};
use crate::permissions::PermissionService;
use crate::plugin::{PluginConfig, PluginRuntime, status as plugin_status};
use crate::search::SearchService;
use crate::search::sentiment::SentimentQueue;
use crate::services;
use crate::stage::StageService;
use crate::tap::{DispatchOutcome, RequestServices, TapDispatcher, TapRegistry};
use crate::theme::ThemeEngine;

/// Shared application state.
///
/// Wrapped in Arc internally so Clone is cheap.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<AppStateInner>,
}

struct AppStateInner {
    /// The configuration request handling reads.
    ///
    /// Every value here was previously read from the process environment at the
    /// point of use — per request, per response, or per query. Resolved once by
    /// `Config::from_env` and carried here, so handlers and middleware take an
    /// input instead of consulting a process-global.
    runtime: crate::config::RuntimeConfig,

    /// PostgreSQL connection pool.
    db: PgPool,

    /// Maximum database connections configured for the pool.
    db_pool_max_connections: u32,
    /// Readiness and draining state for the health probes.
    probes: Arc<crate::routes::health::Probes>,

    /// Plugin search path on disk.
    plugin_path: crate::plugin::PluginPath,

    /// The page builder components pages may use: the standard set and the
    /// components of the plugins enabled at startup.
    page_builder_components: Arc<crate::content::page_builder_components::ComponentRegistry>,

    /// Each plugin enabled at startup that has a `static/` directory, by name:
    /// served at `/static/plugins/<name>/`.
    plugin_static_dirs: std::collections::HashMap<String, PathBuf>,

    /// Set of enabled plugin names (mutable via admin UI).
    ///
    /// Uses `parking_lot::RwLock` rather than `std::sync::RwLock` because:
    /// - No poisoning: a panic in a writer won't permanently wedge every reader.
    /// - Shorter critical sections avoid blocking Tokio worker threads.
    ///
    /// Behind an `Arc` so the audit trail sees the same set.
    enabled_plugins: Arc<parking_lot::RwLock<std::collections::HashSet<String>>>,

    /// The one audit helper the write services record through.
    audit_trail: services::audit::AuditTrail,

    /// Redis client for sessions and caching.
    redis: RedisClient,

    /// Two-tier cache layer (Moka L1 + Redis L2).
    cache: CacheLayer,

    /// Configuration storage for all config entities.
    /// All config reads/writes MUST go through this interface.
    config_storage: Arc<dyn ConfigStorage>,

    /// Permission service for access control.
    permissions: PermissionService,

    /// Account lockout service.
    lockout: LockoutService,

    /// Plugin runtime.
    plugin_runtime: Arc<PluginRuntime>,

    /// Tap registry.
    tap_registry: Arc<TapRegistry>,

    /// Tap dispatcher.
    tap_dispatcher: Arc<TapDispatcher>,

    /// Shared services template for tap dispatch — cloned per invocation.
    tap_services: RequestServices,

    /// Menu registry.
    menu_registry: Arc<MenuRegistry>,

    /// `/api/openapi.json`, serialized beside the menu registry it reads, and
    /// again when the live routes are built and skip a plugin route
    /// (`AppState::set_plugin_route_skips`), so the document lists only the
    /// plugin routes the server serves.
    openapi: parking_lot::RwLock<Arc<str>>,

    /// The plugin routes the live routes skipped at their last build
    /// (`routes::live`): network wide, and per site that owns gathers.
    plugin_route_skips: parking_lot::RwLock<Arc<crate::routes::live::PluginRouteSkips>>,

    /// How many times each live router was built (`routes::live`, BG66a).
    live_route_builds: Arc<crate::routes::live::RouteBuildCounts>,

    /// Assistant scope registry, built once at boot from `tap_assistant_scopes`.
    assistant_scopes: Arc<AssistantRegistry>,

    /// The tools plugins declared from `tap_tools`, live while their plugin is
    /// enabled (B419e).
    plugin_tools: Arc<crate::tools::PluginTools>,
    /// Permissions plugins declared through `tap_perm`, collected once at boot.
    plugin_permissions: Arc<crate::plugin::permission_registry::PluginPermissionRegistry>,

    /// Admin sidebar links and dashboard cards plugins declared through
    /// `tap_admin_nav`, collected once at boot.
    plugin_admin_nav: Arc<crate::plugin::admin_nav_registry::AdminNavRegistry>,

    /// Content type registry.
    content_types: Arc<ContentTypeRegistry>,

    /// The field kinds the loaded plugins declare (B314), read once at boot.
    field_kinds: crate::content::field_kinds::FieldKinds,

    /// Lightweight-record type registry (P11g / D-53, D-54). Empty when no
    /// plugin declares `[[record_types]]`.
    record_types: Arc<RecordTypeRegistry>,

    /// Item service.
    items: Arc<ItemService>,

    /// Groups (B298a): types, groups, content and members.
    groups: Arc<crate::group::GroupService>,

    /// Category service.
    categories: Arc<CategoryService>,

    /// Gather service.
    gather: Arc<GatherService>,

    /// RSS feed autodiscovery links, from the gather queries that declare a
    /// feed.
    ///
    /// Settled from the same query sets the live feed routes are built from
    /// (`routes::live`), one per audience (a single site, the shared gathers,
    /// each site that owns gathers), and swapped in with them on every
    /// rebuild, so a page never advertises a feed its host does not serve.
    /// Not rebuilt per request: the query cache hands out cloned definitions,
    /// so that would deep-clone every gather query to read two strings out of
    /// a few of them.
    feeds: parking_lot::RwLock<Arc<crate::routes::live::FeedAudiences>>,

    /// Search service for full-text search.
    search: Arc<SearchService>,

    /// The follow-up sentiment classifier's queue and worker.
    sentiment: Arc<SentimentQueue>,

    /// AI provider registry for managing LLM configurations.
    ai_providers: Arc<services::ai_provider::AiProviderService>,

    /// AI token budget service for usage tracking and enforcement.
    ai_budgets: Arc<services::ai_token_budget::AiTokenBudgetService>,

    /// AI chat service for streaming chatbot.
    ai_chat: Arc<services::ai_chat::ChatService>,

    /// AI Assistant configuration service.
    ai_assistant: Arc<services::ai_assistant::AssistantService>,

    /// The site's AI profile: guidance beneath the chatbot's and the
    /// Assistant's core prompts.
    ai_profile: Arc<services::ai_profile::AiProfileService>,

    /// Theme engine for template rendering.
    theme: Arc<ThemeEngine>,

    /// Form service for form handling.
    forms: Arc<FormService>,

    /// File service for uploads.
    files: Arc<FileService>,

    /// Cron service for scheduled operations.
    cron: Arc<CronService>,

    /// Precise timers (B278): registration and the scheduler loop.
    timers: Arc<crate::timer::TimerService>,

    /// Prometheus metrics.
    metrics: Arc<Metrics>,

    /// Rate limiter.
    rate_limiter: Arc<RateLimiter>,

    /// Batch operations service.
    batch: Arc<BatchService>,

    /// Runs the bulk actions of the content list and `/api/v1/batch`; holds the
    /// registry of them.
    batch_executor: Arc<crate::batch::BatchExecutor>,

    /// Runs the background exports of stored gathers.
    gather_export: Arc<crate::batch::GatherExportExecutor>,

    /// Stage service for publish operations.
    stage: Arc<StageService>,

    /// The site's languages and the negotiator chain built from them
    /// ([`LanguageSet`]). Replaced whole by [`AppState::reload_languages`]
    /// when the languages page changes anything, so a language added there
    /// is served at once (B161); before, the set was frozen at startup.
    languages: crate::middleware::language::SharedLanguages,

    /// Held through a whole [`AppState::reload_languages`], so two reloads
    /// never interleave: without it a reload that read the table before a
    /// language was added could store its stale set after the reload that
    /// saw the addition, and the new prefix would be a 404.
    languages_reload: tokio::sync::Mutex<()>,

    /// User service for user CRUD with tap integration and caching.
    users: Arc<services::user::UserService>,

    /// Role service for role/permission management with cache invalidation.
    roles: Arc<services::role::RoleService>,

    /// Tile rendering service.
    tiles: Arc<services::tile::TileService>,

    /// Where tile items are placed (BG15 part 14).
    tile_placements: services::tile_placement::TilePlacementService,

    /// URL alias writes.
    aliases: Arc<services::url_alias::UrlAliasService>,

    /// Redirect writes: loop check, cache bump and audit entry, in one place.
    redirects: Arc<services::redirect::RedirectService>,

    /// Menu link writes.
    menu_links: Arc<services::menu_link::MenuLinkService>,

    /// The kernel-internal append-only security audit stream (Epic 4).
    ///
    /// Non-optional kernel infrastructure, distinct from the plugin-gated
    /// `audit` field below: authentication, credential, session, and recovery
    /// events all land here so incident response has one place to look.
    security_audit: Arc<crate::audit::SecurityAudit>,

    /// The WebAuthn relying party (FR-7a / D-34).
    ///
    /// Kernel infrastructure, not a plugin concern: a WASM plugin can neither
    /// hold ceremony state nor speak the browser WebAuthn API. `None` when
    /// `SITE_URL` cannot be a WebAuthn relying party (a bare IP address, most
    /// commonly — browsers refuse WebAuthn on an IP origin anyway) — passkeys
    /// are disabled rather than refusing to start. See
    /// [`services::webauthn::build_webauthn`].
    webauthn: Option<Arc<webauthn_rs::Webauthn>>,

    /// The resolved relying party settings (`WEBAUTHN_RP_ID`,
    /// `WEBAUTHN_RELATED_ORIGINS`): the active RP ID and the related origins,
    /// also when passkeys are disabled.
    webauthn_settings: services::webauthn::RelyingPartySettings,

    /// Encryption at rest for small secrets (B350), built from
    /// `ENCRYPTION_KEY`. `None` when that is unset, which disables every
    /// feature that needs it (TOTP enrolment is the first) rather than
    /// storing a secret unencrypted.
    secret_box: Option<Arc<crate::secret_box::SecretBox>>,

    /// The per-user session index backing multi-device session management
    /// (FR-7b / D-36). Extends tower-sessions; does not fork it.
    session_registry: Arc<services::session_registry::SessionRegistry>,

    /// Kernel-owned account-recovery flow storage (FR-7c / D-38): the nonce,
    /// its TTL, and its single-use property. A plugin never sees this.
    recovery_flows: Arc<services::recovery_flow::RecoveryFlowStore>,

    /// The built-in recovery providers (FR-7c AC-2). They speak the frozen
    /// `tap_account_recovery` contract and are folded by the same owner-scoped
    /// fail-closed fold as any plugin's answer.
    recovery_providers: Vec<Arc<dyn services::recovery_flow::RecoveryProvider>>,

    // --- Optional services (available when configured) ---
    /// Email delivery service (available when SMTP_HOST is configured).
    email: Option<Arc<services::email::EmailService>>,

    /// Text message queue and the providers chosen for `message.send` (B318).
    message: Arc<services::message::MessageService>,
    /// What is wrong with the startup settings (`crate::site_problems`).
    site_problems: crate::site_problems::SiteProblems,
    /// When account mail last logged that it was withheld (Unix seconds).
    mail_warned_at: std::sync::atomic::AtomicI64,

    /// What the email service above was built from, without the secrets, for
    /// the site settings page to show.
    smtp_summary: crate::config::SmtpSummary,

    /// The operator's provider choice for every slot, as read at startup. Nothing
    /// at runtime changes it.
    slots: crate::slots::SlotChoices,

    /// The geocoding service behind the `geo` host interface and the
    /// `geo.geocode` slot.
    geo: Arc<services::geo::GeoService>,

    // --- Optional services (available when their plugins are enabled) ---
    /// Audit logging service.
    audit: Option<Arc<services::audit::AuditService>>,

    /// Content lock service.
    content_lock: Option<Arc<services::content_lock::ContentLockService>>,

    /// Image style service.
    image_styles: Option<Arc<services::image_style::ImageStyleService>>,

    /// OAuth2 service.
    oauth: Option<Arc<services::oauth::OAuthService>>,

    /// Locale service.
    locale: Option<Arc<services::locale::LocaleService>>,

    /// Redirect lookup cache. Always made, and handed out only while the
    /// redirects plugin is enabled (`redirect_cache()`), so enabling the
    /// plugin on a running server turns redirects on without a restart. It
    /// was made only when the plugin was enabled at startup, which left a
    /// plugin enabled later with every redirect ignored (B371).
    redirect_cache: Arc<services::redirect::RedirectCache>,

    /// The operator's `PLUGIN_HTTP_PRIVATE_ALLOW` entries, kept so the webhook
    /// admin can tell an endpoint the plugin may reach from one it may not.
    plugin_http_private_allow: Arc<crate::plugin_http_allow::PluginHttpAllow>,

    /// The configured front page path, cached, and the application `/` is
    /// dispatched through (`routes::front`).
    front_page: crate::routes::front::FrontPageConfig,

    /// The 404 log's channel, writer and settings (B306).
    not_found_log: crate::middleware::not_found_log::NotFoundLogState,

    /// Comment service (available when comments plugin is enabled).
    ///
    /// Uses `OnceLock` rather than `Option` so the service can be
    /// late-initialized when the plugin is enabled after `AppState`
    /// construction (e.g. in test helpers via `init_comments_service()`).
    comments: OnceLock<Arc<services::comment::CommentService>>,

    /// The hostname-to-tenant map `TenantResolution::Host` reads
    /// (`middleware::tenant::TenantDirectory`). Loaded at startup and
    /// rebuilt on a `CacheKind::TenantDomains` bump; empty and unused in
    /// every other resolution mode.
    tenant_domains: Arc<crate::middleware::TenantDirectory>,
}

/// How often host mode reloads its hostname map even without a bump
/// (`middleware::tenant::TenantDirectory::spawn_refresh`).
const TENANT_DOMAIN_REFRESH: std::time::Duration = std::time::Duration::from_secs(60);

/// The rate limits as a server enforces them: each bucket's default, then
/// `TROVATO_RATE_LIMIT_<BUCKET>` or the `rate_limit.<bucket>` setting,
/// environment first, and the per-role counts the same way. What
/// [`AppState`] reads once at start, and `trovato site limits --report`
/// shows as the install wide budgets. A stored setting that cannot be read
/// leaves the compiled default.
pub async fn rate_limit_config_from(db: &PgPool) -> RateLimitConfig {
    let mut rate_limit_config = RateLimitConfig::default();
    let stored_limits = load_rate_limit_overrides(db).await;
    rate_limit_config.apply_overrides(&|key| std::env::var(key).ok(), &|key| {
        stored_limits
            .iter()
            .find(|(stored, _)| stored == key)
            .map(|(_, value)| value.clone())
    });
    let env_limits: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| key.starts_with("TROVATO_RATE_LIMIT_"))
        .collect();
    rate_limit_config.apply_role_overrides(&env_limits, &stored_limits);
    rate_limit_config
}

/// Read every stored `rate_limit.*` override (the bucket defaults,
/// `rate_limit.<bucket>`, and the per-role counts, `rate_limit.<bucket>.<role>`)
/// for the default tenant, as `(key, value)` pairs.
///
/// A read failure is not fatal: the caller keeps the compiled defaults, because
/// refusing to boot over an unreadable *optional* setting would turn a tuning
/// knob into a liveness dependency.
async fn load_rate_limit_overrides(db: &PgPool) -> Vec<(String, String)> {
    // One query for every key under the prefix: the bucket defaults and the
    // per-role counts alike. The role half of a key is open-ended, so there is
    // no list of keys to ask for one by one.
    let rows = sqlx::query_as::<_, (String, serde_json::Value)>(
        "SELECT key, value FROM site_config WHERE key LIKE 'rate\\_limit.%' AND tenant_id = $1",
    )
    .bind(crate::models::tenant::DEFAULT_TENANT_ID)
    .fetch_all(db)
    .await;
    match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|(key, value)| match value {
                serde_json::Value::String(s) => (key, s),
                other => (key, other.to_string()),
            })
            .collect(),
        Err(e) => {
            warn!(error = %e, "failed to read rate limit overrides, using the defaults");
            Vec::new()
        }
    }
}

impl AppState {
    /// Create new application state with database connections.
    ///
    pub async fn new(config: &Config) -> Result<Self> {
        Self::start(config, true).await
    }

    /// The application state a command that does not serve needs, the
    /// plugins and themes loaded as `serve` loads them, without the writes a
    /// starting server makes for itself: no migrations, no catalogue row for
    /// a newly found plugin, no pending `tap_install` claimed (a command that
    /// exits would leave a claimed hook unrun) and no permission registry
    /// stored. What `trovato plugin list` and `trovato site plugin enable`
    /// read the plugins' routes from, and what `trovato theme set` writes
    /// through.
    pub async fn for_inspection(config: &Config) -> Result<Self> {
        Self::start(config, false).await
    }

    /// [`Self::new`], or with `writes` false [`Self::for_inspection`].
    async fn start(config: &Config, writes: bool) -> Result<Self> {
        // Build the tool registry now: a tool that breaks its rules refuses
        // startup instead of the first request.
        let _ = crate::tools::registry();

        // The `full_html` sanitizer keeps a form action on this origin.
        crate::content::set_site_origin(&config.site_url);

        // The `CACHE_TTL*` settings, resolved with the rest of the configuration.
        let cache_config = config.cache.clone();

        // Create PostgreSQL pool
        let db = db::create_pool(config)
            .await
            .context("failed to create database pool")?;

        // Run migrations, unless they run as their own step (`trovato migrate`);
        // then `serve` has already waited until the schema is ready.
        if writes && config.migrate_on_start {
            db::run_migrations(&db)
                .await
                .context("failed to run migrations")?;
        }

        // Create Redis client
        let redis = RedisClient::open(config.redis_url.as_str())
            .context("failed to create Redis client")?;

        // Create the rate limiter here, before anything that dispatches to a
        // plugin: the per-plugin `mail` bucket is checked inside the host
        // function, so every dispatch path has to be able to carry the
        // limiter, the boot-time `tap_install` spawn below included.
        //
        // Trusted proxies (whose X-Forwarded-For is believed) are parsed once by
        // `Config::from_env` from TRUSTED_PROXIES; an empty list ⇒ trust none.
        // The limiter carries them because `resolve_client_ip` reads them there.
        //
        // Each bucket starts at its compiled default and is then overridden by
        // `TROVATO_RATE_LIMIT_<BUCKET>` or the `rate_limit.<bucket>` site config
        // key, environment first. Resolved once here: a site config edit takes
        // effect on the next restart, which is the same as every other setting
        // `AppState::new` reads.
        //
        // Per-role counts (`TROVATO_RATE_LIMIT_<BUCKET>__<ROLE>`,
        // `rate_limit.<bucket>.<role>`) are read in the same pass, with the same
        // precedence.
        let rate_limit_config = rate_limit_config_from(&db).await;
        // Uploaded files are static assets too, and `FILES_URL` decides where
        // they are served from, so the bucket has to follow it rather than assume
        // the default.
        let rate_limiter = Arc::new(
            RateLimiter::new(
                redis.clone(),
                rate_limit_config,
                config.trusted_proxies.clone(),
            )
            .with_static_prefixes(&[
                "/static",
                crate::routes::theme_sheet::PREFIX,
                config.files_url.as_str(),
            ]),
        );

        // Test Redis connection
        let mut conn = redis
            .bounded_connection()
            .await
            .context("failed to connect to Redis")?;

        redis::cmd("PING")
            .query_async::<String>(&mut conn)
            .await
            .context("Redis PING failed")?;

        // Cache generations (`cache::generation`): read them now, before this
        // server fills any cache, so its watcher starts from what was current
        // before anything was cached and sees every write after it.
        let generations_baseline = crate::cache::generation::take_baseline(&redis).await;

        // Create config storage
        // File service with local storage. Created here because config storage
        // stores the bytes of `file` config entities through it.
        let file_storage = crate::file::build_storage(
            &config.file_storage,
            &config.uploads_dir,
            &config.files_url,
        )?;
        let files = Arc::new(
            FileService::new(db.clone(), file_storage)
                .with_upload_ceiling(config.runtime.upload_max_file_size)
                .with_hosted(
                    config.runtime.tenant_resolution == crate::middleware::TenantResolution::Host,
                ),
        );

        let direct_storage = Arc::new(
            DirectConfigStorage::new(db.clone())
                .with_files(files.clone())
                .with_themes(config.themes_dirs.clone()),
        );
        let config_storage: Arc<dyn ConfigStorage> = direct_storage.clone();

        // Create metrics first: every service that owns a cache counts its
        // hits and misses into this one registry, the one `/metrics` encodes.
        let metrics = Arc::new(Metrics::new());

        // Create permission service
        let permissions =
            PermissionService::new(db.clone(), cache_config.ttl_permissions, metrics.clone());

        // Create lockout service
        let lockout =
            LockoutService::new(redis.clone()).with_ip_storage(config.runtime.client_ip_storage);

        // Discover plugins on disk (parse info.toml without compiling WASM).
        // Done before the operator allowlist below so its startup log can
        // tell a known plugin's entry from one naming a plugin nobody
        // installed, rather than announcing every configured entry as active
        // before that is known.
        // A plugin refused for its name is logged here and stops nothing.
        let plugin_path = config.plugin_path();
        let discovery = crate::plugin::discovery::discover(&plugin_path).await;
        discovery.log();
        for why in crate::plugin::discovery::idle_overrides(&plugin_path, &discovery) {
            warn!(reason = %why, "PLUGIN_OVERRIDES has an entry that does nothing");
        }
        let discovered = &discovery.found;

        // The operator allowlist (`PLUGIN_HTTP_PRIVATE_ALLOW`): one client per
        // entry, built once here and shared (behind an `Arc`) by every
        // dispatch path that issues plugin-influenced HTTP: the request
        // path's `tap_services` below, `tap_install`, and `CronService`'s
        // `tap_cron`/`tap_queue_worker` dispatch.
        let plugin_http_allow = Arc::new(crate::host::http::build_plugin_http_allow_runtime(
            &config.plugin_http_private_allow,
            |name| discovered.contains_key(name),
        ));

        // An allowlist entry naming a plugin that was never discovered on
        // disk is inert rather than an error: the plugin may simply not be
        // installed on this deployment yet. One warning per start, naming
        // every such entry, so an operator sees a typo rather than silently
        // wondering why the plugin never reaches its destination.
        let plugin_mail_allow = Arc::new(config.plugin_mail_address_allow.clone());
        let allow_unknown_plugins = config
            .plugin_http_private_allow
            .unknown_plugins(|name| discovered.contains_key(name));
        if !allow_unknown_plugins.is_empty() {
            warn!(
                plugins = ?allow_unknown_plugins,
                "PLUGIN_HTTP_PRIVATE_ALLOW names a plugin that is not installed; the entry is inert"
            );
        }

        // Auto-install any new plugins into plugin_status table.
        // Compute per-plugin should_enable from default_enabled and DISABLED_PLUGINS.
        let discovered_triples: Vec<(&str, &str, bool)> = discovered
            .iter()
            .map(|(name, (info, _))| {
                let should_enable = crate::plugin::gate::should_auto_enable(
                    info.default_enabled,
                    &config.disabled_plugins,
                    name,
                );
                (name.as_str(), info.version.as_str(), should_enable)
            })
            .collect();
        let new_count = if writes {
            plugin_status::auto_install_new_plugins(&db, &discovered_triples)
                .await
                .context("failed to auto-install new plugins")?
        } else {
            0
        };
        if new_count > 0 {
            info!(count = new_count, "auto-installed new plugins");
        }

        // Warn per-entry about DISABLED_PLUGINS that were already installed
        // (env var only affects first-time installs via ON CONFLICT DO NOTHING).
        if !config.disabled_plugins.is_empty() {
            let statuses = plugin_status::get_all_statuses(&db)
                .await
                .unwrap_or_default();
            let installed: std::collections::HashSet<&str> =
                statuses.iter().map(|s| s.name.as_str()).collect();
            let stale: Vec<&str> = config
                .disabled_plugins
                .iter()
                .filter(|p| installed.contains(p.as_str()))
                .map(|s| s.as_str())
                .collect();
            if !stale.is_empty() {
                info!(
                    plugins = ?stale,
                    "DISABLED_PLUGINS entries are already installed; \
                     the env var only affects first-time installs. \
                     Use the admin UI or CLI to change plugin status."
                );
            }
        }

        // Get enabled plugin set
        let enabled_names = plugin_status::get_enabled_names(&db)
            .await
            .context("failed to get enabled plugins")?;
        let enabled_set: std::collections::HashSet<String> = enabled_names.into_iter().collect();
        let enabled_plugins = Arc::new(parking_lot::RwLock::new(enabled_set.clone()));
        // What every write service audits through: a content row when
        // `trovato_audit_log` is enabled (read from the shared set at each
        // write), a security event always.
        let audit_trail = services::audit::AuditTrail::new(
            db.clone(),
            config.runtime.client_ip_storage,
            enabled_plugins.clone(),
        );

        // Create plugin runtime and load only enabled plugins. Resource bounds
        // (pool sizing + per-Store limiter + optional fuel, WASM-4) come from the
        // environment, falling back to the documented defaults.
        let plugin_config = PluginConfig::from_env();
        let mut plugin_runtime =
            PluginRuntime::new(&plugin_config).context("failed to create plugin runtime")?;

        plugin_runtime
            .load_discovered(&discovery, &enabled_set)
            .await
            .context("failed to load plugins")?;
        // A manifest is checked against the kinds this site knows, which only
        // the database can say.
        plugin_runtime.refuse_unknown_item_kinds(&db).await?;
        plugin_runtime
            .find_missing_guards(&discovery, &enabled_set, &db, writes)
            .await?;

        // One line naming every plugin that runs SQL the kernel does not
        // compile, so an operator reading the boot log sees each grant (D-60).
        let raw_sql = plugin_runtime.raw_sql_holders();
        if !raw_sql.is_empty() {
            tracing::warn!(
                plugins = %raw_sql.join(", "),
                "plugins holding raw_sql: SQL the kernel does not compile, with no viewer, stage or language applied"
            );
        }

        // The enabled plugins' asset directories, by name: page builder
        // components under `components/`, templates under `templates/`,
        // stylesheets and other files under `static/`. Read at startup, like
        // the plugins themselves, so a plugin enabled or disabled later
        // changes them on the next restart.
        let mut enabled_plugin_dirs: Vec<(String, PathBuf)> = discovered
            .iter()
            .filter(|(name, _)| enabled_set.contains(*name))
            .map(|(name, (_, dir))| (name.clone(), dir.clone()))
            .collect();
        enabled_plugin_dirs.sort();
        // The kernel's spreads are compiled in: one that does not load, or a
        // name declared twice, stops the start. The enabled plugins'
        // spreads, looks, lens presets and layouts are read once the item
        // types are known, below; a refused one only disables itself.
        crate::display::spread::check_kernel().context("failed to load the kernel spreads")?;
        let page_builder_components = Arc::new(
            crate::content::page_builder_components::ComponentRegistry::load(
                &enabled_plugin_dirs
                    .iter()
                    .map(|(name, dir)| {
                        crate::content::page_builder_components::PluginComponentSource {
                            name: name.clone(),
                            dir: dir.clone(),
                        }
                    })
                    .collect::<Vec<_>>(),
            )
            .context("failed to load page builder components")?,
        );
        page_builder_components
            .check_live(
                |plugin| {
                    discovered.get(plugin).is_some_and(|(info, _)| {
                        info.taps.implements.iter().any(|tap| tap == LIVE_TAP)
                    })
                },
                // A module that did not load was skipped and logged by the
                // loader, as any plugin's is.
                |plugin| {
                    plugin_runtime
                        .get_plugin(plugin)
                        .is_none_or(|loaded| loaded.module.get_export(LIVE_TAP).is_some())
                },
            )
            .context("failed to load page builder components")?;
        let plugin_static_dirs: std::collections::HashMap<String, PathBuf> = enabled_plugin_dirs
            .iter()
            .filter(|(_, dir)| dir.join("static").is_dir())
            .map(|(name, dir)| (name.clone(), dir.join("static")))
            .collect();
        // By plugin, so the theme engine can hold each to what a plugin may
        // ship (no page templates, B364).
        let plugin_template_dirs: Vec<(String, PathBuf)> = enabled_plugin_dirs
            .iter()
            .map(|(name, dir)| (name.clone(), dir.join("templates")))
            .filter(|(_, dir)| dir.is_dir())
            .collect();

        // Provider slots (B315): every plugin the operator chose for a slot
        // must be enabled, offer the slot and implement its tap, or the server
        // refuses to start, as a bad `COOKIE_SECURE` does. A plugin that offers
        // a slot but was not chosen loads as usual and its slot tap is never
        // called; say so once, so an operator sees an unchosen provider.
        // One that was refused for its name stops no start: its slot fails
        // as it does for a provider that is down, and the log says why. One
        // whose manifest cannot be used still does.
        let refused_provider = |name: &str| {
            enabled_set.contains(name) && discovery.refusal(name).is_some_and(|r| r.for_name)
        };
        for (def, name) in config.slots.plugin_choices() {
            if refused_provider(&name) {
                tracing::error!(
                    plugin = %name,
                    slot = def.id,
                    "the plugin chosen for a slot was refused (see above): the slot does not work"
                );
                continue;
            }
            let facts = discovered
                .get(&name)
                .map(|(info, _)| crate::slots::ProviderFacts {
                    enabled: enabled_set.contains(&name),
                    provides: info.slots.provides.clone(),
                    implements: info.taps.implements.clone(),
                    host_interfaces: info
                        .capabilities
                        .as_ref()
                        .map(|c| c.host_interfaces.clone())
                        .unwrap_or_default(),
                });
            crate::slots::check_provider(def, &name, facts).map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        for (name, (info, _)) in discovered {
            if !enabled_set.contains(name) {
                continue;
            }
            for slot_id in &info.slots.provides {
                let chosen = config.slots.plugin_choices().iter().any(|(def, p)| {
                    p == name && (def.id == slot_id || def.default_from == Some(slot_id.as_str()))
                });
                if !chosen {
                    info!(
                        plugin = %name,
                        slot = %slot_id,
                        "plugin offers a slot but the operator has not chosen it; its slot tap is never called"
                    );
                }
            }
        }

        // Run pending plugin migrations for enabled plugins
        let enabled_discovered: std::collections::HashMap<
            String,
            (crate::plugin::PluginInfo, std::path::PathBuf),
        > = discovered
            .iter()
            .filter(|(name, _)| enabled_set.contains(*name))
            .map(|(name, found)| (name.clone(), found.clone()))
            .collect();
        if writes && config.migrate_on_start {
            let mut lock = crate::migrate::MigrationLock::acquire(&db).await?;
            lock.set_policy(crate::migrate::Policy::default()).await?;
            let applied = crate::migrate::run_plugins(&mut lock, &enabled_discovered).await?;
            crate::release::record_at_start(lock.conn()).await?;
            lock.release().await?;
            if !applied.is_empty() {
                // The servers already running read the functions again too.
                let kinds = [crate::cache::generation::CacheKind::SitePlugins];
                if let Err(e) = crate::cache::generation::bump_now(&redis, &kinds).await {
                    warn!(error = %e, "running servers were not told of the plugin migrations");
                }
            }
        }

        // What plugins and administrators added to the database's functions,
        // the migrations above included, so that raw SQL calls none of them by
        // the name of a listed one.
        crate::host::sql_functions::learn(&db)
            .await
            .context("failed to read the database's functions")?;

        let plugin_runtime = Arc::new(plugin_runtime);

        // Create tap registry
        let tap_registry = Arc::new(TapRegistry::from_plugins(&plugin_runtime));

        // A chosen provider whose module failed to compile was skipped by the
        // loader; the manifest check above cannot see that, so check the
        // loaded set too.
        for (def, plugin) in config.slots.plugin_choices() {
            if plugin_runtime.get_plugin(&plugin).is_none() && !refused_provider(&plugin) {
                anyhow::bail!(
                    "{}: plugin {plugin} is chosen for slot {} but its module did not load (see the plugin errors above)",
                    def.setting(),
                    def.id
                );
            }
        }

        // Create tap dispatcher
        let tap_dispatcher = Arc::new(TapDispatcher::new(
            plugin_runtime.clone(),
            tap_registry.clone(),
        ));

        // The field kinds plugins declare, asked for once: enabling or
        // disabling a plugin takes effect when the server restarts, so this
        // is the set for the life of the server.
        let field_kinds = crate::content::field_kinds::load(&tap_dispatcher).await;

        // Initialize the email service.
        //
        // Built here, before the first tap dispatch (`tap_install` below) and the
        // tap services template, because the `mail` host interface is served
        // from both: a plugin sending mail uses this same service, and therefore
        // the same transport, `from` address and circuit breakers the kernel's
        // own mail uses, on every dispatch path.
        //
        // The transport is the operator's choice of providers for the
        // `mail.transport` slots (`SLOT_MAIL_TRANSPORT`, `docs/design/slots.md`).
        // With no setting it is the SMTP transport alone, built only when
        // `SMTP_HOST` is set, as before. A plugin provider needs the tap
        // dispatcher, which exists by this point, so nothing about the order of
        // startup moved.
        let smtp: Option<Arc<dyn services::mail_transport::MailTransport>> =
            config.smtp_host.as_ref().and_then(|host| {
                match services::mail_transport::SmtpTransport::new(
                    host,
                    config.smtp_port,
                    config.smtp_username.as_deref(),
                    config.smtp_password.as_deref(),
                    &config.smtp_encryption,
                ) {
                    Ok(transport) => {
                        info!(host = %host, port = config.smtp_port, "SMTP email service configured");
                        Some(Arc::new(transport) as Arc<dyn services::mail_transport::MailTransport>)
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "failed to initialize email service");
                        None
                    }
                }
            });
        let slot_services = RequestServices::for_background(
            db.clone(),
            None,
            None,
            crate::host::http::build_outbound_client(),
        )
        .with_plugin_runtime(plugin_runtime.clone())
        .with_http_allow(plugin_http_allow.clone())
        .with_mail_address_allow(plugin_mail_allow.clone());
        let email = services::mail_slot::build_transport(
            &config.slots,
            smtp,
            &tap_dispatcher,
            &slot_services,
        )
        .map(|transport| {
            Arc::new(services::email::EmailService::new(
                db.clone(),
                transport,
                config.smtp_from_email.clone(),
                config.site_url.clone(),
                config.mail.clone(),
            ))
        });

        // The text message queue (B318): the providers the operator chose for
        // `message.send`, none by default, which refuses every send.
        let message = Arc::new(services::message::MessageService::new(
            db.clone(),
            services::message::build_transport(&config.slots, &tap_dispatcher, &slot_services),
            config.message.clone(),
        ));

        // The geocoding service (`geo.geocode` slot, `SLOT_GEO_GEOCODE`). The
        // providers are the operator's choice, each with the minimum interval
        // its manifest declared; the cache and the pace live in the service.
        let geo_providers: Vec<services::geo::GeoProvider> = config
            .slots
            .providers(crate::slots::GEO_GEOCODE)
            .iter()
            .map(|p| services::geo::GeoProvider {
                provider: p.clone(),
                min_interval: match p {
                    crate::slots::Provider::Plugin(name) => enabled_discovered
                        .get(name)
                        .and_then(|(info, _)| {
                            info.slots.min_interval_ms.get(crate::slots::GEO_GEOCODE)
                        })
                        .map_or(std::time::Duration::ZERO, |ms| {
                            std::time::Duration::from_millis(*ms)
                        }),
                    crate::slots::Provider::Builtin => std::time::Duration::ZERO,
                },
            })
            .collect();
        let geo = Arc::new(services::geo::GeoService::new(
            db.clone(),
            geo_providers,
            tap_dispatcher.clone(),
            slot_services.clone(),
            config.geocode_cache_days,
        ));

        // The file scan service (`file.scan` slot, `SLOT_FILE_SCAN`), given to the
        // file service built earlier so every store passes through it.
        let scan_providers: Vec<services::file_scan::ScanProvider> = config
            .slots
            .providers(crate::slots::FILE_SCAN)
            .iter()
            .map(|p| services::file_scan::ScanProvider {
                provider: p.clone(),
                input: match p {
                    crate::slots::Provider::Plugin(name) => {
                        services::file_scan::ScanInput::from_manifest(
                            enabled_discovered
                                .get(name)
                                .and_then(|(info, _)| info.slots.input.get(crate::slots::FILE_SCAN))
                                .map(String::as_str),
                        )
                    }
                    crate::slots::Provider::Builtin => services::file_scan::ScanInput::Hash,
                },
            })
            .collect();
        files.set_scanner(Arc::new(services::file_scan::FileScanService::new(
            db.clone(),
            scan_providers,
            tap_dispatcher.clone(),
            slot_services.clone(),
            config.file_scan,
        )));

        use crate::tap::{RequestServices, RequestState, UserContext};

        // Dispatch tap_install for enabled plugins that haven't had it called yet.
        // This covers both auto-installed plugins (first server start after adding
        // a plugin with default_enabled=true) and CLI-installed plugins (first
        // server start after `trovato plugin install <name>`).
        //
        // Runs in a background task so the HTTP server starts immediately rather
        // than blocking for up to 150 s per plugin.
        //
        // Only plugins this server loaded: another server, or a plugin
        // enabled after this one read the statuses, is not ours to install.
        // Claiming it would spend its tap_install on a server that has no
        // handler for it and run its first tap_enable from here.
        let pending: Vec<String> = if writes {
            plugin_status::get_pending_tap_install(&db)
                .await
                .context("failed to query pending tap_install")?
                .into_iter()
                .filter(|name| plugin_runtime.get_plugin(name).is_some())
                .collect()
        } else {
            Vec::new()
        };
        // The item service is built further down. The install task waits for
        // it, so `item-api` calls from `tap_install` are decided rather than
        // refused for want of one. The gather service travels with it, so
        // `query` from `tap_install` runs rather than answering
        // `ERR_NO_SERVICES`.
        let mut tap_install_items: Option<
            tokio::sync::oneshot::Sender<(Arc<ItemService>, Arc<GatherService>)>,
        > = None;
        // The plugins whose tap_install this server claimed: their first
        // tap_enable follows, through `plugin::lifecycle` once the state is
        // built (per site, and stopping the plugin if it fails).
        let mut first_enables: Option<tokio::sync::oneshot::Receiver<Vec<String>>> = None;
        if !pending.is_empty() {
            let (items_tx, items_rx) = tokio::sync::oneshot::channel();
            tap_install_items = Some(items_tx);
            let (claimed_tx, claimed_rx) = tokio::sync::oneshot::channel();
            first_enables = Some(claimed_rx);
            let tap_install_db = db.clone();
            let tap_install_dispatcher = tap_dispatcher.clone();
            let tap_install_limiter = rate_limiter.clone();
            let tap_install_email = email.clone();
            let tap_install_message = message.clone();
            let tap_install_http_allow = plugin_http_allow.clone();
            let tap_install_mail_allow = plugin_mail_allow.clone();
            tokio::spawn(async move {
                let http = crate::host::http::build_outbound_client();
                // The sender drops only when `AppState::new` failed before
                // building the item service. Claim nothing then: a claim
                // stands even when its dispatch fails, so dispatching from a
                // server that is not starting would spend each hook the next
                // healthy start should run.
                let Ok((items, gather)) = items_rx.await else {
                    warn!(
                        pending = pending.len(),
                        "startup failed; tap_install left pending for the next start"
                    );
                    return;
                };
                let mut claimed = Vec::new();
                for plugin_name in &pending {
                    // Claim before dispatching: with several servers starting
                    // together, only the one whose claim lands runs it.
                    match plugin_status::claim_tap_install(&tap_install_db, plugin_name).await {
                        Ok(true) => claimed.push(plugin_name.clone()),
                        Ok(false) => {
                            info!(plugin = %plugin_name, "tap_install already claimed by another server");
                            continue;
                        }
                        Err(e) => {
                            error!(
                                plugin = %plugin_name,
                                error = %e,
                                "failed to claim tap_install; skipping it"
                            );
                            continue;
                        }
                    }
                    let mut install_services = RequestServices::for_background(
                        tap_install_db.clone(),
                        None,
                        None,
                        http.clone(),
                    )
                    .with_plugin_runtime(tap_install_dispatcher.runtime().clone())
                    .with_rate_limiter(tap_install_limiter.clone())
                    .with_http_allow(tap_install_http_allow.clone())
                    .with_mail_address_allow(tap_install_mail_allow.clone());
                    if let Some(ref email) = tap_install_email {
                        install_services = install_services.with_email(email.clone());
                    }
                    install_services = install_services.with_message(tap_install_message.clone());
                    install_services.set_item_service(&items);
                    install_services.set_gather_service(&gather);
                    let install_state =
                        RequestState::new(UserContext::anonymous(), install_services.clone());
                    // The claim stands whatever happens; to retry, set
                    // tap_install_called = FALSE in plugin_status and restart.
                    match tap_install_dispatcher
                        .dispatch_to_plugin_outcome("tap_install", "{}", plugin_name, install_state)
                        .await
                    {
                        DispatchOutcome::Ok(_) => {
                            info!(plugin = %plugin_name, "tap_install dispatched");
                        }
                        DispatchOutcome::NoHandler => {
                            debug!(plugin = %plugin_name, "plugin does not export tap_install");
                        }
                        failed => {
                            warn!(
                                plugin = %plugin_name,
                                outcome = ?failed,
                                "tap_install failed; reset tap_install_called = FALSE in \
                                 plugin_status to retry"
                            );
                        }
                    }
                }
                let _ = claimed_tx.send(claimed);
            });
        }

        // Create menu registry from plugins by invoking tap_menu
        let menu_state = RequestState::without_services(UserContext::anonymous());
        let menu_results = tap_dispatcher.dispatch("tap_menu", "{}", menu_state).await;
        let menu_jsons: Vec<(String, String)> = menu_results
            .into_iter()
            .map(|r| (r.plugin_name, r.output))
            .collect();
        let mut menu_registry = MenuRegistry::from_tap_results(menu_jsons);

        // Register core "Home" menu item
        menu_registry.register(crate::menu::MenuDefinition {
            path: "/".to_string(),
            title: "Home".to_string(),
            plugin: crate::plugin::names::CORE.to_string(),
            permission: String::new(),
            callback: String::new(),
            parent: None,
            weight: -10,
            visible: true,
            method: "GET".to_string(),
            handler_type: "page".to_string(),
            local_task: false,
            request_headers: Vec::new(),
        });

        let menu_registry = Arc::new(menu_registry);
        let openapi: Arc<str> = crate::routes::route_metadata::RouteRegistry::openapi_document(
            &menu_registry.all().cloned().collect::<Vec<_>>(),
            &[],
        )
        .to_string()
        .into();
        let openapi = parking_lot::RwLock::new(openapi);

        // Create content type registry. Before the permissions: whose a content
        // type is decides whose its permissions are.
        let content_types = Arc::new(ContentTypeRegistry::new(
            db.clone(),
            cache_config.ttl_content_types,
            metrics.clone(),
        ));
        content_types.set_field_kinds(field_kinds.clone());
        direct_storage.set_field_kinds(field_kinds.clone());
        // Looked at before the types are loaded: another server starting beside
        // this one may divide them meanwhile.
        let divided =
            crate::services::catalogue_split::done(&db, crate::catalogue::DefinitionKind::ItemType)
                .await?;
        let declared_types = content_types
            .sync_from_plugins(&tap_dispatcher)
            .await
            .context("failed to sync content types")?;
        // Once, at the first start after the upgrade to it: which types are the
        // catalogue's, which every site has of its own from now on (hosted
        // tenancy part S5). Before any request is answered.
        if !divided {
            if writes {
                crate::services::catalogue_split::item_types(&db, &declared_types)
                    .await
                    .context("failed to give every site its own item types")?;
            }
            content_types
                .reload_from_db()
                .await
                .context("failed to load content types")?;
        }

        // Plugin permissions, collected the same way and for the same reason: a
        // permission declaration is a constant, so it is gathered once here
        // rather than asked for during a request. Dispatched without services,
        // like `tap_menu`.
        //
        // Unlike the other two registries this one is also written to the
        // database, because it has a consumer that is not this process:
        // `config import` validates a role file's permission list from a CLI
        // that has a pool and no `AppState`. Until this dispatch existed, a
        // plugin's permissions were in no list the kernel could consult, so they
        // could not be granted from the grid or named in a config file, and the
        // grid's save revoked them.
        let plugin_permissions = {
            let perm_state = RequestState::without_services(UserContext::anonymous());
            let silent: Vec<String> = plugin_runtime
                .plugins()
                .values()
                .filter(|p| !p.info.taps.implements.iter().any(|tap| tap == "tap_perm"))
                .map(|p| p.info.name.clone())
                .collect();
            let results = tap_dispatcher.dispatch("tap_perm", "{}", perm_state).await;
            let registry =
                crate::plugin::permission_registry::PluginPermissionRegistry::from_tap_results(
                    results
                        .into_iter()
                        .map(|r| (r.plugin_name, r.output))
                        .collect(),
                )
                .with_silent(silent);
            // Whose each one is depends on what the site has stored (B366). A
            // failure is logged and not fatal: the site boots with the
            // declarations as they came, and the stored ones as they were.
            let registry =
                match crate::plugin::permission_registry::settle(&db, &registry, writes).await {
                    Ok(settled) => settled,
                    Err(e) => {
                        error!(
                            error = format!("{e:#}"),
                            "failed to settle the declared plugin permissions"
                        );
                        registry
                    }
                };
            registry.log_rejections();
            if !registry.is_empty() {
                info!(count = registry.len(), "registered plugin permissions");
            }
            Arc::new(registry)
        };

        // Admin sidebar links and dashboard cards, collected the same way and
        // for the same reason: a declaration is a constant, so it is gathered
        // once here rather than asked for during a request. Dispatched
        // without services, like `tap_menu` and `tap_perm` — a plugin names a
        // path and a permission, it does not need a DB handle to do that.
        let plugin_admin_nav = {
            let admin_nav_state = RequestState::without_services(UserContext::anonymous());
            let results = tap_dispatcher
                .dispatch("tap_admin_nav", "{}", admin_nav_state)
                .await;
            let registry = crate::plugin::admin_nav_registry::AdminNavRegistry::from_tap_results(
                results
                    .into_iter()
                    .map(|r| (r.plugin_name, r.output))
                    .collect(),
            );
            if !registry.is_empty() {
                info!(count = registry.len(), "registered plugin admin nav links");
            }
            Arc::new(registry)
        };

        // Tools plugins declare (B419e), collected the same way: a declaration
        // is a constant, so it is gathered once here and checked against the
        // kernel's tools and the permissions that exist. Dispatched without
        // services. A bad declaration is dropped with a reason, never a failed
        // boot.
        let plugin_tools = {
            let tools_state = RequestState::without_services(UserContext::anonymous());
            let results = tap_dispatcher
                .dispatch("tap_tools", "{}", tools_state)
                .await;
            let tools = crate::tools::PluginTools::from_tap_results_checked(
                results
                    .into_iter()
                    .map(|r| (r.plugin_name, r.output))
                    .collect(),
                &|plugin, permission| plugin_permissions.may_ask_for(plugin, permission),
            );
            // Only the enabled plugins are loaded, so every one that answered is
            // enabled; keep the live set equal to the enabled set from here on.
            if !tools.names().is_empty() {
                info!(count = tools.names().len(), "registered plugin tools");
            }
            Arc::new(tools)
        };

        // Assistant scopes, collected the same way and for the same reason: a
        // scope names a route the kernel has to serve and a permission it has to
        // check, so it must be known before the first request. Dispatched
        // without services, like `tap_menu` — a scope declaration is a constant,
        // not a query.
        let assistant_scopes = {
            let scope_state = RequestState::without_services(UserContext::anonymous());
            let results = tap_dispatcher
                .dispatch("tap_assistant_scopes", "{}", scope_state)
                .await;
            let registry = AssistantRegistry::from_tap_results(
                results
                    .into_iter()
                    .map(|r| (r.plugin_name, r.output))
                    .collect(),
                &|name| {
                    crate::tools::registry().get(name).is_some() || plugin_tools.get(name).is_some()
                },
            );
            if !registry.is_empty() {
                info!(count = registry.len(), "registered assistant scopes");
            }
            Arc::new(registry)
        };

        // What the enabled plugins add to the display layer, as data
        // (`docs/design/display.md`, section 8): read before the theme engine
        // loads templates, so it lints each plugin's display templates under
        // the plugin rules. Lens presets apply only to the declaring plugin's
        // own item types.
        {
            // Judged by the shipped type, not by the main site's copy of it: a
            // preset is for every site.
            let shipped: std::collections::HashMap<String, crate::models::ItemType> =
                crate::models::ItemType::list_shared(&db)
                    .await
                    .context("failed to list item types for lens presets")?
                    .into_iter()
                    .map(|t| (t.item_type.type_name.clone(), t.item_type))
                    .collect();
            let owners: std::collections::HashMap<String, String> = shipped
                .iter()
                .map(|(name, t)| (name.clone(), t.plugin.clone()))
                .collect();
            let fields_of = |item_type: &str| {
                shipped
                    .get(item_type)
                    .map(|t| crate::content::definitions_of(&t.settings))
            };
            let refused = crate::display::plugin_defs::load(
                &enabled_plugin_dirs
                    .iter()
                    .map(|(name, dir)| crate::display::plugin_defs::PluginDir {
                        name: name.clone(),
                        dir: dir.clone(),
                    })
                    .collect::<Vec<_>>(),
                &crate::display::plugin_defs::ItemTypes {
                    owners: &owners,
                    fields: &fields_of,
                },
            );
            if !refused.is_empty() {
                tracing::warn!(
                    count = refused.len(),
                    "plugin display definitions refused; each is disabled and the site keeps working"
                );
            }
        }

        // Build the lightweight-record type registry (P11g / D-53, D-54) from
        // every loaded plugin's `[[record_types]]` declarations. Validated here
        // against each plugin's effective DB allowlist and against the content-type
        // names, since both are now known. Rejected declarations are logged, not
        // fatal — one plugin's bad record declaration must not abort boot.
        let record_types = {
            let content_type_names: std::collections::HashSet<String> = content_types
                .list_all()
                .await
                .into_iter()
                .map(|ct| ct.machine_name)
                .collect();
            let sources: Vec<(
                &str,
                &crate::plugin::DbPolicy,
                &[crate::plugin::RecordTypeDecl],
            )> = plugin_runtime
                .plugins()
                .iter()
                .map(|(name, plugin)| {
                    (
                        name.as_str(),
                        plugin.db_policy().as_ref(),
                        plugin.info.record_types.as_slice(),
                    )
                })
                .collect();
            let (registry, errors) =
                crate::content::RecordTypeRegistry::build(sources, &content_type_names);
            for err in &errors {
                warn!(error = %err, "skipping invalid lightweight-record declaration");
            }
            // The kernel's own built-in record type (B185): terms of one
            // category, listed through the same lightweight-record gather path
            // a plugin's record type uses. Not plugin-declared, so it is added
            // directly rather than through `build`'s allowlist check.
            let registry = registry.with_builtin(
                crate::content::category_term_record_type(),
                &content_type_names,
            );
            if !registry.is_empty() {
                info!(
                    count = registry.len(),
                    "registered lightweight-record types"
                );
            }
            Arc::new(registry)
        };

        // Create category service
        let categories =
            CategoryService::new(db.clone(), cache_config.ttl_categories, metrics.clone());
        categories.set_audit_trail(audit_trail.clone());

        // Build Gather extension registry from plugin tap_gather_extend declarations
        let gather_extensions = {
            let mut registry = GatherExtensionRegistry::new();
            let extend_state = RequestState::without_services(UserContext::anonymous());
            let extend_results = tap_dispatcher
                .dispatch("tap_gather_extend", "{}", extend_state)
                .await;

            let mut declarations = Vec::new();
            for result in extend_results {
                match serde_json::from_str::<GatherExtensionDeclaration>(&result.output) {
                    Ok(decl) => declarations.push((result.plugin_name, decl)),
                    Err(e) => {
                        tracing::warn!(
                            plugin = %result.plugin_name,
                            error = %e,
                            "failed to parse tap_gather_extend response"
                        );
                    }
                }
            }

            let warnings = registry.apply_declarations(declarations);
            for warning in &warnings {
                tracing::warn!("{}", warning);
            }

            Arc::new(registry)
        };

        let secret_box = config
            .encryption_key
            .map(|key| Arc::new(crate::secret_box::SecretBox::new(*key.as_bytes())));

        // Create AI provider service (also backs gather semantic search,
        // so it is built before it).
        let ai_providers = Arc::new(
            services::ai_provider::AiProviderService::with_operator(
                db.clone(),
                &config.ai_operator,
            )?
            .with_secret_box(secret_box.clone()),
        );
        tracing::info!(operator = %config.ai_operator, "loaded TROVATO_AI");

        // Create gather service and load queries
        let gather = GatherService::new(
            db.clone(),
            categories.clone(),
            gather_extensions,
            crate::gather::GatherConfig {
                ttl: cache_config.ttl_gather_queries,
                max_page_size: config.gather_max_page_size,
                access: config.runtime.gather_access,
            },
            Some(ai_providers.clone()),
            metrics.clone(),
        );
        // Once, at the first start after the upgrade to it: which gathers are the
        // catalogue's, and which every site has of its own from now on (hosted
        // tenancy part S7). Before they are loaded and any request is answered.
        if writes {
            // On the heap: this future is a part of the one that starts the server,
            // whose size is the stack every start takes.
            Box::pin(async {
                let behind = crate::plugin::migration::with_pending(&db, discovered)
                    .await
                    .context("failed to read which plugins are behind")?;
                let divided = crate::services::catalogue_split::gathers(&db, &behind, discovered)
                    .await
                    .context("failed to give every site its own gathers")?;
                if divided.is_some() {
                    // A page the release before kept names no site, so a site's change
                    // would not reach it: every kept page goes, this once.
                    crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
                }
                anyhow::Ok(())
            })
            .await?;
        }
        Box::pin(gather.load_queries())
            .await
            .context("failed to load gather queries")?;

        // Register core default gather queries (only adds if not already in DB)
        Box::pin(gather.register_default_views())
            .await
            .context("failed to register default gather queries")?;

        // What the kernel and the enabled plugins ship, as the code shipped it
        // (hosted tenancy part S4): one statement, and none on a request.
        crate::catalogue::record_shipped(&db, |name| enabled_set.contains(name))
            .await
            .context("failed to record the catalogue")?;

        // Feed autodiscovery, per audience, from the same query sets the live
        // feed routes are built from (replaced on every rebuild).
        let feeds =
            parking_lot::RwLock::new(Arc::new(crate::routes::live::FeedAudiences::from_gather(
                &gather,
                matches!(
                    config.runtime.tenant_resolution,
                    crate::middleware::TenantResolution::Host
                ),
            )));

        // Load languages early so locale service can pre-load translations
        // and the trans filter is available when theme engine is created.
        let languages = crate::models::Language::list_all(&db)
            .await
            .context("failed to load languages")?;
        let known_languages: Vec<String> = languages.iter().map(|l| l.id.clone()).collect();
        let default_language = languages
            .iter()
            .find(|l| l.is_default)
            .map(|l| l.id.clone())
            .unwrap_or_else(|| "en".to_string());
        info!(
            count = known_languages.len(),
            default = %default_language,
            "loaded languages"
        );

        // The language set and its negotiator chain. Plugins are told the
        // languages from here, so this comes before anything calls one.
        let prefix_default =
            crate::models::SiteConfig::get(&db, crate::middleware::language::PREFIX_DEFAULT_KEY)
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
        let languages = Arc::new(parking_lot::RwLock::new(Arc::new(LanguageSet::new(
            known_languages.clone(),
            default_language.clone(),
            prefix_default,
        ))));
        plugin_runtime.set_languages(languages.clone());

        // Initialize locale service (before theme engine so trans filter is available)
        let locale = if enabled_set.contains(crate::plugin::names::LOCALE) {
            let locale_service = services::locale::LocaleService::new(db.clone(), metrics.clone());
            locale_service.set_default_language(&default_language);
            if let Err(e) = locale_service.load_language(&default_language).await {
                tracing::warn!(error = %e, "failed to pre-load locale translations");
            }
            Some(Arc::new(locale_service))
        } else {
            None
        };
        crate::i18n::set_locale(locale.clone());

        // Create theme engine. The search path is a `Config` field, resolved at
        // startup, so an embedder points the engine at its own templates by
        // setting a field rather than exporting `TEMPLATES_DIR`.
        //
        // The enabled plugins' `templates/` directories come first, so they
        // are the lowest precedence: a plugin adds templates (a page builder
        // component's, for one) and cannot replace the kernel's, and a theme
        // on TEMPLATES_DIR overrides a plugin's as it overrides the kernel's.
        let template_dirs: Vec<PathBuf> = plugin_template_dirs
            .iter()
            .map(|(_, dir)| dir)
            .chain(config.templates_dirs.iter())
            .cloned()
            .collect();
        info!(template_dirs = ?template_dirs, "loading templates from search path");
        let (themes, refused_themes) =
            crate::theme::registry::discover_with_refusals(&config.themes_dirs);
        info!(themes = themes.len(), themes_dirs = ?config.themes_dirs, "discovered themes");
        // A kernel, plugin or app template that does not parse stops startup
        // with an error naming each broken file and Tera's message (B138). It
        // used to log a warning and carry on with an empty engine, so every
        // page rendered untemplated and the cause was one warning line. A
        // deployment theme that does not parse is refused instead, in
        // `with_themes`, and the site keeps the stock theme.
        //
        // The static files are read off the async threads: a large
        // `STATIC_DIR` must not hold up the probes answering meanwhile.
        let asset_versions = {
            let static_dirs = config.runtime.static_dirs.clone();
            let index_dirs = crate::routes::static_files::index_dirs(&config.runtime);
            let plugin_dirs = plugin_static_dirs.clone();
            tokio::task::spawn_blocking(move || {
                let mut versions = crate::theme::asset_version::AssetVersions::of_install(
                    &static_dirs,
                    &index_dirs,
                );
                for (plugin, dir) in &plugin_dirs {
                    versions.add_own(
                        &format!("/static/plugins/{plugin}"),
                        &crate::routes::static_files::content_hashes(std::slice::from_ref(dir)),
                    );
                }
                versions
            })
            .await
            .context("failed to version the static files")?
        };
        let theme = ThemeEngine::with_plugin_templates(
            &plugin_template_dirs,
            &template_dirs,
            locale.clone(),
            metrics.clone(),
        )
        .inspect_err(|e| {
            tracing::error!(
                error = %e,
                "templates on the search path do not load; the server cannot start"
            );
        })
        .context("failed to load templates from the search path")?
        .with_components(page_builder_components.clone())
        .context("failed to load page builder components")?
        .with_asset_versions(asset_versions)
        .with_themes(themes, &template_dirs, locale.clone())
        .with_refused(refused_themes);
        let theme = Arc::new(theme);

        // Create form service
        // The `form.human_check` slot (B317a): which forms ask an anonymous
        // visitor for the check, and the provider that describes and verifies
        // it. With the built in provider no form is marked.
        let human_check = Arc::new(services::human_check::HumanCheck::new(
            &config.slots,
            config.human_check_forms.clone(),
        ));
        let forms = Arc::new(
            FormService::new(db.clone(), tap_dispatcher.clone(), theme.clone())
                .with_human_check(human_check.clone()),
        );

        // Create cache layer (Moka L1 + Redis L2)
        let cache = CacheLayer::new(redis.clone(), metrics.clone());

        // Create search service
        let search = Arc::new(SearchService::new(db.clone(), cache.clone()));
        let sentiment = Arc::new(SentimentQueue::start(
            search.clone(),
            ai_providers.clone(),
            db.clone(),
        ));

        // (ai_providers was created earlier, before the
        // gather service, since gather semantic search depends on them.)

        // Create AI token budget service
        let ai_budgets = Arc::new(services::ai_token_budget::AiTokenBudgetService::new(
            db.clone(),
        ));

        // Create AI chat service
        let ai_chat = Arc::new(services::ai_chat::ChatService::new(
            db.clone(),
            ai_providers.clone(),
            search.clone(),
        ));

        // The AI Assistant's configuration. The turn loop itself takes
        // `&AppState`, because it needs the tap dispatcher, the scope registry,
        // the provider service and the budget service all at once.
        let ai_assistant = Arc::new(services::ai_assistant::AssistantService::new(db.clone()));
        let ai_profile = Arc::new(services::ai_profile::AiProfileService::new(db.clone()));

        // Build shared RequestServices for tap dispatch.
        // This gives plugins access to DB, cache, AI, and HTTP from host functions.
        let tap_http = crate::host::http::build_outbound_client();
        // One shared field-access decision cache (design amendment α). Set on the
        // tap_services template so ItemService (built from it below) and every
        // production tap dispatch — including the `variables::set` flush — operate
        // on the same instance.
        let field_access_cache = std::sync::Arc::new(crate::tap::new_field_access_cache());

        let mut tap_services = RequestServices::for_request(
            db.clone(),
            Some(cache.clone()),
            Some(ai_providers.clone()),
            Some(ai_budgets.clone()),
            tap_http,
        )
        // Attach the runtime so plugin host functions can invoke other plugins
        // (FR-4a). Cloned into item/user/comment services below, so they inherit it.
        .with_plugin_runtime(plugin_runtime.clone())
        .with_field_access_cache(field_access_cache)
        // Arms the per-plugin `mail` bucket on every request-path dispatch; the
        // cron and queue-worker paths get it from `CronService` below.
        .with_rate_limiter(rate_limiter.clone())
        .with_http_allow(plugin_http_allow.clone())
        .with_mail_address_allow(plugin_mail_allow.clone())
        // One registry for the whole process, so its parsed-key cache (B273)
        // is shared across every request-path plugin call.
        .with_crypto_keys(Arc::new(services::crypto_keys::CryptoKeyRegistry::new(
            db.clone(),
        )));
        if let Some(ref email) = email {
            tap_services = tap_services.with_email(email.clone());
        }
        tap_services = tap_services.with_message(message.clone());
        let tap_services = tap_services;

        // The human check provider's sources join the policy once, now that
        // its plugin is loaded: a provider whose sources change needs a
        // restart. A description the kernel refuses adds nothing, and the
        // marked forms then refuse every anonymous submission.
        let mut runtime = config.runtime.clone();
        if human_check.provider().is_some() {
            let asking = crate::tap::RequestState::new(
                crate::tap::UserContext::anonymous(),
                tap_services.clone(),
            );
            match human_check.describe(&tap_dispatcher, &asking).await {
                Ok(widget) => {
                    runtime.security_headers = runtime
                        .security_headers
                        .with_sources("script-src", &widget.csp.script_src)
                        .with_sources("frame-src", &widget.csp.frame_src)
                        .with_sources("connect-src", &widget.csp.connect_src);
                }
                Err(why) => warn!(
                    reason = %why,
                    "the human check provider gave no usable description at startup: the policy gains no sources"
                ),
            }
        }

        // Create item service (needs tap_services for presave/insert/update taps).
        let items = Arc::new(ItemService::new(
            db.clone(),
            tap_dispatcher.clone(),
            tap_services.clone(),
            cache_config.ttl_items,
            metrics.clone(),
        ));
        let groups = Arc::new(crate::group::GroupService::new(
            db.clone(),
            items.clone(),
            content_types.clone(),
        ));
        if let Some(ref email) = email {
            groups.set_email(email.clone());
        }
        items.set_page_builder_components(page_builder_components.clone());
        // A page builder gather reference's arguments are checked on save
        // against the gather's own (B540), for a gather the writer may run:
        // one they may not is treated as one that does not exist. Weak: the
        // gather service holds the item service, so a strong handle here
        // would keep both alive.
        {
            let gather = Arc::downgrade(&gather);
            items.set_gather_arguments(Arc::new(
                move |id: &str, writer: &crate::tap::UserContext| {
                    gather
                        .upgrade()?
                        .get_query(id)
                        .filter(|query| crate::gather::authorize_gather(writer, query).is_ok())
                        .map(|query| query.definition.declared_arguments())
                },
            ));
        }
        items.set_audit_trail(audit_trail.clone());
        items.set_field_kinds(field_kinds.clone());
        items.set_content_types((*content_types).clone());
        // A media item's source reads an image's dimensions from the store.
        items.set_file_storage(files.storage().clone());
        // A site's uploaded logo is served because its theme prints it.
        items.set_theme(theme.clone());
        // The viewers' group grants are cached in the shared tier (B298b).
        items.group_rules().set_cache(cache.clone());

        // Late-bind the item-access seam into the tap services template, so
        // the `item-api` host functions can decide a request-scoped call as the
        // user the plugin is acting for.
        //
        // After `ItemService::new`, necessarily: the service is built *from*
        // this template. That is also why the template holds the handle behind
        // a shared cell and holds it weakly — the clone the service took a few
        // lines above sees this binding, and neither side keeps the other
        // alive.
        tap_services.set_item_service(&items);
        tap_services.set_search_service(&search);

        // And the gather service, for the `query` host interface, by the same
        // shared, weak cell.
        tap_services.set_gather_service(&gather);
        tap_services.set_group_service(&groups);
        tap_services.set_geo_service(&geo);
        // The category tag taps go through this process's dispatcher from
        // here on (`gather::term_taps`): the tag models hold no state.
        crate::gather::term_taps::connect(tap_dispatcher.clone(), tap_services.clone());

        // The document conversion service, for the `doc-convert` host interface.
        // Cron holds the strong reference, as the services hold it weakly.
        let doc_convert = Arc::new(services::doc_convert::DocConvertService::new(
            db.clone(),
            files.clone(),
        ));
        tap_services.set_doc_convert_service(&doc_convert);

        // Late-bind the item-access seam into the gather service (Story 3.4):
        // gather is constructed before ItemService, so it holds a OnceLock the
        // item service fills here. Every gather read path now runs the shared
        // check_access + field-access seam over its result page.
        gather.set_item_service(items.clone());

        // The ranked candidate provider plugins (`trovato_semantic`) are called
        // through the same dispatcher and services every tap is.
        gather.set_ranked_plugins(tap_dispatcher.clone(), tap_services.clone());

        // Late-bind the lightweight-record registry into gather (P11g / D-54), so
        // a gather naming a `record_type` resolves it to its table + field map.
        gather.set_record_types(record_types.clone());

        // Late-bind the content types (B207), so a gather reads each field
        // through the reader its kind calls for: the expression its index covers.
        gather.set_content_types(content_types.clone());
        // Which marked fields Gather reads from the copy column (B207).
        gather.refresh_served().await;

        // Create cron service with file service for proper cleanup
        let mut cron = CronService::with_file_service(redis.clone(), db.clone(), files.clone());

        // The item-access seam, so the Pagefind export is filtered as the
        // anonymous visitor who downloads it. The one `ItemService`, not a
        // second one: a second would carry its own field-access cache.
        cron.set_item_service(items.clone());
        cron.set_group_service(groups.clone());
        // And the gather service, so `query` from `tap_cron` and
        // `tap_queue_worker` runs on the same one request dispatch binds above.
        cron.set_gather_service(gather.clone());
        cron.set_doc_convert_service(doc_convert.clone());
        // Same allowlist runtime `tap_services` carries, so `tap_cron` and
        // `tap_queue_worker` dispatch honor the same per-plugin grants a
        // request-path call does.
        cron.set_http_allow(plugin_http_allow.clone());
        cron.set_mail_address_allow(plugin_mail_allow.clone());

        // Create batch service
        let batch = Arc::new(BatchService::new(redis.clone()));
        // The one executor of bulk actions, and the cron service that drains
        // the batch queue with it.
        let batch_executor = Arc::new(crate::batch::BatchExecutor::new(
            batch.clone(),
            items.clone(),
            permissions.clone(),
            db.clone(),
            Arc::new(crate::batch::BulkActionRegistry::kernel_actions()),
        ));
        cron.set_batch_executor(batch_executor.clone());
        // And the background exports of stored gathers, drained beside it.
        let gather_export = Arc::new(crate::batch::GatherExportExecutor::new(
            batch.clone(),
            gather.clone(),
            permissions.clone(),
            files.clone(),
            db.clone(),
        ));
        cron.set_gather_export_executor(gather_export.clone());

        // Create stage service
        let stage = Arc::new(
            StageService::new(db.clone(), cache.clone()).with_audit_trail(audit_trail.clone()),
        );

        // Create user service
        let users = Arc::new(services::user::UserService::new(
            db.clone(),
            tap_dispatcher.clone(),
            tap_services.clone(),
            cache_config.ttl_users,
            metrics.clone(),
            audit_trail.clone(),
            files.clone(),
        ));
        users.set_lockout(lockout.clone());

        // Late-bind the user service into gather (B166): gather is constructed
        // before UserService, so it holds a OnceLock this fills, same as the
        // item-access seam above.
        gather.set_user_service(users.clone());
        // And the file service (B337), so a row's File fields carry the URLs
        // their files are served at.
        gather.set_file_service(files.clone());

        // Only now is the install task handed both. This is the last of
        // gather's late bindings (item access, record types, users), and the
        // task runs on another worker the moment it is woken: handed gather any
        // earlier, a `query` from `tap_install` could run with a seam still
        // unset, its rows missing `author` or worse. The assertion keeps a
        // later binding from landing below this line unnoticed.
        if let Some(tx) = tap_install_items.take() {
            debug_assert!(
                gather.late_bindings_complete(),
                "gather handed to tap_install before every late binding"
            );
            let _ = tx.send((items.clone(), gather.clone()));
        }

        // Create role service (depends on permission service for cache invalidation)
        let roles = Arc::new(services::role::RoleService::new(
            db.clone(),
            permissions.clone(),
            audit_trail.clone(),
        ));

        // Create tile service
        let tiles = Arc::new(services::tile::TileService::new(
            db.clone(),
            audit_trail.clone(),
        ));
        let tile_placements =
            services::tile_placement::TilePlacementService::new(db.clone(), audit_trail.clone());
        let aliases = Arc::new(services::url_alias::UrlAliasService::new(
            db.clone(),
            audit_trail.clone(),
        ));
        let redirect_cache = Arc::new(services::redirect::RedirectCache::installed());
        let redirects = Arc::new(services::redirect::RedirectService::new(
            db.clone(),
            audit_trail.clone(),
            Some(redirect_cache.clone()),
        ));
        let not_found_log = crate::middleware::not_found_log::NotFoundLogState::new(
            crate::middleware::not_found_log::NotFoundLogSettings::load(&db).await,
        );
        let menu_links = Arc::new(services::menu_link::MenuLinkService::new(
            db.clone(),
            audit_trail.clone(),
        ));

        // The kernel-internal security audit stream. Always present: an audit
        // trail that is only sometimes written is not an audit trail.
        let security_audit = Arc::new(crate::audit::SecurityAudit::with_ip_storage(
            db.clone(),
            config.runtime.client_ip_storage,
        ));

        // The WebAuthn relying party, derived from SITE_URL so the RP ID and the
        // origin can never drift apart (a mismatch silently invalidates every
        // registered credential). A SITE_URL that cannot be a relying party — a
        // bare IP address is the common case, since webauthn-rs refuses an IP as
        // an effective domain and no browser allows WebAuthn on an IP origin
        // anyway — disables passkeys for this run rather than failing startup.
        let site_name = crate::models::SiteConfig::site_name(&db)
            .await
            .unwrap_or_else(|_| "Trovato".to_string());
        let webauthn_settings = services::webauthn::RelyingPartySettings::resolve(
            &config.site_url,
            config.webauthn_rp_id.as_deref(),
            &config.webauthn_related_origins,
        )?;
        let webauthn = match services::webauthn::build_webauthn_with(&webauthn_settings, &site_name)
        {
            Ok(w) => Some(Arc::new(w)),
            Err(e) => {
                tracing::warn!(
                    site_url = %config.site_url,
                    error = %e,
                    "SITE_URL cannot be a WebAuthn relying party; passkeys are disabled for \
                     this site. Browsers do not support WebAuthn on an IP address — use a \
                     hostname in SITE_URL to enable passkeys."
                );
                None
            }
        };

        // Credentials stored before `rp_id` existed carry the empty marker the
        // migration defaults to. Only the running config knows which RP ID they
        // were registered under (the host of SITE_URL, until this release), so
        // the first start after the upgrade records it. Idempotent: it touches
        // only unmarked rows. A failure (an unmigrated database under
        // `MIGRATE_ON_START=false`) is logged; the next start retries.
        if webauthn.is_some() {
            match crate::models::WebauthnCredential::backfill_rp_id(&db, &webauthn_settings.rp_id)
                .await
            {
                Ok(0) => {}
                Ok(n) => tracing::info!(
                    count = n,
                    rp_id = %webauthn_settings.rp_id,
                    "recorded the WebAuthn RP ID on passkeys registered before it was stored"
                ),
                Err(e) => tracing::warn!(error = %e, "could not backfill the passkey RP ID"),
            }
        }

        // The per-user session index. Its TTL matches the session's own
        // inactivity expiry so the registry and the sessions it describes
        // cannot disagree about what is still alive.
        let session_registry = Arc::new(services::session_registry::SessionRegistry::new(
            redis.clone(),
            crate::session::DEFAULT_SESSION_EXPIRY_HOURS * 3600,
        ));

        // Kernel-owned recovery flow storage and the two built-in paths.
        let recovery_flows = Arc::new(services::recovery_flow::RecoveryFlowStore::new(
            redis.clone(),
        ));
        let recovery_providers: Vec<Arc<dyn services::recovery_flow::RecoveryProvider>> = vec![
            Arc::new(services::recovery_builtins::EmailRecoveryProvider::new(
                db.clone(),
                email.clone(),
                site_name.clone(),
            )),
            Arc::new(services::recovery_builtins::RecoveryCodesProvider::new(
                db.clone(),
            )),
        ];

        // Initialize optional services based on enabled plugins
        let audit = if enabled_set.contains(crate::plugin::names::AUDIT_LOG) {
            Some(Arc::new(services::audit::AuditService::with_ip_storage(
                db.clone(),
                config.runtime.client_ip_storage,
            )))
        } else {
            None
        };

        // Always built: it is a handle on the pool, and its callers ask
        // whether `trovato_content_locking` is enabled when they use it, so a
        // plugin enabled after boot locks without a restart. The cron cleanup
        // below runs only for a plugin enabled at boot, whose table exists.
        let content_lock_enabled = enabled_set.contains(crate::plugin::names::CONTENT_LOCKING);
        let content_lock = Some(Arc::new(services::content_lock::ContentLockService::new(
            db.clone(),
        )));

        if enabled_set.contains(crate::plugin::names::IMAGE_STYLES) {
            services::image_style::set_serving(true);
        }
        let image_styles = if enabled_set.contains(crate::plugin::names::IMAGE_STYLES) {
            Some(Arc::new(services::image_style::ImageStyleService::new(
                db.clone(),
            )))
        } else {
            None
        };

        let oauth = if enabled_set.contains(crate::plugin::names::OAUTH2) {
            match config.jwt_secret.as_deref() {
                Some(secret) if secret.len() >= 32 => {
                    // Warn about low-entropy secrets
                    let unique_chars: std::collections::HashSet<u8> = secret.bytes().collect();
                    if unique_chars.len() < 8 {
                        tracing::warn!(
                            unique_chars = unique_chars.len(),
                            "JWT_SECRET has low character diversity; consider using a more random value"
                        );
                    }
                    Some(Arc::new(services::oauth::OAuthService::new(
                        db.clone(),
                        secret.as_bytes(),
                    )))
                }
                Some(secret) => {
                    tracing::error!(
                        len = secret.len(),
                        "JWT_SECRET is too short (must be >= 32 bytes); OAuth2 disabled"
                    );
                    None
                }
                None => {
                    tracing::info!(
                        "OAuth2 is off: set JWT_SECRET (32 bytes or more) to turn it on"
                    );
                    None
                }
            }
        } else {
            None
        };

        let tenant_domains = Arc::new(crate::middleware::TenantDirectory::default());
        if let Some(email) = &email {
            email.set_domains(tenant_domains.clone());
        }

        let comments = OnceLock::new();
        if enabled_set.contains(crate::plugin::names::COMMENTS) {
            let _ = comments.set(Arc::new(services::comment::CommentService::new(
                db.clone(),
                tap_services.clone(),
            )));
        }

        // Wire plugin services into cron
        cron.set_plugin_services(
            content_lock.clone().filter(|_| content_lock_enabled),
            audit.clone(),
        );
        cron.set_image_styles(image_styles.is_some());
        cron.set_email_service(email.clone());
        cron.set_message_service(message.clone());
        cron.set_archive_worker(services::data_export::ArchiveWorker {
            dispatcher: tap_dispatcher.clone(),
            tap_services: tap_services.clone(),
            pool: db.clone(),
            storage: files.storage().clone(),
            sessions: session_registry.clone(),
            mail: email.clone(),
            site_url: config.site_url.clone(),
            domains: tenant_domains.clone(),
            part_max: config.runtime.data_export_part_max_bytes,
            retention_hours: config.runtime.data_export_retention_hours,
            permissions: permissions.clone(),
        });
        // The per-plugin `mail` bucket has to apply from `tap_cron` and
        // `tap_queue_worker`, not only from a request.
        cron.set_rate_limiter(rate_limiter.clone());
        cron.set_tap_dispatcher(tap_dispatcher.clone());
        cron.set_ai_providers(ai_providers.clone());
        cron.set_ai_budgets(ai_budgets.clone());
        cron.set_search_service(search.clone());
        cron.set_pagefind_enabled(enabled_set.contains(crate::plugin::names::SEARCH));
        // The security-audit retention window and the Pagefind index destination
        // used to be read from the environment inside the tasks themselves.
        cron.apply_runtime_config(&config.runtime);
        let cron = Arc::new(cron);
        // Precise timers beside cron (B278): plugin timers reach their plugin
        // through cron's background dispatch, with the same services.
        crate::timer::set_env_overrides(config.runtime.timer_overrides);
        let timers = Arc::new(crate::timer::TimerService::new(
            db.clone(),
            Some(cron.clone()),
        ));

        // Spawn background cache reload tasks for collection caches.
        // These periodically reload all entries from the database so that
        // external changes (CLI config import, second server whose generation
        // bump this one missed) become visible within one reload interval. The
        // caches themselves never expire their entries (B332, B349).
        {
            let ct = content_types.clone();
            let interval = ct.reload_interval();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(interval);
                tick.tick().await; // skip immediate first tick
                loop {
                    tick.tick().await;
                    if let Err(e) = ct.reload_from_db().await {
                        warn!(error = %e, "failed to reload content types from database");
                    }
                }
            });
        }
        {
            // Group types (B298a): loaded now, so no request asks for them,
            // then reloaded with the content types, for a bump this server
            // missed.
            let rules = items.group_rules().clone();
            if let Err(e) = rules.reload().await {
                warn!(error = %e, "failed to load group types");
            }
            let interval = content_types.reload_interval();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(interval);
                tick.tick().await; // skip immediate first tick
                loop {
                    tick.tick().await;
                    if let Err(e) = rules.reload().await {
                        warn!(error = %e, "failed to reload group types from database");
                    }
                }
            });
        }
        {
            let gq = gather.clone();
            let interval = gq.reload_interval();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(interval);
                tick.tick().await; // skip immediate first tick
                loop {
                    tick.tick().await;
                    if let Err(e) = gq.reload_from_db().await {
                        warn!(error = %e, "failed to reload gather queries from database");
                    }
                }
            });
        }

        let state = Self {
            inner: Arc::new(AppStateInner {
                runtime,
                db,
                db_pool_max_connections: config.database_max_connections,
                probes: Arc::new(crate::routes::health::Probes::new(
                    config.health_token.clone(),
                )),
                plugin_path: config.plugin_path(),
                page_builder_components,
                plugin_static_dirs,
                enabled_plugins,
                audit_trail: audit_trail.clone(),
                redis,
                cache,
                config_storage,
                permissions,
                lockout,
                plugin_runtime,
                tap_registry,
                tap_dispatcher,
                tap_services,
                menu_registry,
                openapi,
                plugin_route_skips: parking_lot::RwLock::new(Arc::default()),
                live_route_builds: Arc::default(),
                plugin_permissions,
                plugin_admin_nav,
                assistant_scopes,
                plugin_tools,
                content_types,
                field_kinds,
                record_types,
                items,
                groups,
                categories,
                gather,
                feeds,
                search,
                sentiment,
                ai_providers,
                ai_budgets,
                ai_chat,
                ai_assistant,
                ai_profile,
                theme,
                forms,
                files,
                cron,
                timers,
                metrics,
                rate_limiter,
                batch,
                batch_executor,
                gather_export,
                stage,
                languages,
                languages_reload: tokio::sync::Mutex::new(()),
                users,
                roles,
                tiles,
                tile_placements,
                aliases,
                redirects,
                menu_links,
                security_audit,
                webauthn,
                webauthn_settings,
                secret_box,
                session_registry,
                recovery_flows,
                recovery_providers,
                mail_warned_at: std::sync::atomic::AtomicI64::new(0),
                site_problems: crate::site_problems::detect(
                    &config.site_url,
                    email.is_some(),
                    &config.smtp_from_email,
                ),
                email,
                message: message.clone(),
                smtp_summary: config.smtp_summary(),
                slots: config.slots.clone(),
                geo,
                audit,
                content_lock,
                image_styles,
                oauth,
                locale,
                redirect_cache,
                plugin_http_private_allow: Arc::new(config.plugin_http_private_allow.clone()),
                front_page: crate::routes::front::FrontPageConfig::default(),
                not_found_log,
                comments,
                tenant_domains: tenant_domains.clone(),
            }),
        };

        // A menu link to a path is seen by whoever may follow it, which the
        // routes and gathers decide. Weak, as below.
        {
            let weak = Arc::downgrade(&state.inner);
            state.items().set_path_gate(Arc::new(move |user, path| {
                weak.upgrade().is_some_and(|inner| {
                    crate::menu::navigation::viewer_may_follow(&AppState { inner }, user, path)
                })
            }));
        }

        // A plugin's vote (`host::vote`) is decided by what decides the REST
        // routes' votes. Weak, as below: the state holds these services.
        {
            let weak = Arc::downgrade(&state.inner);
            state.tap_services().set_vote_state(Arc::new(move || {
                weak.upgrade().map(|inner| AppState { inner })
            }));
        }

        // A `category_term` gather lists an owned vocabulary to exactly the
        // viewers the category API shows it to, which may take the owner
        // plugin's answer. Weak, so the gather service does not keep the
        // state it belongs to alive.
        {
            let weak = Arc::downgrade(&state.inner);
            state
                .gather()
                .set_vocabulary_view(Arc::new(move |user, category| {
                    let weak = weak.clone();
                    Box::pin(async move {
                        match weak.upgrade() {
                            Some(inner) => {
                                crate::content::owned_vocabulary::may_view(
                                    &AppState { inner },
                                    &user,
                                    &category,
                                )
                                .await
                            }
                            None => false,
                        }
                    })
                }));
        }

        // The host-mode directory (`middleware::tenant::TenantDirectory`):
        // loaded only when host resolution is configured, so a `Default` or
        // `Header` install pays no startup query for a feature it does not use.
        if matches!(
            state.runtime().tenant_resolution,
            crate::middleware::TenantResolution::Host
        ) {
            tenant_domains.set_env_share(state.runtime().site_cache_share);
            if let Err(e) = tenant_domains.reload_from_db(state.db()).await {
                warn!(
                    error = %e,
                    "failed to load tenant domains; host-mode resolution will 404 every host \
                     until the next reload"
                );
            }
            // A bump reloads at once; this bounds how long a missed one lasts.
            tenant_domains
                .clone()
                .spawn_refresh(state.db().clone(), TENANT_DOMAIN_REFRESH);
            // The limit event counts go to Redis once a minute, off the
            // request path (BG66c); the task ends with the state.
            let alive = Arc::downgrade(&state.inner);
            crate::services::limit_events::spawn_flush(state.redis().clone(), move || {
                alive.strong_count() > 0
            });
            // Which catalogue plugins each site runs (hosted tenancy part 10).
            // Without it a site would run every plugin, the ones it disabled
            // included, so a failed read stops the start.
            crate::plugin::site_plugins::reload(state.db())
                .await
                .context("failed to load per site plugin enabling")?;
            // A bump reloads at once; this bounds how long a missed one
            // lasts, and ends with the state.
            let weak = Arc::downgrade(&state.inner);
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(TENANT_DOMAIN_REFRESH);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                interval.tick().await;
                loop {
                    interval.tick().await;
                    let Some(inner) = weak.upgrade() else {
                        break;
                    };
                    let db = inner.db.clone();
                    drop(inner);
                    if let Err(e) = crate::plugin::site_plugins::reload(&db).await {
                        warn!(error = %e, "periodic reload of per site plugin enabling failed");
                    }
                }
            });
        }

        // The themes in use (`theme::registry`), read once here.
        crate::theme::registry::load_active(state.db(), state.theme()).await;

        // The stored text formats, which every render reads synchronously.
        if let Err(e) = crate::content::text_format::reload(state.db()).await {
            warn!(error = %e, "failed to load text formats; using the built-in definitions");
        }

        // The vote kinds (`votes::kinds`), which the vote routes and the gather
        // registry read synchronously.
        if let Err(e) = crate::votes::kinds::reload(state.db()).await {
            warn!(error = %e, "failed to load vote kinds; no kind accepts votes");
        }

        // The stored lens configurations (`display::store`), which every item
        // page reads synchronously. A failure leaves every type on its
        // generated default.
        if let Err(e) = crate::display::store::reload(state.db()).await {
            warn!(error = %e, "failed to load lens configurations; every type draws its default");
        }

        // The image styles and sets (`services::image_style`), which every
        // derivative address and image look reads synchronously.
        if state.inner.image_styles.is_some()
            && let Err(e) = crate::services::image_style::reload(state.db()).await
        {
            warn!(error = %e, "failed to load image styles; only synthesised widths resolve");
        }

        // Cache generations (`cache::generation`): writes from here bump, and
        // a bump from any server clears that cache here. A single server runs
        // this too; it then only ever sees its own bumps.
        crate::cache::generation::init(state.redis());
        let writer = state.clone();
        crate::cache::generation::set_local_clear(move |kind| {
            let state = writer.clone();
            async move { state.clear_local_cache(kind).await }
        });
        let watched = state.clone();
        crate::cache::generation::spawn_watcher_scoped_from(
            state.redis().clone(),
            generations_baseline,
            move |invalidation| {
                let state = watched.clone();
                async move { state.clear_local_invalidation(invalidation).await }
            },
        );

        if let Some(claimed) = first_enables {
            let starting = state.clone();
            tokio::spawn(async move {
                let Ok(claimed) = claimed.await else {
                    return;
                };
                for plugin in claimed {
                    crate::plugin::lifecycle::enable_at_start(&starting, &plugin).await;
                }
            });
        }

        Ok(state)
    }

    /// Clear every in-process cache of this server, without bumping: what a
    /// bump of every kind does here. The performance tests' "cold" start.
    pub async fn clear_local_caches(&self) {
        for kind in crate::cache::generation::CacheKind::ALL {
            self.clear_local_cache(kind).await;
        }
    }

    /// Clear what `invalidation` names: one site's entries where that kind's
    /// cache can tell them apart, else the whole kind.
    async fn clear_local_invalidation(
        &self,
        invalidation: crate::cache::generation::Invalidation,
    ) -> bool {
        use crate::cache::generation::{CacheKind, Invalidation};
        match invalidation {
            Invalidation::Tenant(CacheKind::Items, tenant) => {
                self.items().clear_local_tenant(tenant);
                // It read a whole cache, and a poll may name many sites: let others run.
                tokio::task::yield_now().await;
                true
            }
            Invalidation::Tenant(CacheKind::Permissions, tenant) => {
                self.permissions().clear_local_tenant(tenant);
                tokio::task::yield_now().await;
                true
            }
            Invalidation::Tenant(CacheKind::Categories, tenant) => {
                self.categories().clear_local_tenant(tenant);
                tokio::task::yield_now().await;
                true
            }
            Invalidation::Tenant(CacheKind::ContentTypes, tenant) => {
                let reloaded = self.content_types().reload_site(tenant).await;
                if let Err(e) = &reloaded {
                    warn!(error = %e, "failed to reload a site's content types after a bump");
                }
                self.reconcile_field_indexes();
                reloaded.is_ok()
            }
            Invalidation::Tenant(CacheKind::Gather, tenant) => {
                let reloaded = self.gather().reload_site(tenant).await;
                if let Err(e) = &reloaded {
                    warn!(error = %e, "failed to reload a site's gathers after a bump");
                }
                self.reconcile_field_indexes();
                reloaded.is_ok()
            }
            Invalidation::Tenant(CacheKind::Lenses, tenant) => {
                let reloaded = crate::display::store::reload_site(self.db(), tenant).await;
                if let Err(e) = &reloaded {
                    warn!(error = %e, "failed to reload a site's lenses after a bump");
                }
                reloaded.is_ok()
            }
            other => self.clear_local_cache(other.kind()).await,
        }
    }

    /// Clear this server's cache of `kind`, without bumping: what a bump from
    /// any server, this one included, does here. `false` when a reload from
    /// Postgres failed and the old entries are still in use: the watcher then
    /// tries again on its next poll.
    async fn clear_local_cache(&self, kind: crate::cache::generation::CacheKind) -> bool {
        use crate::cache::generation::CacheKind;
        match kind {
            CacheKind::Permissions => self.permissions().clear_local(),
            CacheKind::Users => self.users().clear_local(),
            CacheKind::Items => self.items().clear_local(),
            CacheKind::FieldAccess => self.items().flush_field_access_cache(),
            CacheKind::ContentTypes => {
                let reloaded = self.content_types().reload_from_db().await;
                if let Err(e) = &reloaded {
                    warn!(error = %e, "failed to reload content types after a bump");
                }
                // A field marked or unmarked elsewhere (another server, a config
                // import): bring its index in line (B207).
                self.reconcile_field_indexes();
                return reloaded.is_ok();
            }
            CacheKind::Categories => self.categories().clear_local(),
            CacheKind::Gather => {
                let reloaded = self.gather().refresh_local().await;
                if let Err(e) = &reloaded {
                    warn!(error = %e, "failed to reload gather queries after a bump");
                }
                self.reconcile_field_indexes();
                return reloaded.is_ok();
            }
            CacheKind::Redirects => self.inner.redirect_cache.clear(),
            CacheKind::Locale => {
                if let Some(locale) = self.locale()
                    && let Err(e) = locale.reload().await
                {
                    warn!(error = %e, "failed to reload locale strings after a bump");
                    return false;
                }
            }
            CacheKind::Menus => {
                crate::menu::clear_local_config_menus();
                self.gather().clear_outbound_alias_cache();
            }
            CacheKind::Languages => {
                if let Err(e) = self.reload_languages().await {
                    warn!(error = %e, "failed to reload languages after a bump");
                    return false;
                }
            }
            CacheKind::SiteConfig => {
                services::ai_switch::invalidate();
                services::ai_profile::invalidate();
                services::mail_worker::forget_senders();
                self.clear_site_config_caches();
                if let Err(e) = self.not_found_log().reload_settings(self.db()).await {
                    warn!(error = %e, "failed to reload the 404 log settings after a bump");
                    return false;
                }
            }
            CacheKind::Themes => {
                // A failed read keeps the map in use; retried next poll.
                if !crate::theme::registry::load_active(self.db(), self.theme()).await {
                    return false;
                }
            }
            CacheKind::TextFormats => {
                if let Err(e) = crate::content::text_format::reload(self.db()).await {
                    warn!(error = %e, "failed to reload text formats after a bump");
                    return false;
                }
            }
            CacheKind::Lenses => {
                if let Err(e) = crate::display::store::reload(self.db()).await {
                    warn!(error = %e, "failed to reload lens configurations after a bump");
                    return false;
                }
            }
            CacheKind::ImageStyles => {
                if self.inner.image_styles.is_some()
                    && let Err(e) = crate::services::image_style::reload(self.db()).await
                {
                    warn!(error = %e, "failed to reload image styles after a bump");
                    return false;
                }
            }
            CacheKind::VoteKinds => {
                if let Err(e) = crate::votes::kinds::reload(self.db()).await {
                    warn!(error = %e, "failed to reload vote kinds after a bump");
                    return false;
                }
            }
            CacheKind::TenantDomains => {
                // As at startup: only host resolution reads the directory, so
                // no other mode pays a query for a bump.
                if matches!(
                    self.runtime().tenant_resolution,
                    crate::middleware::TenantResolution::Host
                ) && let Err(e) = self.inner.tenant_domains.reload_from_db(self.db()).await
                {
                    warn!(error = %e, "failed to reload tenant domains after a bump");
                    return false;
                }
            }
            CacheKind::SitePlugins => {
                // A plugin's migrations, run elsewhere, may have made functions.
                if let Err(e) = crate::host::sql_functions::learn(self.db()).await {
                    warn!(error = %e, "failed to read the database's functions after a bump");
                    return false;
                }
                // As at startup: only a site's own host reads it, which only
                // host resolution has.
                if matches!(
                    self.runtime().tenant_resolution,
                    crate::middleware::TenantResolution::Host
                ) && let Err(e) = crate::plugin::site_plugins::reload(self.db()).await
                {
                    warn!(error = %e, "failed to reload per site plugin enabling after a bump");
                    return false;
                }
                // The words of a menu are the content translation plugin's. After the
                // reload: menus that began to load with the old plugins are not kept.
                crate::menu::clear_local_config_menus();
                // The cached `tap_field_access` answers came from the plugins
                // a site ran then. Their keys carry the snapshot's epoch, so
                // none is read again; this frees them.
                self.items().flush_field_access_cache();
            }
            CacheKind::GroupTypes => {
                let rules = self.inner.items.group_rules();
                if let Err(e) = rules.reload().await {
                    warn!(error = %e, "failed to reload group types after a bump");
                    // Emptied rather than kept: nothing stale is served, so
                    // this clear took effect.
                    rules.clear();
                }
            }
        }
        true
    }

    /// The configuration request handling reads.
    ///
    /// One accessor rather than one per value: these travel together as
    /// configuration, and grouping them keeps the reason they exist legible —
    /// each was an environment read at the point of use before.
    pub fn runtime(&self) -> &crate::config::RuntimeConfig {
        &self.inner.runtime
    }

    /// Get the database pool.
    pub fn db(&self) -> &PgPool {
        &self.inner.db
    }

    /// The health probes' readiness and draining state.
    pub fn probes(&self) -> &Arc<crate::routes::health::Probes> {
        &self.inner.probes
    }

    /// Get the configured maximum database pool connections.
    pub fn db_pool_max_connections(&self) -> u32 {
        self.inner.db_pool_max_connections
    }

    /// Get the plugin search path.
    pub fn plugin_path(&self) -> &crate::plugin::PluginPath {
        &self.inner.plugin_path
    }

    /// The page builder component registry: the standard components and
    /// those of the plugins enabled at startup.
    pub fn page_builder_components(
        &self,
    ) -> &Arc<crate::content::page_builder_components::ComponentRegistry> {
        &self.inner.page_builder_components
    }

    /// The `static/` directory of plugin `name`, if it was enabled at startup
    /// and has one.
    pub fn plugin_static_dir(&self, name: &str) -> Option<&PathBuf> {
        self.inner.plugin_static_dirs.get(name)
    }

    /// Check if a plugin is enabled at runtime, in the current scope: enabled
    /// network wide and, on a site's own host or the network host, run by
    /// that host (`plugin::site_plugins`, hosted tenancy part 10). A plugin a
    /// host does not run is disabled there exactly as one disabled network
    /// wide is.
    pub fn is_plugin_enabled(&self, plugin: &str) -> bool {
        self.inner.enabled_plugins.read().contains(plugin)
            && crate::plugin::site_plugins::active_here(plugin)
    }

    /// Get a snapshot of the enabled plugin names, in the current scope (see
    /// [`Self::is_plugin_enabled`]): on a site's own host and on the network
    /// host, only the plugins that host runs.
    pub fn enabled_plugins(&self) -> std::collections::HashSet<String> {
        let mut enabled = self.inner.enabled_plugins.read().clone();
        if let Some(here) = crate::plugin::site_plugins::here() {
            enabled.retain(|plugin| here.runs(plugin));
        }
        enabled
    }

    /// The plugins enabled network wide, whatever the current scope: the
    /// catalogue a site is offered from.
    pub fn network_enabled_plugins(&self) -> std::collections::HashSet<String> {
        self.inner.enabled_plugins.read().clone()
    }

    /// Whether `plugin` is enabled and yet does not run on this server: it was
    /// refused or could not be loaded when the server started.
    pub fn plugin_did_not_load(&self, plugin: &str) -> bool {
        self.why_not_loaded(plugin).is_some()
    }

    /// Why `plugin`, enabled when this server started, does not run on it. It
    /// may name a server path: for administrators only.
    pub fn why_not_loaded(&self, plugin: &str) -> Option<&str> {
        self.inner.plugin_runtime.why_not_loaded(plugin)
    }

    /// Whether `plugin` is enabled network wide, whatever the current scope:
    /// [`Self::network_enabled_plugins`] for one name, copying nothing.
    pub fn is_network_enabled(&self, plugin: &str) -> bool {
        self.inner.enabled_plugins.read().contains(plugin)
    }

    /// Update the in-memory enabled state for a plugin.
    ///
    /// Nothing in a running server calls this: the admin page and the CLI
    /// change only the stored status, which each server reads when it starts.
    /// Tests use it to flip a plugin without a restart.
    ///
    /// When enabling `"comments"`, this also late-initializes the
    /// `CommentService` if it wasn't created at startup.
    pub fn set_plugin_enabled(&self, plugin: &str, enabled: bool) {
        self.inner.plugin_tools.set_plugin_live(plugin, enabled);
        let mut set = self.inner.enabled_plugins.write();
        if enabled {
            set.insert(plugin.to_string());
            // Late-init plugin services that weren't created at startup.
            if plugin == crate::plugin::names::COMMENTS {
                self.init_comments_service();
            }
        } else {
            set.remove(plugin);
        }
    }

    /// Get the Redis client.
    pub fn redis(&self) -> &RedisClient {
        &self.inner.redis
    }

    /// Get the permission service.
    pub fn permissions(&self) -> &PermissionService {
        &self.inner.permissions
    }

    /// Get the lockout service.
    pub fn lockout(&self) -> &LockoutService {
        &self.inner.lockout
    }

    /// Get the plugin runtime.
    pub fn plugin_runtime(&self) -> &Arc<PluginRuntime> {
        &self.inner.plugin_runtime
    }

    /// Get the tap registry.
    pub fn tap_registry(&self) -> &Arc<TapRegistry> {
        &self.inner.tap_registry
    }

    /// Get the tap dispatcher.
    pub fn tap_dispatcher(&self) -> &Arc<TapDispatcher> {
        &self.inner.tap_dispatcher
    }

    /// Shared services template for tap dispatch.
    pub fn tap_services(&self) -> &RequestServices {
        &self.inner.tap_services
    }

    /// Get the menu registry.
    pub fn menu_registry(&self) -> &Arc<MenuRegistry> {
        &self.inner.menu_registry
    }

    /// The serialized `/api/openapi.json` document.
    pub fn openapi(&self) -> Arc<str> {
        Arc::clone(&self.inner.openapi.read())
    }

    /// How many times each live router was built: every router at once, and
    /// each site's own (`routes::live`, BG66a).
    pub fn live_route_builds(&self) -> &Arc<crate::routes::live::RouteBuildCounts> {
        &self.inner.live_route_builds
    }

    /// The plugin routes the live routes skipped at their last build.
    pub fn plugin_route_skips(&self) -> Arc<crate::routes::live::PluginRouteSkips> {
        Arc::clone(&self.inner.plugin_route_skips.read())
    }

    /// Record the plugin routes the live routes skipped, when they are built
    /// (`routes::live`), and serialize `/api/openapi.json` again without the
    /// network wide ones when those changed.
    pub fn set_plugin_route_skips(&self, skips: crate::routes::live::PluginRouteSkips) {
        let changed = self.inner.plugin_route_skips.read().shared != skips.shared;
        if changed {
            let menus: Vec<_> = self.inner.menu_registry.all().cloned().collect();
            let document: Arc<str> =
                crate::routes::route_metadata::RouteRegistry::openapi_document(
                    &menus,
                    &skips.shared,
                )
                .to_string()
                .into();
            *self.inner.openapi.write() = document;
        }
        *self.inner.plugin_route_skips.write() = Arc::new(skips);
    }

    /// The tools plugins declared, live while their plugin is enabled.
    pub fn plugin_tools(&self) -> &Arc<crate::tools::PluginTools> {
        &self.inner.plugin_tools
    }

    /// Get the assistant scope registry.
    pub fn assistant_scopes(&self) -> &Arc<AssistantRegistry> {
        &self.inner.assistant_scopes
    }

    /// The permissions plugins declared through `tap_perm`.
    ///
    /// Read by the permission grid so a plugin's permissions can be granted
    /// there. `config import` reads the same set from the database instead,
    /// because it runs in its own process.
    pub fn plugin_permissions(
        &self,
    ) -> &Arc<crate::plugin::permission_registry::PluginPermissionRegistry> {
        &self.inner.plugin_permissions
    }

    /// The admin pages plugins declared through `tap_admin_nav`.
    ///
    /// Read by [`crate::routes::admin_nav::sidebar`],
    /// [`crate::routes::admin_nav::dashboard`] and the other readers of the
    /// admin registry, merged with the kernel's own
    /// [`crate::routes::admin_nav::LINKS`] under the same permission and
    /// plugin-enablement filter.
    pub fn plugin_admin_nav(&self) -> &Arc<crate::plugin::admin_nav_registry::AdminNavRegistry> {
        &self.inner.plugin_admin_nav
    }

    /// Get the content type registry.
    pub fn content_types(&self) -> &Arc<ContentTypeRegistry> {
        &self.inner.content_types
    }

    /// The field kinds the loaded plugins declare.
    pub fn field_kinds(&self) -> &crate::content::field_kinds::FieldKinds {
        &self.inner.field_kinds
    }

    /// Bring the item field indexes in line with what is marked, in the
    /// background (B207): queue and build an index for each newly marked
    /// field, drop the index of each unmarked or deleted one.
    pub fn reconcile_field_indexes(&self) {
        crate::gather::field_index::spawn_reconcile(
            self.db().clone(),
            self.content_types().clone(),
            self.gather().clone(),
        );
    }

    /// Get the lightweight-record type registry (P11g / D-53, D-54).
    pub fn record_types(&self) -> &Arc<RecordTypeRegistry> {
        &self.inner.record_types
    }

    /// Get the item service.
    pub fn items(&self) -> &Arc<ItemService> {
        &self.inner.items
    }

    /// Get the group service (B298a).
    pub fn groups(&self) -> &Arc<crate::group::GroupService> {
        &self.inner.groups
    }

    /// Get the category service.
    pub fn categories(&self) -> &Arc<CategoryService> {
        &self.inner.categories
    }

    /// The feeds the current request's host serves: the autodiscovery links
    /// for the site's head and the plan a page with an argument advertises
    /// from. Always the set the live feed routes were built from, so a page
    /// never advertises another site's feed or misses a new one. A read lock
    /// and a reference count.
    pub fn feeds(&self) -> Arc<crate::routes::live::FeedAdverts> {
        self.inner
            .feeds
            .read()
            .for_tenant(crate::tenant_scope::tenant())
    }

    /// The feeds advertised per audience, every one: what a rebuild of some
    /// sites' routers keeps of the others' (`routes::live`).
    pub(crate) fn feed_audiences(&self) -> Arc<crate::routes::live::FeedAudiences> {
        Arc::clone(&self.inner.feeds.read())
    }

    /// Replace the feeds advertised per audience, when the live routes are
    /// rebuilt (`routes::live`).
    pub fn set_feeds(&self, feeds: crate::routes::live::FeedAudiences) {
        let old = std::mem::replace(&mut *self.inner.feeds.write(), Arc::new(feeds));
        drop(old);
    }

    /// Get the gather service.
    pub fn gather(&self) -> &Arc<GatherService> {
        &self.inner.gather
    }

    /// Get the theme engine.
    pub fn theme(&self) -> &Arc<ThemeEngine> {
        &self.inner.theme
    }

    /// Get the form service.
    pub fn forms(&self) -> &Arc<FormService> {
        &self.inner.forms
    }

    /// Get the cache layer.
    pub fn cache(&self) -> &CacheLayer {
        &self.inner.cache
    }

    /// Get the config storage.
    ///
    /// The storage config export and import use, for tests that drive them
    /// against the running site's database.
    pub fn config_storage(&self) -> &Arc<dyn ConfigStorage> {
        &self.inner.config_storage
    }

    /// Get the search service.
    pub fn search(&self) -> &Arc<SearchService> {
        &self.inner.search
    }

    /// Get the follow-up sentiment queue.
    pub fn sentiment(&self) -> &Arc<SentimentQueue> {
        &self.inner.sentiment
    }

    /// Get the AI provider service.
    pub fn ai_providers(&self) -> &Arc<services::ai_provider::AiProviderService> {
        &self.inner.ai_providers
    }

    /// Get the AI token budget service.
    pub fn ai_budgets(&self) -> &Arc<services::ai_token_budget::AiTokenBudgetService> {
        &self.inner.ai_budgets
    }

    /// Get the AI chat service.
    pub fn ai_chat(&self) -> &Arc<services::ai_chat::ChatService> {
        &self.inner.ai_chat
    }

    /// Get the AI Assistant configuration service.
    pub fn ai_assistant(&self) -> &Arc<services::ai_assistant::AssistantService> {
        &self.inner.ai_assistant
    }

    /// Get the AI profile service.
    pub fn ai_profile(&self) -> &Arc<services::ai_profile::AiProfileService> {
        &self.inner.ai_profile
    }

    /// Get the file service.
    pub fn files(&self) -> &Arc<FileService> {
        &self.inner.files
    }

    /// Get the cron service.
    pub fn cron(&self) -> &Arc<CronService> {
        &self.inner.cron
    }

    /// Get the timer service (B278).
    pub fn timers(&self) -> &Arc<crate::timer::TimerService> {
        &self.inner.timers
    }

    /// Get the metrics registry.
    pub fn metrics(&self) -> &Arc<Metrics> {
        &self.inner.metrics
    }

    /// Get the rate limiter.
    pub fn rate_limiter(&self) -> &Arc<RateLimiter> {
        &self.inner.rate_limiter
    }

    /// Get the batch service.
    pub fn batch(&self) -> &Arc<BatchService> {
        &self.inner.batch
    }

    /// The executor of bulk actions, and through it their registry.
    pub fn batch_executor(&self) -> &Arc<crate::batch::BatchExecutor> {
        &self.inner.batch_executor
    }

    /// The executor of background gather exports.
    pub fn gather_export(&self) -> &Arc<crate::batch::GatherExportExecutor> {
        &self.inner.gather_export
    }

    /// Get the stage service.
    pub fn stage(&self) -> &Arc<StageService> {
        &self.inner.stage
    }

    /// The site's languages as this server last read them.
    pub fn languages(&self) -> Arc<LanguageSet> {
        self.inner.languages.read().clone()
    }

    /// The known language codes, in weight order.
    pub fn known_languages(&self) -> Arc<[String]> {
        self.languages().known()
    }

    /// The default language's code.
    pub fn default_language(&self) -> String {
        self.languages().default_language().to_string()
    }

    /// Read the languages again from the database and serve them from the
    /// next request: what a change on the languages page, here or on another
    /// server, does (`CacheKind::Languages`).
    pub async fn reload_languages(&self) -> Result<()> {
        let _reload = self.inner.languages_reload.lock().await;
        let set = LanguageSet::load(self.db())
            .await
            .context("failed to reload languages")?;
        // The default may have changed: it is the translations' fallback.
        if let Some(locale) = self.locale() {
            locale.set_default_language(set.default_language());
            locale.ensure_loaded(set.default_language()).await;
        }
        *self.inner.languages.write() = Arc::new(set);
        Ok(())
    }

    /// Get the user service.
    pub fn users(&self) -> &Arc<services::user::UserService> {
        &self.inner.users
    }

    /// Get the role service.
    pub fn roles(&self) -> &Arc<services::role::RoleService> {
        &self.inner.roles
    }

    /// Get the tile service.
    pub fn tiles(&self) -> &Arc<services::tile::TileService> {
        &self.inner.tiles
    }

    /// Get the service that places tile items.
    pub fn tile_placements(&self) -> &services::tile_placement::TilePlacementService {
        &self.inner.tile_placements
    }

    /// Get the URL alias write service.
    pub fn aliases(&self) -> &Arc<services::url_alias::UrlAliasService> {
        &self.inner.aliases
    }

    /// Get the redirect write service.
    pub fn redirects(&self) -> &Arc<services::redirect::RedirectService> {
        &self.inner.redirects
    }

    /// Get the menu link write service.
    pub fn menu_links(&self) -> &Arc<services::menu_link::MenuLinkService> {
        &self.inner.menu_links
    }

    /// Get the email service (if SMTP is configured).
    pub fn email(&self) -> Option<&Arc<services::email::EmailService>> {
        self.inner.email.as_ref()
    }

    /// The text message queue (B318).
    pub fn message(&self) -> &Arc<services::message::MessageService> {
        &self.inner.message
    }

    /// What is wrong with the startup settings.
    pub fn site_problems(&self) -> &crate::site_problems::SiteProblems {
        &self.inner.site_problems
    }

    /// The problems to show the request being handled: none unless it reached
    /// the site at a public address.
    pub fn visible_site_problems(&self) -> Option<&crate::site_problems::SiteProblems> {
        (self.inner.site_problems.any() && crate::site_problems::request_public_host().is_some())
            .then_some(&self.inner.site_problems)
    }

    /// Whether account mail must not be sent on the request being handled: it
    /// reached the site at a public address and the settings cannot send mail
    /// whose links open. Logs one warning when so.
    pub fn account_mail_unavailable(&self) -> bool {
        let Some(problems) = self.visible_site_problems() else {
            return false;
        };
        // An anonymous visitor can trigger this on every attempt, so the
        // warning is given at most once a minute.
        let now = chrono::Utc::now().timestamp();
        let last = self.inner.mail_warned_at.load(Ordering::Relaxed);
        if now - last >= 60
            && self
                .inner
                .mail_warned_at
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            tracing::warn!(
                site_url = %problems.site_url,
                site_address_unusable = problems.site_address,
                no_mail_transport = problems.no_mail,
                "account mail not sent: SITE_URL is unset or loopback, or no mail transport is configured"
            );
        }
        true
    }

    /// The email service for account mail (verification, reset, new account
    /// notice): none when [`Self::account_mail_unavailable`].
    pub fn account_mail(&self) -> Option<&Arc<services::email::EmailService>> {
        if self.account_mail_unavailable() {
            return None;
        }
        self.email()
    }

    /// The operator's provider choice for every slot.
    pub fn slots(&self) -> &crate::slots::SlotChoices {
        &self.inner.slots
    }

    /// The geocoding service (`geo.geocode` slot).
    pub fn geo(&self) -> &Arc<services::geo::GeoService> {
        &self.inner.geo
    }

    /// The SMTP configuration the email service was built from, without the
    /// username or password values.
    pub fn smtp_summary(&self) -> &crate::config::SmtpSummary {
        &self.inner.smtp_summary
    }

    /// The kernel-internal append-only security audit stream (Epic 4).
    ///
    /// Always available. This is where authentication, credential, session, and
    /// recovery events go — not [`AppState::audit`], which is the optional
    /// `trovato_audit_log` plugin's content-CRUD log.
    pub fn security_audit(&self) -> &Arc<crate::audit::SecurityAudit> {
        &self.inner.security_audit
    }

    /// The WebAuthn relying party (FR-7a / D-34), or `None` when `SITE_URL`
    /// cannot be a relying party (a bare IP address) and passkeys are disabled
    /// for this run.
    pub fn webauthn(&self) -> Option<&Arc<webauthn_rs::Webauthn>> {
        self.inner.webauthn.as_ref()
    }

    /// The resolved relying party settings: the active RP ID and related
    /// origins. Passkeys stored under another RP ID do not work here.
    pub fn webauthn_settings(&self) -> &services::webauthn::RelyingPartySettings {
        &self.inner.webauthn_settings
    }

    /// What counts as a second factor on the current request's site (B353):
    /// the relying party id its passkeys work under, if they work at any of
    /// its addresses, and what opens an authenticator app's secret. Never the
    /// request's `Host`, which the visitor picks: somebody with a stolen
    /// password would pick the one where the owner's passkey does not count.
    pub fn factors_here(&self) -> services::second_factor::Here<'_> {
        services::second_factor::Here {
            tenant: crate::tenant_scope::write_tenant(),
            rp_id: self
                .passkey_address()
                .map(|_| self.webauthn_settings().rp_id.as_str()),
            secret_box: self.secret_box().map(AsRef::as_ref),
        }
    }

    /// The address of the current request's site at which a browser can use a
    /// passkey ([`services::webauthn::passkey_address`]). `None` when there is
    /// none, as on a hosted site none of whose hosts is a related origin. A
    /// single site and the network are at `SITE_URL`'s host and the domains
    /// they were given: an allowed origin may also be one they left, or
    /// another application's.
    pub fn passkey_address(&self) -> Option<String> {
        let here =
            crate::tenant_scope::tenant().unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID);
        let site_url = url::Url::parse(&self.inner.runtime.site_url).ok();
        let site_host = site_url.as_ref().and_then(url::Url::host_str);
        services::webauthn::passkey_address(self.webauthn()?, &self.base_url(), |host| {
            let routed = self.inner.tenant_domains.lookup(host).map(|site| site.id);
            services::webauthn::is_host_of(here, routed, Some(host) == site_host)
        })
    }

    /// Encryption at rest for small secrets (B350), or `None` when
    /// `ENCRYPTION_KEY` is unset and every feature that needs it is disabled.
    pub fn secret_box(&self) -> Option<&Arc<crate::secret_box::SecretBox>> {
        self.inner.secret_box.as_ref()
    }

    /// The per-user session index (FR-7b / D-36).
    pub fn session_registry(&self) -> &Arc<services::session_registry::SessionRegistry> {
        &self.inner.session_registry
    }

    /// Kernel-owned account-recovery flow storage (FR-7c).
    pub fn recovery_flows(&self) -> &Arc<services::recovery_flow::RecoveryFlowStore> {
        &self.inner.recovery_flows
    }

    /// The built-in recovery providers (FR-7c AC-2).
    pub fn recovery_providers(&self) -> &[Arc<dyn services::recovery_flow::RecoveryProvider>] {
        &self.inner.recovery_providers
    }

    /// The audit helper every write service records through.
    pub fn audit_trail(&self) -> &services::audit::AuditTrail {
        &self.inner.audit_trail
    }

    /// Get the audit service (if audit_log plugin is enabled).
    pub fn audit(&self) -> Option<&Arc<services::audit::AuditService>> {
        self.inner.audit.as_ref()
    }

    /// The content lock service. Always present; a caller asks whether
    /// `trovato_content_locking` is enabled before using it, as the routes
    /// gated on the plugin and the item edit form do.
    pub fn content_lock(&self) -> Option<&Arc<services::content_lock::ContentLockService>> {
        self.inner.content_lock.as_ref()
    }

    /// Get the image style service (if image_styles plugin is enabled).
    ///
    /// `None` on a site that does not run `trovato_image_styles` (hosted
    /// tenancy part 10).
    pub fn image_styles(&self) -> Option<&Arc<services::image_style::ImageStyleService>> {
        self.inner.image_styles.as_ref().filter(|_| {
            crate::plugin::site_plugins::active_here(crate::plugin::names::IMAGE_STYLES)
        })
    }

    /// Get the OAuth2 service (if oauth2 plugin is enabled). `None` on a site
    /// that does not run `trovato_oauth2` (hosted tenancy part 10), so a token
    /// it issued elsewhere authenticates nothing there.
    pub fn oauth(&self) -> Option<&Arc<services::oauth::OAuthService>> {
        self.inner
            .oauth
            .as_ref()
            .filter(|_| crate::plugin::site_plugins::active_here(crate::plugin::names::OAUTH2))
    }

    /// Get the locale service (if locale plugin is enabled). `None` on a site
    /// that does not run `trovato_locale` (hosted tenancy part 10).
    pub fn locale(&self) -> Option<&Arc<services::locale::LocaleService>> {
        self.inner
            .locale
            .as_ref()
            .filter(|_| crate::plugin::site_plugins::active_here(crate::plugin::names::LOCALE))
    }

    /// The redirect cache, while the redirects plugin is enabled.
    pub fn redirect_cache(&self) -> Option<&Arc<services::redirect::RedirectCache>> {
        self.is_plugin_enabled(crate::plugin::names::REDIRECTS)
            .then_some(&self.inner.redirect_cache)
    }

    /// Whether the operator's `PLUGIN_HTTP_PRIVATE_ALLOW` lets `plugin` reach
    /// `url` over a private or loopback address.
    pub(crate) fn plugin_http_private_allowed(&self, plugin: &str, url: &url::Url) -> bool {
        self.inner
            .plugin_http_private_allow
            .entries()
            .iter()
            .any(|entry| entry.matches(plugin, url))
    }

    /// Drop what this server cached of the settings a settings form saves:
    /// the front page paths, the gathers' page size and the view counter's
    /// switch.
    pub(crate) fn clear_site_config_caches(&self) {
        self.front_page().clear();
        self.gather().clear_site_settings();
        self.items().view_counter().clear();
    }

    /// The configured front page path, cached (`routes::front`).
    pub fn front_page(&self) -> &crate::routes::front::FrontPageConfig {
        &self.inner.front_page
    }

    /// The base URL, with no trailing slash, of every absolute URL the
    /// current request's site serves: its feeds, sitemap, canonical links and
    /// item links in mail (hosted tenancy part 5). The site's primary domain
    /// (or its first domain) from the in memory directory, under `SITE_URL`'s
    /// scheme; `SITE_URL` itself on a single site, on the network host and
    /// outside a request. No query, and never the request's `Host`.
    ///
    /// An account's mail names its own site; only the WebAuthn relying party
    /// keeps `SITE_URL`.
    pub fn base_url(&self) -> std::borrow::Cow<'_, str> {
        let address = crate::tenant_scope::tenant()
            .filter(|tenant| *tenant != crate::models::tenant::DEFAULT_TENANT_ID)
            .and_then(|tenant| self.inner.tenant_domains.address_of(tenant));
        crate::tenant_scope::base_url_for(&self.inner.runtime.site_url, address.as_deref())
    }

    /// What a link in account mail queued by this request starts with: the
    /// site's own marker ([`services::email::SITE_URL_MARKER`], which the mail
    /// worker resolves to the site's primary domain when it sends) on a site,
    /// and exactly [`Self::base_url`] on a single site and the network host.
    pub fn mail_base_url(&self) -> String {
        match self.inner.email.as_ref() {
            Some(email) => email.link_base(),
            None => self.base_url().into_owned(),
        }
    }

    /// The hostname-to-tenant directory `TenantResolution::Host` reads.
    pub fn tenant_domains(&self) -> &Arc<crate::middleware::TenantDirectory> {
        &self.inner.tenant_domains
    }

    /// The 404 log's channel, writer and settings.
    pub fn not_found_log(&self) -> &crate::middleware::not_found_log::NotFoundLogState {
        &self.inner.not_found_log
    }

    /// Get the comment service (if comments plugin is enabled).
    ///
    /// # Panics
    ///
    /// Callers behind the `plugin_gate!(gate_comments, "trovato_comments")` guard can
    /// safely unwrap because the gate ensures the plugin is enabled and the
    /// service is initialized.
    #[allow(clippy::expect_used)] // Callers are behind plugin_gate! — see doc above.
    pub fn comments(&self) -> &Arc<services::comment::CommentService> {
        self.inner
            .comments
            .get()
            .expect("comments service not initialized — caller must be behind plugin gate")
    }

    /// The comments service, or `None` when comments are unavailable.
    ///
    /// [`Self::comments`] panics off the plugin gate, which is right for the
    /// comment routes but wrong for a page render: an item page must not 500
    /// because comments are switched off. Checks both conditions — the plugin
    /// enabled *and* the service initialized — since the service is
    /// late-initialized when the plugin is enabled after startup.
    pub fn comments_if_enabled(&self) -> Option<&Arc<services::comment::CommentService>> {
        if !self.is_plugin_enabled(crate::plugin::names::COMMENTS) {
            return None;
        }
        self.inner.comments.get()
    }

    /// Late-initialize the comments service.
    ///
    /// Called by `set_plugin_enabled("trovato_comments", true)` when the service was
    /// not created at `AppState` construction time (e.g. in tests where
    /// plugins are enabled after startup).  No-op if already initialized.
    pub fn init_comments_service(&self) {
        let _ = self
            .inner
            .comments
            .set(Arc::new(services::comment::CommentService::new(
                self.inner.db.clone(),
                self.inner.tap_services.clone(),
            )));
    }

    /// Check if PostgreSQL is healthy.
    pub async fn postgres_healthy(&self) -> bool {
        db::check_health(&self.inner.db).await
    }

    /// Check if Redis is healthy.
    pub async fn redis_healthy(&self) -> bool {
        let Ok(mut conn) = self.inner.redis.bounded_connection().await else {
            return false;
        };

        redis::cmd("PING")
            .query_async::<String>(&mut conn)
            .await
            .is_ok()
    }

    /// Build a structured health report for load balancers and monitoring.
    pub async fn health_report(&self) -> HealthReport {
        let (pg_ok, redis_ok) = tokio::join!(self.postgres_healthy(), self.redis_healthy());

        let db = if pg_ok {
            let size = self.inner.db.size();
            let idle = self.inner.db.num_idle() as u32;
            let active = size.saturating_sub(idle);
            let max = self.inner.db_pool_max_connections;
            let pct = (active * 100).checked_div(max).unwrap_or(0);
            if pct >= 80 {
                ServiceHealth::Degraded(format!(
                    "pool utilization at {pct}% ({active}/{max} connections active)"
                ))
            } else {
                ServiceHealth::Healthy
            }
        } else {
            ServiceHealth::Unavailable("PostgreSQL is not responding".to_string())
        };

        let redis = if redis_ok {
            ServiceHealth::Healthy
        } else {
            ServiceHealth::Unavailable("Redis is not responding".to_string())
        };

        let plugin_count = self.inner.plugin_runtime.plugin_count();
        let plugins = if plugin_count > 0 {
            ServiceHealth::Healthy
        } else {
            ServiceHealth::Degraded("no plugins loaded".to_string())
        };

        let optional = vec![
            ("email".to_string(), opt_health(&self.inner.email)),
            ("audit".to_string(), opt_health(&self.inner.audit)),
            (
                "content_lock".to_string(),
                opt_health(&self.inner.content_lock),
            ),
            (
                "image_styles".to_string(),
                opt_health(&self.inner.image_styles),
            ),
            ("oauth".to_string(), opt_health(&self.inner.oauth)),
            ("locale".to_string(), opt_health(&self.inner.locale)),
            (
                "redirects".to_string(),
                if self.redirect_cache().is_some() {
                    ServiceHealth::Healthy
                } else {
                    ServiceHealth::Unavailable("not configured".to_string())
                },
            ),
        ];

        // Collect circuit breaker states from services that have them.
        let mut circuit_breakers = vec![(
            "ai_provider".to_string(),
            CircuitBreakerHealth {
                state: self
                    .inner
                    .ai_providers
                    .circuit_breaker()
                    .state_name()
                    .to_string(),
            },
        )];

        if let Some(state) = self
            .inner
            .email
            .as_ref()
            .and_then(|email| email.transport().breaker_state())
        {
            circuit_breakers.push((
                "email_smtp".to_string(),
                CircuitBreakerHealth {
                    state: state.to_string(),
                },
            ));
        }

        if let Some(state) = self.inner.message.breaker_state() {
            circuit_breakers.push((
                "message_send".to_string(),
                CircuitBreakerHealth {
                    state: state.to_string(),
                },
            ));
        }

        HealthReport {
            db,
            redis,
            plugins,
            optional,
            circuit_breakers,
            configuration: HealthConfiguration {
                site_url: self.inner.site_problems.site_address.then(|| {
                    format!(
                        "SITE_URL is unset or loopback ({})",
                        self.inner.site_problems.site_url
                    )
                }),
                mail: self
                    .inner
                    .site_problems
                    .no_mail
                    .then(|| "no mail transport".to_string()),
            },
        }
    }
}

/// Map an optional service to health status.
fn opt_health<T>(svc: &Option<Arc<T>>) -> ServiceHealth {
    if svc.is_some() {
        ServiceHealth::Healthy
    } else {
        ServiceHealth::Unavailable("not configured".to_string())
    }
}

/// Structured health report for monitoring.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HealthReport {
    /// Database connectivity and pool health.
    pub db: ServiceHealth,
    /// Redis connectivity.
    pub redis: ServiceHealth,
    /// Plugin system health.
    pub plugins: ServiceHealth,
    /// Optional service statuses.
    pub optional: Vec<(String, ServiceHealth)>,
    /// Circuit breaker states for external services.
    pub circuit_breakers: Vec<(String, CircuitBreakerHealth)>,
    /// Settings that make the site misbehave without making it unavailable.
    pub configuration: HealthConfiguration,
}

/// Configuration problems in a [`HealthReport`]: each entry is `null` when the
/// setting is fine. A misconfiguration is not an outage, so these never change
/// the probe's status word.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HealthConfiguration {
    /// What is wrong with `SITE_URL`.
    pub site_url: Option<String>,
    /// What is wrong with the mail setup.
    pub mail: Option<String>,
}

/// Circuit breaker health status.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CircuitBreakerHealth {
    /// Current state: "closed", "open", or "half_open".
    pub state: String,
}

/// Health status for a single service.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "status", content = "detail")]
pub enum ServiceHealth {
    /// Service is fully operational.
    Healthy,
    /// Service is working but with warnings.
    Degraded(String),
    /// Service is not available.
    Unavailable(String),
}
