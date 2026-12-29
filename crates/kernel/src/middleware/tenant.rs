//! Tenant resolution middleware.
//!
//! Resolves the active tenant for each request and stores it in
//! request extensions as `TenantContext`. Runs after auth middleware,
//! before route handlers.
//!
//! Resolution strategies:
//! - `default`: always resolves to `DEFAULT_TENANT_ID` (zero overhead for single-tenant)
//! - `host`: the request's `Host` header → an in-memory `tenant_domain` map
//! - `header`: `X-Tenant-ID: {uuid}` → direct UUID resolution, proxy-only

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use sqlx::PgPool;

use crate::models::tenant::{DEFAULT_TENANT_ID, TenantContext, normalize_host};
use crate::state::AppState;

/// How the active tenant is resolved for a request.
///
/// Resolved once at startup from `TENANT_RESOLUTION_METHOD` rather than read on
/// every request, so the strategy is an input a caller sets rather than a
/// process-global. An unrecognized value is [`Self::Default`]: a typo must not
/// silently enable header- or host-driven tenant selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TenantResolution {
    /// Always [`DEFAULT_TENANT_ID`], with no database overhead. Single-tenant
    /// installs never set `TENANT_RESOLUTION_METHOD`, so this is the only
    /// mode they ever see, and it changes nothing here.
    #[default]
    Default,
    /// Read `X-Tenant-ID` from the request.
    ///
    /// Only meaningful behind a proxy that sets the header itself — the kernel
    /// trusts it, so it must not be reachable from a client. Superseded by
    /// [`Self::Host`] for a real hosted deployment; kept for the test harness
    /// that already depends on trusting a header deliberately.
    Header,
    /// Map the request's `Host` header (lowercased, port and trailing dot
    /// stripped, IDNA-folded, see [`normalize_host`]) through the in-memory
    /// map [`TenantDirectory`] builds from `tenant_domain`. An unknown host
    /// is refused with `404` and no tenant context at all: handlers that need
    /// a tenant must fail closed, never fall back to the default tenant.
    ///
    /// Never a database query per request: the map is read from, not
    /// rebuilt, here. Reads `X-Forwarded-Host` never, that header is a
    /// reverse proxy's business, not the kernel's, and trusting it would let
    /// any passing proxy claim any tenant.
    Host,
}

impl TenantResolution {
    /// Resolve the strategy from a settings lookup.
    pub(crate) fn from_lookup(lookup: crate::config::Lookup<'_>) -> Self {
        match lookup("TENANT_RESOLUTION_METHOD")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "header" => Self::Header,
            "host" => Self::Host,
            _ => Self::Default,
        }
    }
}

/// The hostname-to-tenant map [`TenantResolution::Host`] reads.
///
/// Built once at startup from `tenant_domain` and rebuilt on a
/// `CacheKind::TenantDomains` bump (a domain or site added, removed or
/// renamed), and refreshed on a timer as well (see [`Self::spawn_refresh`]),
/// never queried per request. A lookup holds the `parking_lot` read lock
/// only for the hash lookup and a clone of the matching [`TenantContext`],
/// whose strings are `Arc<str>`: reference counts, no allocation (see
/// `docs/design/hosted-tenancy.md` "Resolution" for why this is a lock rather
/// than `arc-swap`: the crate is not already a workspace dependency, and a
/// `parking_lot::RwLock`'s uncontended read path costs the same in practice).
#[derive(Default)]
pub struct TenantDirectory {
    map: parking_lot::RwLock<Arc<Directory>>,
    /// The install wide cache share from the environment
    /// ([`crate::cache::site_share::SHARE_ENV`]), which wins over the stored
    /// setting; set once at start.
    env_share: parking_lot::RwLock<Option<u8>>,
    /// Held for a whole reload. Of two at once the one that read first could
    /// publish last, and a site made between them would not be routed.
    reloading: tokio::sync::Mutex<()>,
}

