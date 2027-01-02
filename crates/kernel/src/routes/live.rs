//! The routes built from data that changes while the server runs (hosted
//! tenancy part 5, `docs/design/hosted-tenancy.md` "Startup-only routers").
//!
//! Gather route aliases ([`super::gather_routes`]), feeds ([`super::feed`]),
//! plugin API routes ([`super::plugin_api`]) and owned vocabulary routes
//! ([`super::owned_vocabulary`]) are built from the gather registry and the
//! plugins' declarations. They used to be merged into the kernel's router
//! once, at startup, so a gather route or feed added afterwards answered 404
//! until a restart. They are now built into a [`LiveRoutes`] set that is
//! rebuilt whenever the gather registry changes (a write on this server, a
//! `CacheKind::Gather` bump from any server, the periodic reload) and
//! swapped in behind one lock.
//!
//! A request the kernel's own routes do not match reaches the kernel
//! router's fallback, [`dispatch`], which reads the current set once (a
//! read lock and one reference count, no allocation) and hands the request
//! to the router for the request's site. That router tries the live routes,
//! then URL aliases ([`crate::middleware::path_alias_fallback`]), which
//! forward the rewritten request to the kernel routes and then the same live
//! routes. Only a rebuild pays the cost of building routers.
//!
//! In `host` mode each site that has gathers of its own (the main site
//! included) gets its own router: of its own, and of the catalogue's gathers it
//! has not replaced, which together are what it serves. Every other site shares
//! one router of the catalogue's. Outside `host` mode one router serves what the
//! one site does.
//!
//! A rebuild builds only what changed (BG66a): a change to one site's own
//! gathers rebuilds that site's router and no other, so a site saving its
//! gathers in a loop pays for its own router only. A change to anything every
//! router holds (a catalogue gather, a plugin's routes, a vocabulary owner)
//! rebuilds them all, as does every change outside `host` mode, where there is
//! one router. [`RouteBuildCounts`] counts each router built.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::response::{IntoResponse, Response};
use tower_sessions::Session;
use uuid::Uuid;

use crate::gather::GatherQuery;
use crate::state::AppState;

/// The live routers, one per audience (see the module docs).
#[derive(Clone)]
struct RouteSet {
    /// The catalogue's gathers: every site that owns none. Outside `host` mode,
    /// what the one site serves.
    shared: Router,
    /// A site that owns gathers: its own, and the catalogue's it has not
    /// replaced.
    sites: HashMap<Uuid, Router>,
}

impl RouteSet {
    fn for_tenant(&self, tenant: Option<Uuid>) -> &Router {
        tenant
            .and_then(|tenant| self.sites.get(&tenant))
            .unwrap_or(&self.shared)
    }
}

/// How many times each live router was built (BG66a): every router at once,
/// and each site's own. For the tests that hold a gather save to its own
/// site's router, and for diagnostics.
#[derive(Debug, Default)]
pub struct RouteBuildCounts {
    counts: parking_lot::Mutex<RouteBuildSnapshot>,
}

/// The counts of [`RouteBuildCounts`] at one moment, read whole so a full
/// rebuild is never seen half counted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteBuildSnapshot {
    /// Builds of every router at once: at startup, on a change to what every
    /// router holds, and on every change outside `host` mode.
    pub full: u64,
    /// Builds of each site's own router, by site, the full builds included.
    pub sites: HashMap<Uuid, u64>,
}

impl RouteBuildSnapshot {
    /// How many times `site`'s own router was built.
    pub fn site(&self, site: Uuid) -> u64 {
        self.sites.get(&site).copied().unwrap_or(0)
    }
}

impl RouteBuildCounts {
    /// The counts now.
    pub fn snapshot(&self) -> RouteBuildSnapshot {
        self.counts.lock().clone()
    }

    /// Count one build: of every router when `full`, and of each of `built`;
    /// and forget the count of every site that has no router of its own now
    /// (`has_router` false), so the counts hold the sites served today, not
    /// every site the process has ever built a router for.
    fn record(&self, full: bool, built: &[Uuid], has_router: impl Fn(&Uuid) -> bool) {
        let mut counts = self.counts.lock();
        if full {
            counts.full += 1;
        }
        for site in built {
            *counts.sites.entry(*site).or_insert(0) += 1;
        }
        counts.sites.retain(|site, _| has_router(site));
    }
}