/// One snapshot of `tenant_domain`, published whole so a reader never sees a
/// host routed to a site whose address is not there yet, and two reloads
/// never leave the two halves from different snapshots.
#[derive(Default)]
struct Directory {
    hosts: HashMap<String, TenantContext>,
    /// Each site's address host (hosted tenancy part 5): its primary domain,
    /// or its first domain (oldest, then by name) when none is primary.
    addresses: HashMap<uuid::Uuid, Arc<str>>,
    /// The disabled sites (`tenant.status = false`, hosted tenancy part 8),
    /// each with what the gate needs to know about it.
    disabled: HashMap<uuid::Uuid, DisabledSite>,
    /// Each site's own rate limit budgets and cache share, where the
    /// operator set any (`trovato site limits`, BG66a, BG66c); a site not
    /// here has the install wide defaults. The network's own share is here
    /// too, under the default tenant.
    rate_limits: HashMap<uuid::Uuid, crate::middleware::SiteRateLimits>,
    /// Every routed site's name and machine name, by id: for the limit
    /// report and the limit warning, never read per request.
    sites: Arc<HashMap<uuid::Uuid, TenantContext>>,
    /// The install wide cache share this snapshot was built with.
    default_share: u8,
}

/// What [`refuse_on_disabled_site`] knows about one disabled site: who may still
/// use it. A struct rather than a bare set so a later reason (billing,
/// abuse) is one more field here, read by the same gate.
#[derive(Default)]
struct DisabledSite {
    /// The site's active members (`user_tenant`), who still sign in and read
    /// its content.
    members: std::collections::HashSet<uuid::Uuid>,
}

impl TenantDirectory {
    /// The tenant routed to `hostname`, an already-[`normalize_host`]-ed
    /// value. `None` for a host this directory has never heard of.
    pub fn lookup(&self, hostname: &str) -> Option<TenantContext> {
        self.map.read().hosts.get(hostname).cloned()
    }

    /// Whether `hostname` is routed to any tenant, without cloning anything.
    pub fn contains(&self, hostname: &str) -> bool {
        self.map.read().hosts.contains_key(hostname)
    }

    /// The host `tenant`'s own absolute URLs name: its primary domain, or
    /// its first domain when none is marked primary. `None` for the default
    /// tenant, whose address is `SITE_URL` whatever domains it answers on,
    /// and for a site not loaded yet. A reference count, no allocation.
    pub fn address_of(&self, tenant: uuid::Uuid) -> Option<Arc<str>> {
        self.map.read().addresses.get(&tenant).cloned()
    }

    /// Every host `tenant` answers on, sorted. Walks the directory: for a
    /// sign in or a form, not for every request.
    pub fn hosts_of(&self, tenant: uuid::Uuid) -> Vec<String> {
        let map = self.map.read().clone();
        let mut hosts: Vec<String> = map
            .hosts
            .iter()
            .filter(|(_, site)| site.id == tenant)
            .map(|(host, _)| host.clone())
            .collect();
        hosts.sort_unstable();
        hosts
    }

    /// `tenant`'s own rate limit budgets (BG66a), the default (both `None`)
    /// when the operator set none. Read by the rate limit layer on every
    /// request on a site's host: a hash lookup and a copy, no allocation.
    pub fn rate_limits_of(&self, tenant: uuid::Uuid) -> crate::middleware::SiteRateLimits {
        self.map
            .read()
            .rate_limits
            .get(&tenant)
            .copied()
            .unwrap_or_default()
    }

    /// The site `tenant`, by id: its name and machine name, while it has a
    /// domain. A hash lookup and a clone of reference counts.
    pub fn site(&self, tenant: uuid::Uuid) -> Option<TenantContext> {
        self.map.read().sites.get(&tenant).cloned()
    }

    /// The install wide cache share, a percentage, as of the last reload.
    pub fn default_share(&self) -> u8 {
        match self.map.read().default_share {
            0 => crate::cache::site_share::DEFAULT_SHARE_PERCENT,
            share => share,
        }
    }

    /// Set the install wide cache share the environment gives
    /// ([`crate::cache::site_share::SHARE_ENV`]): it wins over the stored
    /// setting from the next reload on.
    pub fn set_env_share(&self, share: Option<u8>) {
        *self.env_share.write() = share;
    }

    /// Whether `tenant` is a disabled site.
    pub fn is_disabled(&self, tenant: uuid::Uuid) -> bool {
        self.map.read().disabled.contains_key(&tenant)
    }