/// What the current set was built from: a fingerprint of what every router
/// holds, and one of each site's own gathers. Equal prints build equal
/// routers; a print that differs only in some sites' own gathers rebuilds
/// only those sites' routers (in `host` mode).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Prints {
    shared: u64,
    sites: BTreeMap<Uuid, u64>,
}

/// The routes built from the gather registry and the plugins' declarations,
/// rebuilt and swapped while the server runs. See the module docs.
pub struct LiveRoutes {
    current: parking_lot::RwLock<RouteSet>,
    /// The fingerprints of what the current set was built from, held while
    /// a rebuild runs so two rebuilds never interleave.
    built_from: parking_lot::Mutex<Prints>,
    /// The kernel's own routes, with the state applied: where an alias is
    /// forwarded first.
    kernel: Router,
    state: AppState,
    /// Whether gather route aliases are served. Always in production; the
    /// shared test fixture leaves them out unless it builds a whole site.
    gather_routes: bool,
}

impl LiveRoutes {
    /// Build the live routes for `state` behind the kernel's own `kernel`
    /// routes, and rebuild them whenever the gather registry changes.
    ///
    /// # Errors
    ///
    /// When two of the shared routes overlap (two shared gathers' routes at
    /// one path, say), which `axum` refuses; the message names the overlap.
    /// A plugin route never does: one that would overlap is skipped and
    /// logged (`plugin_api::build_plugin_routes`). At startup that stops the server, as the overlap did before;
    /// a later rebuild that meets one keeps the routes it had and logs the
    /// error. A site's own gather that collides is left out of its site's
    /// router and logged, never an error (see `build_tolerant`).
    pub fn install(
        state: &AppState,
        kernel: Router,
        gather_routes: bool,
    ) -> anyhow::Result<Arc<Self>> {
        let (set, fingerprint) = build_set(state, &kernel, gather_routes)?;
        record_full(state, &set);
        let live = Arc::new(Self {
            current: parking_lot::RwLock::new(set),
            built_from: parking_lot::Mutex::new(fingerprint),
            kernel,
            state: state.clone(),
            gather_routes,
        });
        // Weak: the routers hold the state, and the state must not hold them.
        let weak = Arc::downgrade(&live);
        state.gather().set_on_change(Arc::new(move || {
            if let Some(live) = weak.upgrade() {
                live.rebuild();
            }
        }));
        Ok(live)
    }

    /// Rebuild the routers when what they are built from changed since the
    /// last build, and swap them in. A request in flight keeps the router it
    /// read; the next one reads the new set. A rebuild that fails keeps the
    /// current set.
    ///
    /// In `host` mode, when only some sites' own gathers changed, only those
    /// sites' routers are built (BG66a); anything else builds every router.
    pub fn rebuild(&self) {
        let mut built_from = self.built_from.lock();
        let prints = fingerprints(&self.state);
        if prints == *built_from {
            return;
        }
        if is_host_mode(&self.state) && prints.shared == built_from.shared {
            match self.rebuild_sites(&built_from, &prints) {
                Ok(()) => *built_from = prints,
                Err(e) => tracing::error!(
                    error = %e,
                    "could not rebuild a site's gather, feed and plugin routes; \
                     serving the previous ones"
                ),
            }
            return;
        }
        match build_set(&self.state, &self.kernel, self.gather_routes) {
            Ok((set, fingerprint)) => {
                record_full(&self.state, &set);
                // The old set is dropped after the write lock is released.
                let old = std::mem::replace(&mut *self.current.write(), set);
                drop(old);
                *built_from = fingerprint;
                tracing::debug!("rebuilt the gather, feed and plugin routes");
            }
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "could not rebuild the gather, feed and plugin routes; \
                     serving the previous ones"
                );
            }
        }
    }

    /// Build the routers of the sites whose own gathers changed between
    /// `built` and `prints`, keep every other router as it is, and drop the
    /// routers of sites that own no gather any more. What every router holds
    /// is unchanged, so the shared router, the other sites' routers and the
    /// network wide plugin route skips stand.
    fn rebuild_sites(&self, built: &Prints, prints: &Prints) -> anyhow::Result<()> {
        let state = &self.state;
        let menus: Vec<_> = state.menu_registry().all().cloned().collect();
        let audiences = Audiences::of(state.gather(), is_host_mode(state));
        let probe = super::plugin_api::KernelProbe::new(&self.kernel);
        let build = |queries: &[GatherQuery]| {
            build_router(
                state,
                &self.kernel,
                &probe,
                self.gather_routes,
                queries,
                &menus,
            )
        };
        let mut skips = (*state.plugin_route_skips()).clone();
        let mut sites = self.current.read().sites.clone();
        // The feeds of the shared audience and of every site not rebuilt
        // stand as they are: only a rebuilt site's own are planned again.
        let mut feeds = state.feed_audiences().clone_shallow();
        let mut rebuilt = Vec::new();
        for tenant in built.sites.keys().filter(|t| !prints.sites.contains_key(t)) {
            sites.remove(tenant);
            skips.sites.remove(tenant);
            feeds.sites.remove(tenant);
        }
        for (tenant, print) in &prints.sites {
            if built.sites.get(tenant) == Some(print) {
                continue;
            }
            let Some(queries) = audiences.sites.get(tenant) else {
                continue;
            };
            let (router, own_skips) = site_router(&build, *tenant, queries, &skips.shared)?;
            if own_skips.is_empty() {
                skips.sites.remove(tenant);
            } else {
                skips.sites.insert(*tenant, own_skips);
            }
            sites.insert(*tenant, router);
            feeds.sites.insert(*tenant, FeedAdverts::of(queries));
            rebuilt.push(*tenant);
        }
        state.set_feeds(feeds);
        state.set_plugin_route_skips(skips);
        state
            .live_route_builds()
            .record(false, &rebuilt, |site| sites.contains_key(site));
        // The old routers are dropped after the write lock is released.
        let old = std::mem::replace(&mut self.current.write().sites, sites);
        drop(old);
        tracing::debug!(sites = ?rebuilt, "rebuilt sites' own gather routes");
        Ok(())
    }

    /// The router for `tenant` (`None` outside a `host` scope): a reference
    /// count, no allocation.
    fn router_for(&self, tenant: Option<Uuid>) -> Router {
        self.current.read().for_tenant(tenant).clone()
    }
}

/// The kernel router's fallback: the live routes for the request's site,
/// then URL aliases. See the module docs.
pub async fn dispatch(live: Arc<LiveRoutes>, request: Request<Body>) -> Response {
    use tower::ServiceExt;
    let router = live.router_for(crate::tenant_scope::tenant());
    router
        .oneshot(request)
        .await
        .unwrap_or_else(|err| match err {})
}

/// Hashes of everything the live routes are built from: the catalogue's gathers,
/// the plugins' menu entries and the vocabulary owners, which every router
/// holds; and each site's own gathers, apart (outside `host` mode what the one
/// site serves is the first). Equal fingerprints build equal routers, so the
/// periodic reload rebuilds nothing when nothing changed.
fn fingerprints(state: &AppState) -> Prints {
    let (shared, sites) = routed_gathers(state.gather(), is_host_mode(state));
    Prints {
        shared: shared_fingerprint(state, prints_of(&shared)),
        sites: sites
            .iter()
            .map(|(site, own)| {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                prints_of(own).hash(&mut hasher);
                (*site, hasher.finish())
            })
            .collect(),
    }
}

/// Each of `queries` by id with its JSON, in id order.
fn prints_of(queries: &[GatherQuery]) -> Vec<(String, String)> {
    let mut prints: Vec<(String, String)> = queries
        .iter()
        .map(|query| {
            let json = serde_json::to_value(query)
                .map(|value| canonical(value).to_string())
                .unwrap_or_default();
            (query.query_id.clone(), json)
        })
        .collect();
    prints.sort();
    prints
}

/// The hash of the gathers `queries`, the plugins' menu entries and the
/// vocabulary owners: what every router holds.
fn shared_fingerprint(state: &AppState, queries: Vec<(String, String)>) -> u64 {
    let mut menus: Vec<String> = state
        .menu_registry()
        .all()
        .map(|menu| serde_json::to_string(menu).unwrap_or_default())
        .collect();
    menus.sort();
    let mut owners: Vec<(String, String)> =
        crate::content::owned_vocabulary::owners_of(state.plugin_runtime())
            .into_iter()
            .map(|owner| (owner.plugin, owner.decl.path))
            .collect();
    owners.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    queries.hash(&mut hasher);
    menus.hash(&mut hasher);
    owners.hash(&mut hasher);
    hasher.finish()
}

/// `value` with every object's keys in sorted order: a definition holds
/// `HashMap`s (its includes), which serialize in a different order on each
/// load, and the fingerprint must not change when the definition did not.
fn canonical(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(String, serde_json::Value)> =
                map.into_iter().map(|(k, v)| (k, canonical(v))).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            serde_json::Value::Object(entries.into_iter().collect())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(canonical).collect())
        }
        other => other,
    }
}