    /// Whether a request for `tenant` by `user` (`None`: nobody signed in)
    /// may go on: always for an enabled site, and for a disabled one only
    /// when `user` is one of its members.
    pub fn admits(&self, tenant: uuid::Uuid, user: Option<uuid::Uuid>) -> bool {
        match self.map.read().disabled.get(&tenant) {
            None => true,
            Some(site) => user.is_some_and(|user| site.members.contains(&user)),
        }
    }

    /// How many hostnames are currently routed, for tests and diagnostics.
    pub fn len(&self) -> usize {
        self.map.read().hosts.len()
    }

    /// Whether the directory holds no hostnames at all.
    pub fn is_empty(&self) -> bool {
        self.map.read().hosts.is_empty()
    }

    /// Rebuild the map from `tenant_domain`, swapping it in behind the lock.
    /// A reader never blocks on this beyond the brief write-lock window.
    pub async fn reload_from_db(&self, pool: &PgPool) -> anyhow::Result<()> {
        let _one_at_a_time = self.reloading.lock().await;
        // Ordered so each site's address domain comes first among its rows:
        // the primary one, else the oldest, then by name.
        // The site's own rate limit budgets ride the same statement: a site
        // with no domain answers no request, so it needs none.
        let rows = sqlx::query_as::<
            _,
            (
                String,
                uuid::Uuid,
                String,
                String,
                Option<serde_json::Value>,
            ),
        >(
            "SELECT td.hostname, t.id, t.name, t.machine_name, t.data -> 'rate_limit' \
             FROM tenant_domain td JOIN tenant t ON t.id = td.tenant_id \
             ORDER BY td.is_primary DESC, td.created, td.hostname",
        )
        .fetch_all(pool)
        .await?;
        let mut addresses: HashMap<uuid::Uuid, Arc<str>> = HashMap::new();
        let mut rate_limits: HashMap<uuid::Uuid, crate::middleware::SiteRateLimits> =
            HashMap::new();
        let map: HashMap<String, TenantContext> = rows
            .into_iter()
            .map(|(hostname, id, name, machine_name, limits)| {
                if let Some(limits) = limits
                    && !rate_limits.contains_key(&id)
                {
                    match serde_json::from_value::<crate::middleware::SiteRateLimits>(limits) {
                        Ok(limits) if !limits.is_default() => {
                            rate_limits.insert(id, limits);
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!(
                            site = %id,
                            error = %e,
                            "a site's stored rate limits do not parse; it has the defaults"
                        ),
                    }
                }
                // The network's address is `SITE_URL`, whatever names the
                // default site also answers on (the `BASE_DOMAIN` apex).
                if id != DEFAULT_TENANT_ID {
                    addresses
                        .entry(id)
                        .or_insert_with(|| Arc::from(hostname.as_str()));
                }
                (
                    hostname,
                    TenantContext {
                        id,
                        name: Arc::from(name),
                        machine_name: Arc::from(machine_name),
                    },
                )
            })
            .collect();
        // The network's own cache share (BG66c), and the install wide one,
        // through the statements the models already have: the network has
        // no domain row to ride the statement above when `NETWORK_HOST` is
        // its only name.
        if let Some(network) =
            crate::models::tenant::Tenant::find_by_id(pool, DEFAULT_TENANT_ID).await?
            && let Some(limits) = network
                .data
                .get(crate::middleware::SiteRateLimits::DATA_KEY)
        {
            match serde_json::from_value::<crate::middleware::SiteRateLimits>(limits.clone()) {
                Ok(limits) if limits.cache_share.is_some() => {
                    rate_limits.insert(DEFAULT_TENANT_ID, limits);
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(
                    error = %e,
                    "the network's stored limits do not parse; it has the default share"
                ),
            }
        }
        let stored_share =
            crate::models::SiteConfig::get(pool, crate::cache::site_share::SHARE_CONFIG_KEY)
                .await?;
        let default_share = crate::cache::site_share::effective_default_percent(
            *self.env_share.read(),
            stored_share.as_ref(),
        );
        let mut sites: HashMap<uuid::Uuid, TenantContext> = HashMap::new();
        for context in map.values() {
            sites.entry(context.id).or_insert_with(|| context.clone());
        }
        let sites = Arc::new(sites);
        // The disabled sites and their members: few sites, read only on a
        // reload, never per request.
        let disabled_rows = sqlx::query_as::<_, (uuid::Uuid, Option<uuid::Uuid>)>(
            "SELECT t.id, ut.user_id FROM tenant t \
             LEFT JOIN user_tenant ut ON ut.tenant_id = t.id AND ut.is_active \
             WHERE NOT t.status",
        )
        .fetch_all(pool)
        .await?;
        let mut disabled: HashMap<uuid::Uuid, DisabledSite> = HashMap::new();
        for (tenant, member) in disabled_rows {
            let site = disabled.entry(tenant).or_default();
            if let Some(member) = member {
                site.members.insert(member);
            }
        }
        // Published from this snapshot, after every statement of the
        // reload has succeeded: a failed reload changes nothing.
        let policy = crate::cache::site_share::SharePolicy::new(
            default_share,
            rate_limits
                .iter()
                .filter_map(|(site, limits)| limits.cache_share.map(|share| (*site, share)))
                .collect(),
        );
        let names = Arc::clone(&sites);
        // The old snapshot is taken out under the write lock and dropped after
        // it is released, so readers never wait on freeing every old entry.
        // The serving caches' shares and the limit warning's names (BG66c)
        // are published under the same lock, so two reloads at once cannot
        // leave the directory from one and the shares from the other.
        let old = {
            let mut current = self.map.write();
            let old = std::mem::replace(
                &mut *current,
                Arc::new(Directory {
                    hosts: map,
                    addresses,
                    disabled,
                    rate_limits,
                    sites,
                    default_share,
                }),
            );
            crate::cache::site_share::installed().publish(policy);
            crate::services::limit_events::installed().set_names(names);
            old
        };
        drop(old);
        Ok(())
    }

    /// Reload from `tenant_domain` every `period`, for as long as the
    /// process runs.
    ///
    /// A `CacheKind::TenantDomains` bump is the fast path, but it can be
    /// missed: a change committed while the server was starting, between its
    /// first load and the generation watcher's first read; a reload that
    /// failed because the database was briefly away; or a bump while Redis
    /// was. Each of those would otherwise leave a removed domain routed (and
    /// granted certificates) until the next bump. The timer bounds that to
    /// one `period`, at one query per period, never per request. The task
    /// ends once the directory itself is dropped.
    pub fn spawn_refresh(self: Arc<Self>, pool: PgPool, period: std::time::Duration) {
        let directory = Arc::downgrade(&self);
        drop(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(period);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            let mut failing = false;
            loop {
                tick.tick().await;
                let Some(directory) = directory.upgrade() else {
                    break;
                };
                match directory.reload_from_db(&pool).await {
                    Ok(()) if failing => {
                        tracing::info!("tenant domains readable again");
                        failing = false;
                    }
                    Ok(()) => {}
                    Err(e) if !failing => {
                        tracing::warn!(error = %e, "failed to refresh tenant domains");
                        failing = true;
                    }
                    Err(_) => {}
                }
            }
        });
    }
}

/// A request exempt from host resolution, checked before the host lookup runs
/// at all: a `GET` or `HEAD` of `/health` (and its variants) or of the
/// certificate-authorization endpoint, or of the WebAuthn related origins
/// document (a browser fetches it on the old domain of a moved site, a host no
/// site maps), which answers from the directory
/// itself and never reaches a handler that needs a resolved tenant. Any
/// other method on those paths is resolved like any other request, so an
/// unknown host never gets as far as a `405` page.
fn is_exempt(method: &axum::http::Method, path: &str) -> bool {
    matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD)
        && (crate::routes::health::is_probe_path(path)
            || path == "/_tenant/domain-allowed"
            || path == crate::routes::webauthn::WELL_KNOWN_PATH)
}

/// Resolve the tenant for the current request.
///
/// The strategy comes from [`TenantResolution`] on the application state; the
/// default costs one static `TenantContext` construction and no database work.
pub async fn resolve_tenant(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    // A request for a former address of the site: sent on to the same page on
    // `SITE_URL`, before any host lookup, in every resolution mode. A provider
    // event is not redirected: a redirect turns the `POST` into a `GET`.
    let intake = crate::routes::inbound::is_intake(request.method(), request.uri().path());
    if !intake
        && let Some(location) = alias_redirect(
            &state.runtime().site_url_aliases,
            &state.runtime().site_url,
            request.method(),
            request
                .headers()
                .get(header::HOST)
                .and_then(|h| h.to_str().ok()),
            request
                .extensions()
                .get::<crate::middleware::RequestedPathAndQuery>()
                .map_or_else(
                    || request.uri().path_and_query().map_or("/", |p| p.as_str()),
                    |r| r.0.as_str(),
                ),
        )
    {
        return (
            StatusCode::MOVED_PERMANENTLY,
            [(header::LOCATION, location)],
        )
            .into_response();
    }
    let tenant_context = match state.runtime().tenant_resolution {
        TenantResolution::Header => resolve_from_header(&request),
        TenantResolution::Default => TenantContext::default_tenant(),
        TenantResolution::Host => {
            let (context, network_host) = if is_exempt(request.method(), request.uri().path()) {
                (TenantContext::default_tenant(), true)
            } else if intake {
                // The endpoint names the tenant, not the host; with a network
                // host configured, only that host takes provider events.
                match (
                    &state.runtime().network_host,
                    resolve_from_host(&state, &request),
                ) {
                    (None, _) | (Some(_), Some((_, true))) => {
                        (TenantContext::default_tenant(), true)
                    }
                    _ => return unknown_host(),
                }
            } else {
                match resolve_from_host(&state, &request) {
                    Some(resolved) => resolved,
                    None => return unknown_host(),
                }
            };
            // Everything the request does from here on reads and writes
            // this site's content only (hosted tenancy part 2): the models
            // read the scope, see `crate::tenant_scope`.
            let scope = crate::tenant_scope::Scope {
                tenant: context.id,
                network_host,
            };
            request.extensions_mut().insert(context);
            return crate::tenant_scope::scope(scope, next.run(request)).await;
        }
    };

    request.extensions_mut().insert(tenant_context);
    next.run(request).await
}