/// Count a build of every router of `set`.
fn record_full(state: &AppState, set: &RouteSet) {
    let built: Vec<Uuid> = set.sites.keys().copied().collect();
    state
        .live_route_builds()
        .record(true, &built, |site| set.sites.contains_key(site));
}

/// The router of `tenant`, of the gathers `queries` it serves, and the plugin
/// routes it skips beyond those every router skips (`shared_skips`): one site's
/// router, the same whether every router is built at once or only this one.
fn site_router<T>(
    build: &impl Fn(&[GatherQuery]) -> anyhow::Result<(T, Vec<super::plugin_api::SkippedRoute>)>,
    tenant: Uuid,
    queries: &[GatherQuery],
    shared_skips: &[super::plugin_api::SkippedRoute],
) -> anyhow::Result<(T, Vec<super::plugin_api::SkippedRoute>)> {
    let (router, skips) = build_tolerant(build, queries, &format!("site {tenant}"))?;
    let own_skips = skips
        .into_iter()
        .filter(|route| !shared_skips.contains(route))
        .collect();
    Ok((router, own_skips))
}

/// Build the router of `queries`. When their routes collide, each one whose
/// routes collide with those before it is left out and logged, so one gather
/// never takes down the routes of anything else: a site's own come first.
fn build_tolerant<T>(
    build: &impl Fn(&[GatherQuery]) -> anyhow::Result<T>,
    queries: &[GatherQuery],
    audience: &str,
) -> anyhow::Result<T> {
    if let Ok(router) = build(queries) {
        return Ok(router);
    }
    let mut kept = Vec::with_capacity(queries.len());
    // By halves: a site's owner can save one that collides, and each build
    // costs a whole router.
    let mut left: Vec<&[GatherQuery]> = vec![queries];
    while let Some(batch) = left.pop() {
        let before = kept.len();
        kept.extend_from_slice(batch);
        let Err(e) = build(&kept) else { continue };
        kept.truncate(before);
        if let [query] = batch {
            tracing::error!(
                query_id = %query.query_id,
                audience,
                error = %e,
                "not routing a gather whose routes collide with another's; change its paths"
            );
        } else {
            let (first, second) = batch.split_at(batch.len() / 2);
            left.push(second);
            left.push(first);
        }
    }
    build(&kept)
}

/// The catalogue's gathers and each site's own, as the live routes are built:
/// outside `host` mode there is one site, and the first is all it serves.
fn routed_gathers(
    gather: &crate::gather::GatherService,
    host_mode: bool,
) -> (Vec<GatherQuery>, BTreeMap<Uuid, Vec<GatherQuery>>) {
    let audiences = gather.audiences();
    if host_mode {
        (audiences.catalogue, audiences.sites)
    } else {
        let one = crate::models::tenant::DEFAULT_TENANT_ID;
        let own = audiences.sites.get(&one).map_or(&[][..], Vec::as_slice);
        (routed(&audiences.catalogue, own), BTreeMap::new())
    }
}

/// The gathers each router is built from.
struct Audiences {
    shared: Vec<GatherQuery>,
    sites: BTreeMap<Uuid, Vec<GatherQuery>>,
}

impl Audiences {
    fn of(gather: &crate::gather::GatherService, host_mode: bool) -> Self {
        let (shared, sites) = routed_gathers(gather, host_mode);
        let sites = sites
            .into_iter()
            .map(|(site, own)| (site, routed(&shared, &own)))
            .collect();
        Self { shared, sites }
    }
}

/// What a site with the gathers `own` routes: what it is served
/// ([`crate::gather::audience::served`]), a catalogue gather without an address
/// one of the site's own has. A save refuses that address; an upgrade that brings
/// a gather at it cannot, and the site's page stays.
fn routed(catalogue: &[GatherQuery], own: &[GatherQuery]) -> Vec<GatherQuery> {
    let taken: HashMap<String, &str> = own
        .iter()
        .flat_map(|query| {
            claimed_paths(query)
                .into_iter()
                .map(|path| (shape_of(&path), query.query_id.as_str()))
        })
        .collect();
    let mut queries: Vec<GatherQuery> = crate::gather::audience::served(catalogue, own)
        .into_iter()
        .cloned()
        .collect();
    for query in &mut queries[own.len()..] {
        let query_id = query.query_id.clone();
        let is_free = |path: &str| match taken.get(&shape_of(path)) {
            Some(holder) => {
                tracing::warn!(
                    query_id = %query_id,
                    path,
                    served_by = %holder,
                    "not routing a shipped gather at a path one of the site's own serves"
                );
                false
            }
            None => true,
        };
        query.display.routes.retain(|route| is_free(&route.path));
        let feed_is_free = super::feed::served_paths(query)
            .iter()
            .all(|path| is_free(path));
        if !feed_is_free {
            query.display.feed = None;
        }
    }
    queries
}

/// The paths `query` asks to be served at: its routes, its feeds and their
/// Atom paths.
pub(crate) fn claimed_paths(query: &GatherQuery) -> Vec<String> {
    let mut paths: Vec<String> = query
        .display
        .routes
        .iter()
        .map(|r| r.path.clone())
        .collect();
    paths.extend(super::feed::served_paths(query));
    paths
}

/// `path` with its parameters' names taken out: two paths of one shape are one
/// route.
pub(crate) fn shape_of(path: &str) -> String {
    let mut shape = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(at) = rest.find(['{', '}']) {
        shape.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = if rest.starts_with("{{") || rest.starts_with("}}") {
            shape.push_str(&rest[..2]);
            2
        } else if let Some(close) = rest.find('}').filter(|_| rest.starts_with('{')) {
            shape.push_str(if rest.starts_with("{*") { "{*}" } else { "{}" });
            close + 1
        } else {
            shape.push_str(&rest[..1]);
            1
        };
        rest = &rest[end..];
    }
    shape.push_str(rest);
    shape
}

/// Whether `state` resolves sites by host (`host` mode): where each site's
/// own gathers are served apart.
pub(crate) fn is_host_mode(state: &AppState) -> bool {
    matches!(
        state.runtime().tenant_resolution,
        crate::middleware::TenantResolution::Host
    )
}

/// The feeds one audience serves, for the pages it renders: the
/// autodiscovery links of every page and the plan a page with an argument
/// advertises from.
#[derive(Debug, Default)]
pub struct FeedAdverts {
    /// The `<link rel="alternate">` feeds every page advertises.
    pub links: Vec<super::feed::FeedLink>,
    /// Which feed serves which path.
    pub plan: super::feed::FeedPlan,
}

impl FeedAdverts {
    fn of(queries: &[GatherQuery]) -> Arc<Self> {
        let plan = super::feed::plan_feeds(queries);
        let links = super::feed::feed_links_in(&plan, queries);
        Arc::new(Self { links, plan })
    }
}

/// [`FeedAdverts`] for each audience the live routes serve (see the module
/// docs), from the same gathers as the routers.
#[derive(Debug, Default)]
pub struct FeedAudiences {
    shared: Arc<FeedAdverts>,
    sites: HashMap<Uuid, Arc<FeedAdverts>>,
}

impl FeedAudiences {
    /// The feeds of each audience of `gather`'s registry. In `host` mode no
    /// set mixes two sites' own gathers.
    pub fn from_gather(gather: &crate::gather::GatherService, host_mode: bool) -> Self {
        Self::of(&Audiences::of(gather, host_mode))
    }

    fn of(audiences: &Audiences) -> Self {
        Self {
            shared: FeedAdverts::of(&audiences.shared),
            sites: audiences
                .sites
                .iter()
                .map(|(tenant, queries)| (*tenant, FeedAdverts::of(queries)))
                .collect(),
        }
    }

    /// A copy sharing every audience's adverts, to replace some sites' in.
    fn clone_shallow(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            sites: self.sites.clone(),
        }
    }

    /// The feeds for `tenant` (`None` outside a `host` scope).
    pub fn for_tenant(&self, tenant: Option<Uuid>) -> Arc<FeedAdverts> {
        Arc::clone(
            tenant
                .and_then(|tenant| self.sites.get(&tenant))
                .unwrap_or(&self.shared),
        )
    }
}