/// The site whose own host `request` is for, as [`resolve_tenant`] will
/// resolve it, for a wrapper that runs before it (the front page rewrite,
/// `routes::front`): the same `Host` lookup in the same [`TenantDirectory`].
/// `None` outside `host` mode, on the network host, for an exempt probe, for
/// an unknown host (which [`resolve_tenant`] then refuses), and for a domain
/// of the default tenant (the `BASE_DOMAIN` apex), which is the network's.
pub fn site_of_host(state: &AppState, request: &Request<Body>) -> Option<uuid::Uuid> {
    if state.runtime().tenant_resolution != TenantResolution::Host
        || is_exempt(request.method(), request.uri().path())
        || crate::routes::inbound::is_intake(request.method(), request.uri().path())
    {
        return None;
    }
    resolve_from_host(state, request)
        .filter(|(context, network_host)| !network_host && context.id != DEFAULT_TENANT_ID)
        .map(|(context, _)| context.id)
}

/// The disable gate (hosted tenancy part 8): a request for a disabled site
/// answers `503` with a plain "not available" page unless the session is one
/// of the site's members, who still sign in and read its content. `Some` is
/// that refusal; `None` lets the request go on.
///
/// Called first thing by [`crate::middleware::check_maintenance`], the
/// layer that already answers a site wide 503: inside the session layer (the
/// gate reads the member from the session) and outside every handler, so no
/// route of a disabled site answers anyone else, and a request costs no
/// layer of its own. For an enabled site, or outside `host` mode, it reads
/// nothing beyond the scope and the in-memory directory; only on a disabled
/// site does it load the session's account, to refuse a blocked one. The sign in and sign out routes (exactly those) and the
/// static files stay reachable, or a member could never sign in on the
/// site's own host, where the session cookie lives.
pub async fn refuse_on_disabled_site(
    state: &AppState,
    session: &tower_sessions::Session,
    path: &str,
) -> Option<Response> {
    let scope = crate::tenant_scope::current()?;
    if scope.network_host || !state.tenant_domains().is_disabled(scope.tenant) {
        return None;
    }
    if is_sign_in_route(path) || path.starts_with("/static/") {
        return None;
    }
    // The signed in account as every handler sees it: a blocked or deleted
    // account is no one, so a member blocked since signing in is refused
    // like a visitor. Read only on a disabled site.
    let user = crate::routes::helpers::session_user(state, session)
        .await
        .map(|user| user.id);
    if state.tenant_domains().admits(scope.tenant, user) {
        return None;
    }
    Some(not_available())
}

/// The sign in and sign out routes a disabled site's members need on its own
/// host: exactly these routes, never a prefix, so nothing else stored under
/// them (an owner's redirect, say) answers on a disabled site. Each is an
/// account route, which no redirect or alias may take.
fn is_sign_in_route(path: &str) -> bool {
    const EXACT: &[&str] = &[
        "/user/login",
        "/user/login/json",
        "/user/login/verify",
        "/user/logout",
        "/user/webauthn/login/start",
        "/user/webauthn/login/finish",
    ];
    if EXACT.contains(&path) {
        return true;
    }
    // `/user/external/{provider}/start` and `.../callback`.
    let mut segments = path.split('/');
    matches!(
        (
            segments.next(),
            segments.next(),
            segments.next(),
            segments.next(),
            segments.next(),
            segments.next(),
        ),
        (Some(""), Some("user"), Some("external"), Some(provider), Some("start" | "callback"), None)
            if !provider.is_empty()
    )
}

/// The bare page a disabled site answers with: a document with a language
/// and a title (WCAG 2.2: 3.1.1 and 2.4.2), and nothing of the site's.
const NOT_AVAILABLE_PAGE: &str = "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>Not available</title></head><body><p>This site is not available.</p></body></html>\n";

/// The answer for a disabled site: a bare `503` "not available", never a
/// `410`, marked [`PluginBody`](crate::middleware::PluginBody) so no themed
/// page (the site's name, its menus) is drawn around it, and never stored by
/// a cache.
fn not_available() -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        ],
        NOT_AVAILABLE_PAGE,
    )
        .into_response();
    response
        .extensions_mut()
        .insert(crate::middleware::PluginBody);
    response
}

/// The answer for a host no site claims: a bare `404`. Marked
/// [`PluginBody`](crate::middleware::PluginBody) so the error-page layer
/// outside this one leaves the body alone rather than drawing the network
/// site's themed 404 (its name, menus and the viewer's session) on any
/// hostname that happens to point at this server.
fn unknown_host() -> Response {
    let mut response = (StatusCode::NOT_FOUND, "not found").into_response();
    response
        .extensions_mut()
        .insert(crate::middleware::PluginBody);
    response
}

/// [`TenantResolution::Host`]'s lookup: the configured network host first
/// (always the default tenant, whatever `tenant_domain` says), then the
/// in-memory directory. `None` means refuse the request, an unresolved host
/// never falls back to the default tenant.
/// The tenant `request`'s `Host` routes to, and whether that host is the
/// configured network host.
fn resolve_from_host(state: &AppState, request: &Request<Body>) -> Option<(TenantContext, bool)> {
    let host = request.headers().get(header::HOST)?.to_str().ok()?;
    // The common case, a `Host` already in normalised form, is looked up as
    // the borrowed header value with no allocation. Anything else (upper
    // case, non-ASCII, an IPv6 literal) goes through `normalize_host`.
    let owned;
    let hostname = match already_normalized(host) {
        Some(hostname) => hostname,
        None => {
            owned = normalize_host(host)?;
            owned.as_str()
        }
    };

    if state.runtime().network_host.as_deref() == Some(hostname) {
        return Some((TenantContext::default_tenant(), true));
    }

    state
        .tenant_domains()
        .lookup(hostname)
        .map(|context| (context, false))
}

/// `host` with an optional `:port` and one trailing dot removed, when what is
/// left is plain lowercase ASCII (letters, digits, `-`, `.`): the form
/// [`normalize_host`] would return for it unchanged, so the lookup can borrow
/// it. `None` when it needs the full normalisation. A string the full path
/// would refuse (bad punycode, say) is never a key in the directory, so
/// looking it up directly misses exactly as refusing it would.
fn already_normalized(host: &str) -> Option<&str> {
    let host = match host.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        Some(_) => return None,
        None => host,
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    let plain = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
    plain.then_some(host)
}