fn build_set(
    state: &AppState,
    kernel: &Router,
    gather_routes: bool,
) -> anyhow::Result<(RouteSet, Prints)> {
    let fingerprint = fingerprints(state);
    let menus: Vec<_> = state.menu_registry().all().cloned().collect();
    let audiences = Audiences::of(state.gather(), is_host_mode(state));
    // Asked once per build which paths the kernel answers: a plugin route
    // there is skipped (`plugin_api::RouteChecks::kernel`).
    let probe = super::plugin_api::KernelProbe::new(kernel);
    let build = |queries: &[GatherQuery]| {
        build_router(state, kernel, &probe, gather_routes, queries, &menus)
    };
    let (shared_router, shared_skips) =
        build_tolerant(&build, &audiences.shared, "every site without its own")?;
    let mut sites = HashMap::with_capacity(audiences.sites.len());
    let mut site_skips = BTreeMap::new();
    for (tenant, queries) in &audiences.sites {
        let (router, own_skips) = site_router(&build, *tenant, queries, &shared_skips)?;
        if !own_skips.is_empty() {
            site_skips.insert(*tenant, own_skips);
        }
        sites.insert(*tenant, router);
    }
    // The pages advertise exactly the feeds these routers serve, and the
    // API document and a site's plugin enabling read what they skipped.
    state.set_feeds(FeedAudiences::of(&audiences));
    state.set_plugin_route_skips(PluginRouteSkips {
        shared: shared_skips,
        sites: site_skips,
    });
    Ok((
        RouteSet {
            shared: shared_router,
            sites,
        },
        fingerprint,
    ))
}

/// The plugin routes the live routes do not serve, with the reason, as
/// their last build found them: what `trovato plugin list` reports, what
/// `/api/openapi.json` leaves out, and what a site's plugin enabling does
/// not count as served (`plugin::site_plugins::enable_for_site`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginRouteSkips {
    /// Skipped network wide: beside the kernel's routes and the catalogue's
    /// gathers'.
    pub shared: Vec<super::plugin_api::SkippedRoute>,
    /// Skipped only on one site, beside a gather the site owns, by site id.
    pub sites: BTreeMap<Uuid, Vec<super::plugin_api::SkippedRoute>>,
}

impl PluginRouteSkips {
    /// Every plugin route not served on `site`'s host.
    pub fn on(&self, site: Uuid) -> Vec<super::plugin_api::SkippedRoute> {
        let mut skipped = self.shared.clone();
        skipped.extend(self.sites.get(&site).into_iter().flatten().cloned());
        skipped
    }
}

/// One audience's router: the live routes of `queries` and `menus`, falling
/// back to URL aliases, which forward to the kernel routes and then these;
/// and the plugin routes it skipped.
fn build_router(
    state: &AppState,
    kernel: &Router,
    probe: &super::plugin_api::KernelProbe,
    gather_routes: bool,
    queries: &[GatherQuery],
    menus: &[crate::menu::MenuDefinition],
) -> anyhow::Result<(Router, Vec<super::plugin_api::SkippedRoute>)> {
    // `Router::merge` panics on two routes at one path; turned into an error
    // here so a rebuild at run time keeps the routes it had. A plugin route
    // never makes it panic: one the kernel answers, or one axum refuses
    // beside the gather, feed and vocabulary routes, is skipped
    // (`plugin_api::build_plugin_routes`), so the error is only ever the
    // gathers' own overlap.
    #[allow(clippy::type_complexity)] // The three routers and the skips, named at once.
    let (gather, others, live, skipped): (
        Router<AppState>,
        Router<AppState>,
        Router<AppState>,
        Vec<super::plugin_api::SkippedRoute>,
    ) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (gather, beside) = non_plugin_routers(state, gather_routes, queries);
        let plugins = super::plugin_api::build_plugin_routes(
            menus,
            state.files().upload_body_limit(),
            &super::plugin_api::RouteChecks {
                kernel: Some(probe),
                beside: Some(gather.clone().merge(beside.clone())),
            },
        );
        let others = beside.merge(plugins.router);
        let live = gather.clone().merge(others.clone());
        (gather, others, live, plugins.skipped)
    }))
    .map_err(|panic| {
        let message = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_string()))
            .unwrap_or_else(|| "overlapping routes".to_string());
        anyhow::anyhow!("gather, feed and plugin routes overlap: {message}")
    })?;
    // Where an alias is forwarded: the kernel's routes, then these.
    let forwarded = Arc::new(
        kernel
            .clone()
            .fallback_service(with_live_route(live.clone()).with_state(state.clone())),
    );
    let alias_state = state.clone();
    let fallback_forwarded = Arc::clone(&forwarded);
    let routed: Router = with_live_route(live)
        .fallback(move |session: Session, request: Request<Body>| {
            let forwarded = Arc::clone(&fallback_forwarded);
            let state = alias_state.clone();
            async move {
                crate::middleware::path_alias_fallback(state, session, forwarded, request).await
            }
        })
        .with_state(state.clone());
    // Only a gather route with a parameter can hide an alias: with none, no
    // probe is built and no request is asked about.
    let parameterized = gather_routes
        && queries
            .iter()
            .flat_map(|query| &query.display.routes)
            .any(|route| has_parameter(&route.path));
    if !parameterized || !gather.has_routes() {
        return Ok((routed, skipped));
    }

    // An exact URL alias wins over a gather route with a parameter (B415a,
    // `middleware::path_alias::alias_before_gather_route`). Decided before
    // the request is routed, not in a layer on the gather routes: a routed
    // request carries the route's parameters (`year`), which axum adds to
    // those of any route it is forwarded to, so `/item/{id}` would see two.
    // A probe of the same routes, whose handlers never run, says whether a
    // parameterized gather route is the one that would answer.
    let probe = probe_router(gather, others, state);
    let state = state.clone();
    Ok((
        Router::new().fallback(move |session: Session, request: Request<Body>| {
            let probe = probe.clone();
            let routed = routed.clone();
            let forwarded = Arc::clone(&forwarded);
            let state = state.clone();
            async move {
                gather_route_precedence(&state, &session, probe, routed, &forwarded, request).await
            }
        }),
        skipped,
    ))
}