/// Resolve tenant from `X-Tenant-ID` header (UUID).
fn resolve_from_header(request: &Request<Body>) -> TenantContext {
    if let Some(header_val) = request.headers().get("x-tenant-id")
        && let Ok(id_str) = header_val.to_str()
        && let Ok(id) = uuid::Uuid::parse_str(id_str)
        && id != DEFAULT_TENANT_ID
    {
        // Non-default tenant — return with header-provided ID.
        // Full tenant name/machine_name lookup deferred to DB integration.
        return TenantContext {
            id,
            name: Arc::from(""),
            machine_name: Arc::from(""),
        };
    }
    TenantContext::default_tenant()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_disabled_site_lets_through_the_sign_in_routes_exactly() {
        for open in [
            "/user/login",
            "/user/login/json",
            "/user/login/verify",
            "/user/logout",
            "/user/webauthn/login/start",
            "/user/webauthn/login/finish",
            "/user/external/github/start",
            "/user/external/github/callback",
        ] {
            assert!(is_sign_in_route(open), "{open} should be reachable");
        }
        for closed in [
            "/user/login/promo",
            "/user/login/json/x",
            "/user/login/verify/x",
            "/user/logoutx",
            "/user/external//start",
            "/user/external/github/start/x",
            "/user/webauthn/register/start",
            "/user/register",
            "/",
        ] {
            assert!(!is_sign_in_route(closed), "{closed} should be refused");
        }
    }

    /// Resolve the strategy from an explicit settings map, no globals involved.
    fn from_map(value: Option<&str>) -> TenantResolution {
        TenantResolution::from_lookup(&|name| match name {
            "TENANT_RESOLUTION_METHOD" => value.map(str::to_string),
            _ => None,
        })
    }

    /// Nothing configured means the single-tenant fast path.
    #[test]
    fn unconfigured_resolves_to_the_default_tenant() {
        assert_eq!(from_map(None), TenantResolution::Default);
        assert_eq!(TenantResolution::default(), TenantResolution::Default);
    }

    #[test]
    fn header_strategy_is_recognized_case_insensitively() {
        for spelling in ["header", "HEADER", " Header "] {
            assert_eq!(
                from_map(Some(spelling)),
                TenantResolution::Header,
                "{spelling:?} should select the header strategy"
            );
        }
    }

    #[test]
    fn host_strategy_is_recognized_case_insensitively() {
        for spelling in ["host", "HOST", " Host "] {
            assert_eq!(
                from_map(Some(spelling)),
                TenantResolution::Host,
                "{spelling:?} should select the host strategy"
            );
        }
    }

    /// A typo must fail closed to the default rather than enabling header- or
    /// host-driven selection.
    #[test]
    fn unrecognized_strategies_fail_closed() {
        for value in ["", "subdomain", "path_prefix", "headers", "hdr", "1"] {
            assert_eq!(
                from_map(Some(value)),
                TenantResolution::Default,
                "{value:?} must not enable header or host resolution"
            );
        }
    }

    #[test]
    fn exempt_paths_skip_host_resolution() {
        use axum::http::Method;
        for method in [Method::GET, Method::HEAD] {
            assert!(is_exempt(&method, "/health"));
            assert!(is_exempt(&method, "/health/live"));
            assert!(is_exempt(&method, "/_tenant/domain-allowed"));
            assert!(is_exempt(&method, "/.well-known/webauthn"));
            assert!(!is_exempt(&method, "/_tenant/anything-else"));
            assert!(!is_exempt(&method, "/"));
            assert!(!is_exempt(&method, "/admin"));
        }
        // Another method on an exempt path is resolved like any request.
        assert!(!is_exempt(&Method::POST, "/health"));
        assert!(!is_exempt(&Method::DELETE, "/_tenant/domain-allowed"));
    }

    /// The no-allocation fast path must agree with `normalize_host` on every
    /// input it accepts, and hand everything else to it.
    #[test]
    fn the_fast_path_agrees_with_normalize_host() {
        for host in [
            "site.example.com",
            "site.example.com:8080",
            "site.example.com.",
            "site.example.com.:443",
            "xn--caf-dma.example.com",
            "a-b.c1.example",
        ] {
            assert_eq!(
                already_normalized(host).map(str::to_string),
                normalize_host(host),
                "{host}"
            );
        }
        for host in [
            "Site.Example.com",
            "café.example.com",
            "[::1]:3000",
            "site.example.com:",
            "site.example.com:port",
            "",
            ":80",
        ] {
            assert!(already_normalized(host).is_none(), "{host:?}");
        }
    }

    #[test]
    fn directory_is_empty_until_loaded() {
        let directory = TenantDirectory::default();
        assert!(directory.is_empty());
        assert!(directory.lookup("a.example.com").is_none());
    }
}