/// The live routes other than the plugins': the gather route aliases, and
/// the feeds with the owned vocabulary routes.
fn non_plugin_routers(
    state: &AppState,
    gather_routes: bool,
    queries: &[GatherQuery],
) -> (Router<AppState>, Router<AppState>) {
    let gather = if gather_routes {
        super::gather_routes::build_gather_route_router(queries)
    } else {
        Router::new()
    };
    let beside = Router::new()
        .merge(super::feed::build_feed_router(queries))
        .merge(super::owned_vocabulary::router(state));
    (gather, beside)
}

/// Whether the route template `path` has a parameter (`/trips/{year}`,
/// `/files/{*rest}`). A literal brace is written doubled (`{{`, `}}`) and is
/// no parameter.
fn has_parameter(path: &str) -> bool {
    path.replace("{{", "").replace("}}", "").contains('{')
}

/// Marks a probe's answer: the request would be served by a gather route
/// with a parameter.
#[derive(Debug, Clone, Copy)]
struct ParameterizedGatherRoute;

/// The live routes as a probe: a gather route with a parameter answers with
/// [`ParameterizedGatherRoute`] on its response, every other route with an
/// unmarked one, and no handler runs. axum picks the route exactly as it
/// does for the real routes (a fixed segment before a parameter), so the
/// probe says which kind of route would serve a path.
fn probe_router(gather: Router<AppState>, others: Router<AppState>, state: &AppState) -> Router {
    let gather = gather.route_layer(axum::middleware::from_fn(
        |request: Request<Body>, _next: axum::middleware::Next| async move {
            let parameterized = request
                .extensions()
                .get::<axum::extract::MatchedPath>()
                .is_some_and(|matched| has_parameter(matched.as_str()));
            let mut response = axum::http::StatusCode::NO_CONTENT.into_response();
            if parameterized {
                response.extensions_mut().insert(ParameterizedGatherRoute);
            }
            response
        },
    ));
    let others = if others.has_routes() {
        others.route_layer(axum::middleware::from_fn(
            |_request: Request<Body>, _next: axum::middleware::Next| async move {
                axum::http::StatusCode::NO_CONTENT.into_response()
            },
        ))
    } else {
        others
    };
    gather.merge(others).with_state(state.clone())
}

/// Serve `request` from `routed`, unless a gather route with a parameter
/// would answer it and an exact URL alias is at its path: then the alias's
/// target, from `forwarded` ([`crate::middleware::path_alias::alias_before_gather_route`]).
/// Only a `GET` or `HEAD` is probed, the only methods a gather route
/// answers.
async fn gather_route_precedence(
    state: &AppState,
    session: &Session,
    probe: Router,
    routed: Router,
    forwarded: &Arc<Router>,
    request: Request<Body>,
) -> Response {
    use tower::ServiceExt;
    let readable = matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    );
    let request = if readable
        && answers_with_gather_parameter(&probe, request.method(), request.uri()).await
    {
        match crate::middleware::path_alias::alias_before_gather_route(
            state, session, forwarded, request,
        )
        .await
        {
            Ok(response) => return response,
            Err(request) => request,
        }
    } else {
        request
    };
    routed
        .oneshot(request)
        .await
        .unwrap_or_else(|err| match err {})
}