/// Whether `path` is answered normally on a `SITE_URL_ALIASES` host: the
/// health probes (load balancers probe by any host), the ACME HTTP-01
/// challenge, and the WebAuthn related origins document (B391).
fn alias_exempt(path: &str) -> bool {
    crate::routes::health::is_probe_path(path)
        || path.starts_with("/.well-known/acme-challenge/")
        || path == crate::routes::webauthn::WELL_KNOWN_PATH
}

/// The `Location` a request to a `SITE_URL_ALIASES` host is redirected to
/// (`301`), or `None` when it is not for an alias, is exempt, or no aliases
/// are set. `host` is the raw `Host` header; port and case are ignored. The
/// path and query are kept; the origin is `site_url`'s.
pub(crate) fn alias_redirect(
    aliases: &[String],
    site_url: &str,
    method: &axum::http::Method,
    host: Option<&str>,
    path_and_query: &str,
) -> Option<String> {
    if aliases.is_empty() || matches!(*method, axum::http::Method::CONNECT) {
        return None;
    }
    let host = normalize_host(host?)?;
    if !aliases.contains(&host)
        || alias_exempt(path_and_query.split(['?', '#']).next().unwrap_or_default())
    {
        return None;
    }
    let origin = url::Url::parse(site_url.trim())
        .ok()?
        .origin()
        .ascii_serialization();
    Some(format!("{origin}{path_and_query}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests
mod alias_tests {
    use super::alias_redirect;
    use axum::http::Method;

    fn run(host: Option<&str>, uri: &str) -> Option<String> {
        alias_redirect(
            &["old.example.test".to_string()],
            "https://new.example.test",
            &Method::GET,
            host,
            uri,
        )
    }

    #[test]
    fn alias_keeps_path_and_query() {
        assert_eq!(
            run(Some("Old.Example.Test:8443"), "/a/b?x=1&y=2").as_deref(),
            Some("https://new.example.test/a/b?x=1&y=2")
        );
        assert_eq!(
            run(Some("old.example.test"), "/").as_deref(),
            Some("https://new.example.test/")
        );
    }

    #[test]
    fn only_the_origin_of_site_url_is_used() {
        let go = |site: &str| {
            alias_redirect(
                &["old.example.test".to_string()],
                site,
                &Method::GET,
                Some("old.example.test"),
                "/news?x=1",
            )
        };
        assert_eq!(
            go("https://new.example.test/admin").as_deref(),
            Some("https://new.example.test/news?x=1")
        );
        assert_eq!(
            go("https://new.example.test:8443/").as_deref(),
            Some("https://new.example.test:8443/news?x=1")
        );
    }

    #[test]
    fn other_hosts_and_exempt_paths_are_not_redirected() {
        assert_eq!(run(Some("new.example.test"), "/a"), None);
        assert_eq!(run(Some("elsewhere.test"), "/a"), None);
        assert_eq!(run(None, "/a"), None);
        for path in [
            "/health",
            "/health/live",
            "/health/ready",
            "/.well-known/webauthn",
            "/.well-known/acme-challenge/tok",
        ] {
            assert_eq!(run(Some("old.example.test"), path), None, "{path}");
        }
        assert_eq!(
            alias_redirect(
                &[],
                "https://new.example.test",
                &Method::GET,
                Some("old.example.test"),
                "/a"
            ),
            None
        );
    }
}