/// Whether `probe` ([`probe_router`]) would serve `method` at `uri` from a
/// gather route with a parameter. Asked with the method and address alone.
fn answers_with_gather_parameter(
    probe: &Router,
    method: &axum::http::Method,
    uri: &axum::http::Uri,
) -> impl std::future::Future<Output = bool> + Send + 'static {
    use tower::ServiceExt;
    let asked = Request::builder()
        .method(method.clone())
        .uri(uri.clone())
        .body(Body::empty());
    let probe = probe.clone();
    async move {
        let Ok(asked) = asked else {
            return false;
        };
        probe.oneshot(asked).await.is_ok_and(|response| {
            response
                .extensions()
                .get::<ParameterizedGatherRoute>()
                .is_some()
        })
    }
}

/// `live` recording the route template a request matched
/// ([`record_live_route`]); a router with no routes as it is, since axum
/// refuses a route layer on one.
fn with_live_route(live: Router<AppState>) -> Router<AppState> {
    if live.has_routes() {
        live.route_layer(axum::middleware::from_fn(record_live_route))
    } else {
        live
    }
}

/// The route template a live route matched, put on its response: the request
/// metrics and trace span (`middleware::query_profiler`) run outside the
/// kernel router, where a live route is only its fallback.
#[derive(Debug, Clone)]
pub struct LiveRoute(pub axum::extract::MatchedPath);

async fn record_live_route(request: Request<Body>, next: axum::middleware::Next) -> Response {
    let matched = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .cloned();
    let mut response = next.run(request).await;
    if let Some(matched) = matched {
        response.extensions_mut().insert(LiveRoute(matched));
    }
    response
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{RouteBuildCounts, Uuid};

    #[test]
    fn build_counts_forget_a_site_with_no_router_of_its_own() {
        let counts = RouteBuildCounts::default();
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        counts.record(true, &[a, b], |_| true);
        counts.record(false, &[a], |site| *site == a);
        let snapshot = counts.snapshot();
        assert_eq!(snapshot.full, 1);
        assert_eq!(snapshot.site(a), 2);
        assert_eq!(snapshot.site(b), 0, "b has no router now");
        assert_eq!(snapshot.sites.len(), 1, "only the sites served are kept");
    }

    #[test]
    fn a_shape_has_no_parameter_names() {
        for (path, shape) in [
            ("/trips", "/trips"),
            ("/trips/{year}/{month}", "/trips/{}/{}"),
            ("/feed/{slug}.xml", "/feed/{}.xml"),
            ("/files/{*rest}", "/files/{*}"),
            ("/trips/{{literal}}/{year}", "/trips/{{literal}}/{}"),
            ("/odd/{open", "/odd/{open"),
            ("/odd}/{x}", "/odd}/{}"),
        ] {
            assert_eq!(super::shape_of(path), shape, "{path}");
        }
    }

    #[test]
    fn colliding_gathers_are_left_out_and_the_earlier_stay() {
        let query = |id: &str| crate::gather::GatherQuery {
            query_id: id.to_string(),
            ..Default::default()
        };
        let all: Vec<_> = ["a", "b", "c", "a2", "d", "b2"].map(query).to_vec();
        // Two whose ids begin with one letter collide.
        let build = |queries: &[crate::gather::GatherQuery]| {
            let mut first = std::collections::HashSet::new();
            for query in queries {
                anyhow::ensure!(first.insert(query.query_id.as_bytes()[0]), "a clash");
            }
            Ok(queries
                .iter()
                .map(|q| q.query_id.clone())
                .collect::<Vec<_>>())
        };
        let kept = super::build_tolerant(&build, &all, "a test").unwrap();
        assert_eq!(kept, ["a", "b", "c", "d"]);
    }

    #[test]
    fn a_route_has_a_parameter_unless_its_braces_are_literal() {
        assert!(super::has_parameter("/trips/{year}"));
        assert!(super::has_parameter("/trips/{year}/{month}"));
        assert!(super::has_parameter("/files/{*rest}"));
        assert!(!super::has_parameter("/trips"));
        assert!(!super::has_parameter("/trips/{{literal}}"));
        assert!(super::has_parameter("/trips/{{literal}}/{year}"));
    }
}
