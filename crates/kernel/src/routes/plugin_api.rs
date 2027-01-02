//! Plugin-served HTTP requests (**G-NO-PLUGIN-HTTP**, K1 fix 1).
//!
//! # The gap this closes
//!
//! Before `KERNEL_API_VERSION (0,99)` there was **no surface in Trovato through
//! which a plugin served a request**, and therefore no way for an authenticated
//! user to write a plugin-owned table. Every candidate closed for a different
//! reason, which is why it read as an absence rather than a decision:
//!
//! - `tap_menu` looked like routing and was not. The SDK's `MenuDefinition`
//!   carried a `callback` field; the kernel's did not, so it was dropped on
//!   deserialize. A plugin author reading the SDK believed they had registered
//!   a handler.
//! - The form taps were unreachable: `FormService` is constructed and exposed
//!   on `AppState`, and no route calls `build` or `process`.
//! - `tap_form_ajax` had a route and was closed three times over: `require_admin`,
//!   `RequestState::without_services` (so a dispatched tap had no DB handle),
//!   and a `form_state_cache` lookup nothing ever writes.
//! - `public_functions` + `invoke` is plugin-to-plugin only.
//! - Record-type admin is list and view only.
//!
//! # What this module does
//!
//! At startup [`build_plugin_api_router`] walks the menu registry and registers
//! an axum route for every entry with `handler_type = "route"` and a non-empty
//! `callback`. A matching request is authorized against the entry's
//! `permission`, then dispatched to the **owning plugin's** `tap_page` with a
//! live services handle and the authenticated user, so the tap can write.
//!
//! Plugins may declare the same route shape (BG53): one route is registered
//! per method and shape, and it chooses the plugin per request, the one the
//! request's site runs (see [`build_plugin_routes`]). No route a plugin
//! declares can make the build panic.
//!
//! # Security posture
//!
//! - **Permission.** The menu entry's `permission` field is the gate, checked
//!   before dispatch. Empty means public — the same convention the rest of the
//!   registry uses. An anonymous caller who fails the check gets 403, never a
//!   dispatch, so a plugin cannot be reached by someone the site did not
//!   authorize.
//! - **CSRF / bearer (G-CSRF-NO-BEARER-BYPASS, recorded in `M3-DESIGN.md`).**
//!   A state-changing method requires a CSRF token **unless the request was
//!   authenticated by an `Authorization: Bearer` API token**. The reasoning is
//!   the threat model, not convenience: CSRF exists because a browser attaches
//!   cookies to a cross-site request by itself, so a cookie-authenticated write
//!   can be forged by any page the victim visits. A bearer token is never
//!   attached automatically by any browser — an attacker's page cannot make the
//!   victim's browser send it — so a bearer-authenticated request has no CSRF
//!   exposure to protect against. The exemption is keyed on the
//!   [`ApiTokenAuth`] marker the token middleware sets *only when the token
//!   actually authenticated the request*: when a session cookie identified the
//!   user, the bearer header was ignored and CSRF still applies. This is what
//!   lets a token client (the Argus iOS series) write without a
//!   session-establishing round-trip.
//! - **Forms without JavaScript.** The token is read from the `X-CSRF-Token`
//!   header or from a `_token` field in a form-urlencoded body, and the plugin
//!   is handed a stand in for a token in [`ApiRequest::csrf_token`] to render
//!   into a hidden input. A plain HTML `<form>` cannot set a header, so before
//!   both halves existed a plugin-served form was refused with 403 whatever it
//!   rendered, and a public-facing plugin needed JavaScript to post anything.
//!   The verification is the same one every kernel form uses: single-use,
//!   session-bound, and an hour long.
//! - **Forms (B83b).** A plugin that takes input describes its form in
//!   [`ApiResponse::form`] instead of writing one. The kernel builds it with
//!   `FormService::build` (token, `tap_form_alter`, saved state naming the
//!   plugin, the visitor, its required inputs and the request that served
//!   it), draws it with the site's form templates after the body, and checks
//!   a form-urlencoded POST carrying its `_form_build_id` with
//!   `FormService::process` before the plugin hears of it. That post skips
//!   the generic token gate below, because `process` verifies the same
//!   single-use `_token`. A passing submission reaches the callback with
//!   [`ApiRequest::form_values`] and is followed by `tap_form_submit`; a
//!   failing one is answered by the kernel with the serving page again, the
//!   form showing the errors and what was typed. A form id must start with
//!   the plugin's name, so a plugin cannot serve or accept another's form.
//! - **Response.** A plugin's `status`, `body` and `content_type` are served as
//!   given, with an out-of-range status served as 500 and the content type
//!   validated as a header value. The kernel does **not** sanitize a plugin's
//!   response body — a plugin that emits HTML is responsible for escaping it,
//!   the same contract view taps have — and `content_type` defaults to
//!   `application/json` for that reason.
//! - **Headers and redirects (B489).** A route is handed only the request
//!   headers it declares, never `cookie`, `authorization` or
//!   `proxy-authorization`; a response sets only the headers on
//!   `PLUGIN_RESPONSE_HEADERS`; a redirect goes only to a path on this site,
//!   an `https://` URL, or an `http://` URL when the site's own URL is
//!   `http://`, and anything else is served as 500.
//! - **Body size.** Capped at [`MAX_REQUEST_BODY`] — [`trovato_sdk::abi::
//!   PLUGIN_IO_MAX_BYTES`], the one ceiling the whole tap/route memory
//!   protocol shares (B181) — because the body crosses the WASM boundary
//!   through that same channel. Axum refuses a `Bytes` body over 2 MB by
//!   default, below this cap, so the router raises its limit explicitly
//!   ([`build_plugin_api_router`]) rather than silently capping every plugin
//!   route at the framework default. A `multipart/form-data` request is the
//!   one exception (**G-FILE-NO-HOST-API**, BL-107): the kernel parses it
//!   itself, stores each file part through [`crate::file::FileService`] — the
//!   same size limit, MIME allowlist and magic-byte check `/file/upload` gets —
//!   and hands the plugin [`ApiRequest::files`], a list of ids and metadata, in
//!   place of the bytes. No file's bytes cross the WASM boundary; the overall
//!   request is capped at the upload ceiling plus the multipart overhead ([`crate::file::FileService::upload_body_limit`]) by the router's
//!   own body limit, same as a direct upload. The request's other fields still
//!   reach the plugin, re-encoded as a JSON object in [`ApiRequest::body`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    Extension, Router,
    extract::{DefaultBodyLimit, FromRequest, Multipart, OriginalUri, Path, Query, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{MethodFilter, MethodRouter, on},
};
use rand::RngCore;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{ElementType, Form, FormElement, FormState, ProcessError, ValidationError};
use crate::menu::MenuDefinition;
use crate::middleware::api_token::ApiTokenAuth;
use crate::middleware::language::ResolvedLanguage;
use crate::state::AppState;
use crate::tap::RequestState;
use trovato_sdk::types::{ApiRequest, ApiResponse, UploadedFile};

/// Largest request body handed to a plugin, in bytes.
///
/// The body crosses the WASM boundary through the tap I/O buffer, so an
/// unbounded body is a self-inflicted truncation bug. Equal to
/// [`trovato_sdk::abi::PLUGIN_IO_MAX_BYTES`] (B181) rather than an
/// independent number: it is the same channel `tap_page`'s request and
/// response travel over, and a plugin author should not have to remember a
/// different ceiling for each end of one call.
pub const MAX_REQUEST_BODY: usize = trovato_sdk::abi::PLUGIN_IO_MAX_BYTES;

/// The `handler_type` value that marks a menu entry as plugin-served.
const API_HANDLER_TYPE: &str = "route";

/// Request headers never handed to a plugin, whatever its route declares:
/// the visitor's session and credentials.
const NEVER_FORWARDED: [&str; 3] = ["cookie", "authorization", "proxy-authorization"];

/// How many request headers one route may declare.
const MAX_REQUEST_HEADERS: usize = 16;

/// The response headers a plugin may set; every other name is ignored.
const PLUGIN_RESPONSE_HEADERS: [&str; 10] = [
    "cache-control",
    "content-disposition",
    "content-language",
    "etag",
    "expires",
    "last-modified",
    "link",
    "retry-after",
    "vary",
    "x-robots-tag",
];

/// Menu entries that name a callback the kernel will never dispatch to.
///
/// A `callback` is only ever called when `handler_type` is `"route"`
/// ([`build_plugin_api_router`]). A page-style entry with a callback is therefore
/// a declaration with no consumer: the path 404s, and the plugin's handler
/// function becomes dead code — usually wearing an `#[allow(dead_code)]` comment
/// claiming a route callback calls it at runtime.
///
/// Two shipped plugins were dead exactly this way, `trovato_feeds` and
/// `trovato_scolta`, and nothing said so at any point: not at build time, not at
/// plugin load, not at the first request. This is what says so, logged once at
/// startup.
///
/// Returned as pairs rather than logged here so the rule can be tested directly.
pub fn unreachable_callbacks(menus: &[MenuDefinition]) -> Vec<(String, String)> {
    menus
        .iter()
        .filter(|menu| menu.handler_type != API_HANDLER_TYPE && !menu.callback.trim().is_empty())
        .map(|menu| (menu.plugin.clone(), menu.path.clone()))
        .collect()
}

/// Log every menu entry whose callback the kernel will never reach.
///
/// Called once at startup, next to router construction.
pub fn warn_unreachable_callbacks(menus: &[MenuDefinition]) {
    for (plugin, path) in unreachable_callbacks(menus) {
        tracing::warn!(
            plugin = %plugin,
            path = %path,
            "menu entry declares a callback but handler_type is not \"route\"; \
             the kernel will never dispatch it and this path will 404"
        );
    }
}

/// Build a router serving every plugin page route (`handler_type = "route"`).
///
/// [`build_plugin_routes`] with nothing beside the plugins' own routes to
/// check against: what a test of the plugin routes alone builds.
pub fn build_plugin_api_router(
    menus: &[MenuDefinition],
    upload_body_limit: usize,
) -> Router<AppState> {
    build_plugin_routes(menus, upload_body_limit, &RouteChecks::default()).router
}

/// What a plugin route is checked against besides the other plugin routes.
#[derive(Default)]
pub struct RouteChecks<'a> {
    /// The kernel's own routes. A plugin route at a path they answer is
    /// skipped: the plugin routes are only reached when the kernel's routes
    /// match nothing, so it could never be served.
    pub kernel: Option<&'a KernelProbe>,
    /// The routes the plugin routes are merged with (gather routes, feeds
    /// and owned vocabulary routes). A plugin route axum refuses beside them
    /// is skipped, so the merge cannot panic.
    pub beside: Option<Router<AppState>>,
}

/// The plugin routes the router serves, and the ones it skipped.
pub struct PluginRoutes {
    /// One route per route shape, each choosing its plugin per request.
    pub router: Router<AppState>,
    /// Every entry not served, with the reason.
    pub skipped: Vec<SkippedRoute>,
}

/// A plugin route the router does not serve, and why.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SkippedRoute {
    /// The plugin that declared it.
    pub plugin: String,
    /// The method as declared.
    pub method: String,
    /// The path as declared.
    pub path: String,
    /// Why it is not served.
    pub reason: String,
}

/// Why a route at a kernel path is skipped.
const KERNEL_PATH: &str = "the kernel serves this path";
/// Why a route under the kernel's account prefix is skipped.
const ACCOUNT_PATH: &str = "the kernel reserves /user for its account routes";
/// Why a route whose first segment is a parameter is skipped.
const LEADING_PARAMETER: &str =
    "the path starts with a parameter, which would match the kernel's reserved prefixes";
/// Why a route under another kernel reserved prefix is skipped.
const RESERVED_PATH: &str = "the path is under a kernel reserved prefix and not under a segment \
     naming the plugin";

/// The paths under a kernel reserved prefix that the in tree plugins served
/// before B364 and whose segment does not name the plugin: `(plugin, path
/// prefix)`. Each plugin keeps these and nothing else; every other plugin
/// path under a reserved prefix has to sit under a segment naming its plugin
/// ([`names_plugin`]). The inventory is in the B364 pull request.
pub(crate) const RESERVED_GRANTS: &[(&str, &str)] = &[
    (crate::plugin::names::BOOK, "/admin/structure/books"),
    (crate::plugin::names::GROUPS, "/admin/structure/group-types"),
    (
        crate::plugin::names::OIDC_LOGIN,
        "/admin/config/external-login",
    ),
    (crate::plugin::names::TEST_PLUGIN_API, "/admin/tpa"),
];

/// Why a route named for a shipped plugin is skipped.
const SHIPPED_PATH: &str = "the path is named for a plugin that ships with Trovato and runs here";

/// Whether a segment of `path` names `plugin` only as the short name of a
/// shipped plugin in `menus` (`locale` for `trovato_locale`): under a kernel
/// reserved prefix the path is then the shipped plugin's.
fn names_shipped_plugin(menus: &[MenuDefinition], plugin: &str, path: &str) -> bool {
    use crate::plugin::names;
    !names::is_bundled_only(plugin)
        && crate::services::reserved_path::is_reserved_path(path)
        && menus.iter().any(|menu| {
            names::BUNDLED_PREFIXES
                .iter()
                .any(|prefix| menu.plugin.strip_prefix(prefix) == Some(plugin))
        })
}

/// Whether `path` (declared or axum syntax) is `prefix` or below it.
fn under(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether a segment of `path` names `plugin`: its name, or its name without
/// a `trovato_` or `test_` prefix, with `_` or `-` between words
/// (`/admin/config/content/doc-ingest` names `trovato_doc_ingest`).
fn names_plugin(plugin: &str, path: &str) -> bool {
    let short = plugin
        .strip_prefix("trovato_")
        .or_else(|| plugin.strip_prefix("test_"))
        .unwrap_or(plugin);
    path.split('/').any(|segment| {
        let segment = segment.replace('-', "_");
        !segment.is_empty() && (segment == plugin || segment == short)
    })
}

/// Why `menu`'s route at `path` may not be served because the path is the
/// kernel's (B364), or `None` when it may.
///
/// Nothing under `/user` is a plugin's: the kernel's account routes live
/// there. Under another prefix [`crate::services::reserved_path`] reserves
/// (`/admin`, `/api` and the rest), a plugin path is served only under a
/// segment naming the plugin, or when [`RESERVED_GRANTS`] grants it. The
/// segments of a granted prefix are the grantee's: they name no other plugin
/// (`books` does not get `/admin/structure/books`). A path
/// the kernel itself serves is skipped before this, by the kernel probe.
fn reserved_reason(menu: &MenuDefinition, path: &str) -> Option<&'static str> {
    // `/{section}/x` matches `/user/x` and `/admin/x` as well as a free path,
    // so no plugin route starts with a parameter.
    if matches!(
        path.split('/').nth(1).map(segment),
        Some(Segment::Param(_) | Segment::CatchAll(_))
    ) {
        return Some(LEADING_PARAMETER);
    }
    if under(path, "/user") {
        return Some(ACCOUNT_PATH);
    }
    if !crate::services::reserved_path::is_reserved_path(path) {
        return None;
    }
    let grant = RESERVED_GRANTS
        .iter()
        .find(|(_, prefix)| under(path, prefix));
    let own = match grant {
        Some((plugin, _)) if *plugin == menu.plugin => true,
        Some((_, prefix)) => {
            names_plugin(&menu.plugin, path.strip_prefix(prefix).unwrap_or_default())
        }
        None => names_plugin(&menu.plugin, path),
    };
    if own { None } else { Some(RESERVED_PATH) }
}

/// Why a route axum refuses beside the gather, feed and vocabulary routes is
/// skipped.
const BESIDE_PATH: &str = "a gather, feed or owned vocabulary route conflicts with this path";
/// Why a route axum refuses beside the other plugin routes is skipped.
const REFUSED_PATH: &str =
    "the router refuses this path (it is malformed or conflicts with another plugin route)";

/// Build a router serving every plugin page route (`handler_type = "route"`),
/// and report what it skipped.
///
/// Called whenever the live routes are built (`routes::live`), after
/// `tap_menu` has populated the registry.
///
/// Plugins may declare the same route shape (BG53): `/group/:id` from one and
/// `/group/:slug` from another are one route to axum, which panics when asked
/// to register both. [`served_api_entries`] groups them, this registers one
/// route per shape, and the route picks the plugin per request
/// (`SharedRoute::choose`): the one that runs on the request's site, and
/// off a site the first in registry order (plugin weight, then name). Each
/// plugin is handed the parameters under the names it declared.
///
/// Entries are skipped, with a warning logged once per process, when they are
/// unusable rather than merely absent: no `callback`, a path that is not
/// absolute, an unsupported method, a second entry of one plugin for a method
/// and shape it already declared, a path the kernel serves under any method,
/// a path under `/user` or under another kernel reserved prefix that is not
/// the plugin's (`reserved_reason`, B364), or a path axum refuses (malformed, or conflicting with a route already registered). No
/// plugin input can make this panic: every registration is tried on a copy
/// of the router first, and one axum refuses is skipped.
pub fn build_plugin_routes(
    menus: &[MenuDefinition],
    upload_body_limit: usize,
    checks: &RouteChecks<'_>,
) -> PluginRoutes {
    let mut router: Router<AppState> = Router::new();
    let mut beside = checks.beside.clone();
    let (served, skipped) = served_api_entries(menus);
    let mut report: Vec<SkippedRoute> = skipped
        .into_iter()
        .map(|(menu, reason)| {
            // A path the kernel serves says so, whatever else refused it.
            let reserved = [ACCOUNT_PATH, RESERVED_PATH, LEADING_PARAMETER].contains(&reason);
            let reason = if reserved
                && checks
                    .kernel
                    .is_some_and(|kernel| kernel.claims_path(&to_axum_path(&menu.path)))
            {
                KERNEL_PATH
            } else {
                reason
            };
            skipped_route(menu, reason)
        })
        .collect();

    // One axum route per registered path, holding every method served there,
    // in the order the paths were first declared.
    let mut by_path: Vec<Vec<ServedApi<'_>>> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for entry in served {
        match at.get(&entry.path) {
            Some(&i) => by_path[i].push(entry),
            None => {
                at.insert(entry.path.clone(), by_path.len());
                by_path.push(vec![entry]);
            }
        }
    }

    for entries in by_path {
        // A path the kernel serves under any method is the kernel's, so no
        // plugin answers it under another (B364). A gather at this path under
        // one method leaves the others served.
        let mut kept = Vec::with_capacity(entries.len());
        let mut next_beside = beside.clone();
        for entry in entries {
            if checks
                .kernel
                .is_some_and(|kernel| kernel.claims_path(&entry.path))
            {
                report.extend(entry.entries.iter().map(|m| skipped_route(m, KERNEL_PATH)));
                continue;
            }
            if let Some(current) = &next_beside {
                let stand_in = with_method(None, &entry.method, || async { StatusCode::NOT_FOUND });
                match try_route(current, |router| router.route(&entry.path, stand_in)) {
                    Some(next) => next_beside = Some(next),
                    None => {
                        report.extend(entry.entries.iter().map(|m| skipped_route(m, BESIDE_PATH)));
                        continue;
                    }
                }
            }
            kept.push(entry);
        }

        let mut real: Option<MethodRouter<AppState>> = None;
        for entry in &kept {
            let shared = Arc::new(SharedRoute::new(entry));
            // Choose the plugin, hand it the parameters under its own names,
            // and serve.
            let handler = move |state: State<AppState>,
                                session: Session,
                                bearer: Option<Extension<ApiTokenAuth>>,
                                language: Option<Extension<ResolvedLanguage>>,
                                headers: HeaderMap,
                                uri: OriginalUri,
                                method: Method,
                                Path(params): Path<HashMap<String, String>>,
                                query: Query<HashMap<String, String>>,
                                http_request: Request| {
                let shared = Arc::clone(&shared);
                async move {
                    let chosen = shared.choose(&state.0);
                    let params = chosen.handed(params);
                    serve(
                        Arc::clone(&chosen.menu),
                        state,
                        session,
                        bearer,
                        language,
                        headers,
                        uri,
                        method,
                        Path(params),
                        query,
                        http_request,
                    )
                    .await
                }
            };
            real = Some(with_method(real, &entry.method, handler));
            tracing::debug!(
                plugins = %entry.entries.iter().map(|m| m.plugin.as_str()).collect::<Vec<_>>().join(", "),
                path = %entry.path,
                method = %entry.method,
                "registered plugin route"
            );
        }
        let (Some(real), Some(entry)) = (real, kept.first()) else {
            continue;
        };

        // Every entry kept here has this path.
        match try_route(&router, |router| router.route(&entry.path, real)) {
            Some(with_route) => {
                router = with_route;
                beside = next_beside;
            }
            None => report.extend(
                kept.iter()
                    .flat_map(|entry| &entry.entries)
                    .map(|m| skipped_route(m, REFUSED_PATH)),
            ),
        }
    }

    for skipped in &report {
        warn_skipped_once(skipped);
    }

    // Axum refuses a body over its 2 MB framework default before any handler
    // runs, whatever this module checks later, so the ceiling is raised here
    // to admit both cases `serve` handles: a body up to `MAX_REQUEST_BODY`
    // (B181), and a `multipart/form-data` upload up to the upload body limit,
    // the number `/file/upload` is layered with. Neither is loosened: `serve`
    // still enforces `MAX_REQUEST_BODY` on a non-multipart body and
    // the upload body limit on a multipart one, after this layer admits it.
    PluginRoutes {
        router: router.layer(DefaultBodyLimit::max(
            MAX_REQUEST_BODY.max(upload_body_limit),
        )),
        skipped: report,
    }
}

fn skipped_route(menu: &MenuDefinition, reason: &str) -> SkippedRoute {
    SkippedRoute {
        plugin: menu.plugin.clone(),
        method: menu.method.to_ascii_uppercase(),
        path: menu.path.clone(),
        reason: reason.to_string(),
    }
}

/// Log a skipped route once per process: the live routes are rebuilt for
/// every site that owns a gather and on every change, and the reason does
/// not change between builds.
fn warn_skipped_once(skipped: &SkippedRoute) {
    static WARNED: std::sync::LazyLock<parking_lot::Mutex<HashSet<SkippedRoute>>> =
        std::sync::LazyLock::new(Default::default);
    if WARNED.lock().insert(skipped.clone()) {
        tracing::warn!(
            plugin = %skipped.plugin,
            path = %skipped.path,
            method = %skipped.method,
            "skipping plugin route: {}",
            skipped.reason
        );
    }
}

/// `add` applied to a copy of `router`, or `None` when axum refuses the
/// route it adds (a malformed path, or one conflicting with a route already
/// there): axum says so by panicking, and the panic is contained here, on
/// the copy, so the router passed in is left as it was.
fn try_route(
    router: &Router<AppState>,
    add: impl FnOnce(Router<AppState>) -> Router<AppState>,
) -> Option<Router<AppState>> {
    let copy = router.clone();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || add(copy))).ok()
}

/// `existing` with `handler` added for `method`, one of the four
/// [`served_api_entries`] admits (anything else is taken as `DELETE`, the
/// last of them).
fn with_method<H, T>(
    existing: Option<MethodRouter<AppState>>,
    method: &str,
    handler: H,
) -> MethodRouter<AppState>
where
    H: axum::handler::Handler<T, AppState>,
    T: 'static,
{
    let filter = match method {
        "GET" => MethodFilter::GET,
        "POST" => MethodFilter::POST,
        "PUT" => MethodFilter::PUT,
        _ => MethodFilter::DELETE,
    };
    match existing {
        Some(router) => router.on(filter, handler),
        None => on(filter, handler),
    }
}

/// One plugin's entry on a shared route.
struct Candidate {
    /// The entry, its request headers normalized.
    menu: Arc<MenuDefinition>,
    /// (registered name, declared name) for each path parameter, when the
    /// plugin declared names other than the route was registered with; empty
    /// when they are the same.
    renames: Vec<(String, String)>,
}

impl Candidate {
    fn new(menu: &MenuDefinition, registered_path: &str) -> Self {
        let mut menu = menu.clone();
        let (declared, refused) = declared_request_headers(&menu.request_headers);
        for (name, reason) in refused {
            tracing::warn!(
                plugin = %menu.plugin,
                path = %menu.path,
                header = %name,
                "refusing a request header the route declares: {reason}"
            );
        }
        menu.request_headers = declared;
        let own_path = to_axum_path(&menu.path);
        let registered = param_names(registered_path);
        let own = param_names(&own_path);
        let renames = if registered == own {
            Vec::new()
        } else {
            registered
                .into_iter()
                .zip(own)
                .map(|(r, d)| (r.to_string(), d.to_string()))
                .collect()
        };
        Self {
            menu: Arc::new(menu),
            renames,
        }
    }

    /// The route's parameters under the names this plugin declared, each
    /// value moved, not copied.
    fn handed(&self, mut params: HashMap<String, String>) -> HashMap<String, String> {
        if self.renames.is_empty() {
            return params;
        }
        self.renames
            .iter()
            .filter_map(|(registered, declared)| {
                params
                    .remove(registered)
                    .map(|value| (declared.clone(), value))
            })
            .collect()
    }
}

/// The plugins' entries for one method and route shape: usually one; more
/// when plugins share the shape (BG53).
struct SharedRoute {
    /// `GET /group/{}`, for the warning.
    shape: String,
    /// The first in registry order (plugin weight, then name).
    first: Candidate,
    /// The others, in the same order.
    rest: Vec<Candidate>,
}

impl SharedRoute {
    fn new(entry: &ServedApi<'_>) -> Self {
        let mut candidates = entry
            .entries
            .iter()
            .map(|menu| Candidate::new(menu, &entry.path));
        let first = candidates
            .next()
            .unwrap_or_else(|| Candidate::new(entry.menu, &entry.path));
        Self {
            shape: format!("{} {}", entry.method, entry.shape),
            first,
            rest: candidates.collect(),
        }
    }

    /// The plugin that serves this request: the first, in registry order,
    /// enabled in the current scope (on a site's own host, the one the site
    /// runs). With none, the first enabled network wide, so `serve` answers
    /// with the site's not found page, or the first, which `serve` answers
    /// with a plain 404. A route with one plugin reads nothing.
    ///
    /// When two run on the request's site the first serves, and a warning
    /// naming both, the shape and the site is logged once per process per
    /// site and shape.
    fn choose(&self, state: &AppState) -> &Candidate {
        if self.rest.is_empty() {
            return &self.first;
        }
        let all = || std::iter::once(&self.first).chain(&self.rest);
        let mut enabled = all().filter(|c| state.is_plugin_enabled(&c.menu.plugin));
        let Some(chosen) = enabled.next() else {
            return all()
                .find(|c| state.is_network_enabled(&c.menu.plugin))
                .unwrap_or(&self.first);
        };
        if let Some(site) = crate::tenant_scope::site_host_tenant()
            && let Some(also) = enabled.next()
        {
            warn_shared_once(site, &self.shape, &chosen.menu.plugin, &also.menu.plugin);
        }
        chosen
    }
}

/// Whether this is the first time this process meets two plugins of
/// `shape` both running on `site`. Every request to such a site asks, so a
/// repeat takes only a read lock and allocates nothing.
fn first_shared_on(site: uuid::Uuid, shape: &str) -> bool {
    static WARNED: std::sync::LazyLock<parking_lot::RwLock<HashMap<String, HashSet<uuid::Uuid>>>> =
        std::sync::LazyLock::new(Default::default);
    if WARNED
        .read()
        .get(shape)
        .is_some_and(|sites| sites.contains(&site))
    {
        return false;
    }
    WARNED
        .write()
        .entry(shape.to_string())
        .or_default()
        .insert(site)
}

/// Log, once per process per site and shape, that two plugins sharing a
/// route shape both run on one site.
fn warn_shared_once(site: uuid::Uuid, shape: &str, serving: &str, also: &str) {
    if first_shared_on(site, shape) {
        tracing::warn!(
            site = %site,
            shape = %shape,
            serving = %serving,
            also = %also,
            "two plugins that declare one route shape both run on this site; the first by \
             weight, then name, serves it. Disable one of them on the site."
        );
    }
}

/// The kernel's own routes, asked which paths they answer without running a
/// handler: each route is wrapped in a layer that answers at once, so a probe
/// never reaches a handler or a middleware.
#[derive(Clone)]
pub struct KernelProbe(Option<Router>);

/// Set on a probe's answer by a route's stand in.
#[derive(Clone, Copy)]
struct ProbeHit;

/// What a kernel route answers a probe with, before anything of its own runs.
async fn probe_hit(_request: Request, _next: axum::middleware::Next) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.extensions_mut().insert(ProbeHit);
    response
}

impl KernelProbe {
    /// A probe of `kernel`, the kernel's routes with their state applied.
    pub fn new(kernel: &Router) -> Self {
        if !kernel.has_routes() {
            return Self(None);
        }
        Self(Some(
            kernel
                .clone()
                .route_layer(axum::middleware::from_fn(probe_hit)),
        ))
    }

    /// Whether the kernel answers `method` at `path` (axum syntax), with a
    /// route of its own or with 405 for a path it serves under another method:
    /// either way a plugin route there is never reached, since the plugin
    /// routes are the kernel router's fallback. Each parameter is probed with
    /// one sample value, so a kernel route of the same shape (or a catch all
    /// over it) answers; a literal kernel route beside a plugin parameter
    /// (`/user/login` beside `/user/{name}`) does not. A catch all is probed
    /// with one segment and with several, and is the kernel's only when both
    /// are: a kernel `/item/{id}` takes `/item/a` from a plugin's
    /// `/item/{*rest}`, never `/item/a/b`.
    pub fn claims(&self, method: &str, path: &str) -> bool {
        let Some(router) = &self.0 else {
            return false;
        };
        let sample = |rest: &'static str| -> String {
            path.split('/')
                .map(|raw| match segment(raw) {
                    Segment::Literal(literal) => literal,
                    Segment::Param(_) => "trovato-route-probe",
                    Segment::CatchAll(_) => rest,
                })
                .collect::<Vec<_>>()
                .join("/")
        };
        let short = sample("trovato-route-probe");
        if !Self::answers(router, method, &short) {
            return false;
        }
        let long = sample("trovato-route-probe/a/b/c/d/e/f/g");
        long == short || Self::answers(router, method, &long)
    }

    /// Whether the kernel serves `path` (axum syntax) under any method
    /// (B364). A plugin route there is skipped whatever its own method: a
    /// plugin must not answer, say, `DELETE /user/login` because the kernel
    /// serves only `GET` and `POST` there.
    pub fn claims_path(&self, path: &str) -> bool {
        ["GET", "POST", "PUT", "PATCH", "DELETE"]
            .iter()
            .any(|method| self.claims(method, path))
    }

    /// Whether `router` answers `method` at the concrete path `sample`.
    fn answers(router: &Router, method: &str, sample: &str) -> bool {
        use std::future::Future;
        let Ok(request) = axum::http::Request::builder()
            .method(method)
            .uri(sample)
            .body(axum::body::Body::empty())
        else {
            return false;
        };
        let call = tower::ServiceExt::oneshot(router.clone(), request);
        let mut call = std::pin::pin!(call);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match call.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(Ok(response)) => {
                response.extensions().get::<ProbeHit>().is_some()
                    || response.status() == StatusCode::METHOD_NOT_ALLOWED
            }
            std::task::Poll::Ready(Err(never)) => match never {},
            // Only a route's own middleware can keep a probe waiting (a 405
            // runs the method router's layers): the path is the kernel's.
            std::task::Poll::Pending => true,
        }
    }
}

/// A plugin `route` menu entry the kernel serves, with its method upper-cased
/// and its path in axum's (and OpenAPI's) `{name}` syntax, and every other
/// plugin's entry of the same method and route shape.
pub struct ServedApi<'a> {
    /// The menu entry that serves off a site: the first of [`Self::entries`].
    pub menu: &'a MenuDefinition,
    /// `GET`, `POST`, `PUT` or `DELETE`.
    pub method: String,
    /// The route path as registered, `/x/{id}` for a declared `/x/:id`. When
    /// plugins name a parameter differently, the name is the first
    /// registered at that place in the path.
    pub path: String,
    /// The route shape, every parameter `{}` and every catch all `{*}`.
    pub shape: String,
    /// Every plugin's entry of this method and shape, in registry order
    /// (plugin weight, then name), one per plugin.
    pub entries: Vec<&'a MenuDefinition>,
}

/// Which `route` menu entries the kernel serves, and why it skips the rest.
///
/// The one rule both the router ([`build_plugin_routes`]) and the OpenAPI
/// document read, so the document lists each method and route shape once.
/// The router then skips the groups the kernel, a gather or axum leaves no
/// room for, and the document leaves out what the server's last build
/// skipped ([`not_routed`]). An entry is skipped here when it names no
/// callback, its path is not absolute, its method is not one of the four the
/// router mounts, its path is malformed (an empty or stray brace), or its
/// plugin already declared the method and shape. Entries of different plugins with one method and shape
/// (`/group/:id`, `/group/:slug`) are grouped in one [`ServedApi`], whose
/// route chooses between them per request. Entries that are not `route`
/// entries are neither served nor reported.
pub fn served_api_entries(
    menus: &[MenuDefinition],
) -> (Vec<ServedApi<'_>>, Vec<(&MenuDefinition, &'static str)>) {
    let mut served: Vec<ServedApi<'_>> = Vec::new();
    let mut skipped = Vec::new();
    let mut groups: HashMap<(String, String), usize> = HashMap::new();
    // The parameter name registered at each place in a path, keyed by the
    // shape of the path up to and including it: one route tree has one name
    // there, whoever declared it.
    let mut names: HashMap<String, String> = HashMap::new();

    for menu in menus {
        if menu.handler_type != API_HANDLER_TYPE {
            continue;
        }
        if menu.callback.trim().is_empty() {
            skipped.push((menu, "no callback"));
            continue;
        }
        if !menu.path.starts_with('/') {
            skipped.push((menu, "path is not absolute"));
            continue;
        }
        let method = menu.method.to_ascii_uppercase();
        if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "DELETE") {
            skipped.push((menu, "unsupported method"));
            continue;
        }
        let declared = to_axum_path(&menu.path);
        if !well_formed(&declared) {
            skipped.push((menu, "malformed path"));
            continue;
        }
        // A plugin may serve a free path under a kernel prefix only under a
        // segment naming it, or where it was granted one (B364). Checked
        // before grouping, so every reader of the groups (the router, the
        // OpenAPI document, a site's enabling) sees the same routes.
        if let Some(reason) = reserved_reason(menu, &declared) {
            skipped.push((menu, reason));
            continue;
        }
        if names_shipped_plugin(menus, &menu.plugin, &declared) {
            skipped.push((menu, SHIPPED_PATH));
            continue;
        }
        let shape = route_shape(&declared);
        match groups.get(&(method.clone(), shape.clone())) {
            Some(&at) => {
                let group = &mut served[at];
                if group.entries.iter().any(|m| m.plugin == menu.plugin) {
                    skipped.push((menu, "duplicate method and path"));
                } else {
                    group.entries.push(menu);
                }
            }
            None => {
                let path = registered_path(&declared, &mut names);
                groups.insert((method.clone(), shape.clone()), served.len());
                served.push(ServedApi {
                    menu,
                    method,
                    path,
                    shape,
                    entries: vec![menu],
                });
            }
        }
    }

    (served, skipped)
}

/// Whether the router skipped `entry`'s group when it registered the routes
/// (`skipped`, from [`build_plugin_routes`]): the kernel serves its path, or
/// axum refused it. A group is registered or skipped whole, so one of its
/// entries listed is the group.
pub fn not_routed(entry: &ServedApi<'_>, skipped: &[SkippedRoute]) -> bool {
    skipped.iter().any(|route| {
        [KERNEL_PATH, BESIDE_PATH, REFUSED_PATH].contains(&route.reason.as_str())
            && route.plugin == entry.menu.plugin
            && route.method == entry.method
            && route.path == entry.menu.path
    })
}

/// For each route `plugin` declares that another plugin declares with the
/// same method and shape, and that the router serves (`skipped` is what it
/// skipped, [`not_routed`]): (the other plugin, `METHOD /path` as the other
/// declared it). What a site's enabling checks before putting `plugin` on a
/// site ([`crate::plugin::site_plugins::enable_for_site`]).
pub fn shapes_shared_with(
    menus: &[MenuDefinition],
    plugin: &str,
    skipped: &[SkippedRoute],
) -> Vec<(String, String)> {
    let (served, _) = served_api_entries(menus);
    let mut shared = Vec::new();
    for entry in served {
        if !entry.entries.iter().any(|m| m.plugin == plugin) || not_routed(&entry, skipped) {
            continue;
        }
        for other in entry.entries.iter().filter(|m| m.plugin != plugin) {
            shared.push((
                other.plugin.clone(),
                format!("{} {}", entry.method, to_axum_path(&other.path)),
            ));
        }
    }
    shared
}

/// One segment of a route path in axum's syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Segment<'a> {
    /// Matched as written.
    Literal(&'a str),
    /// `{name}`: one segment.
    Param(&'a str),
    /// `{*name}`: the rest of the path.
    CatchAll(&'a str),
}

/// Whether `path` (axum syntax) is one axum could take and its shape says
/// exactly what it matches: every brace is part of one whole named
/// `{name}` or `{*name}` segment, or doubled (`{{`, `}}`, a literal brace).
/// `/x/{}` is not, and is never grouped with `/x/{id}`, whose shape it would
/// otherwise share.
fn well_formed(path: &str) -> bool {
    path.split('/').all(|raw| match segment(raw) {
        Segment::Literal(literal) => !literal
            .replace("{{", "")
            .replace("}}", "")
            .contains(['{', '}']),
        Segment::Param(name) | Segment::CatchAll(name) => !name.is_empty(),
    })
}

/// What `raw`, one segment of an axum path, is. A segment that is anything
/// but one whole `{name}` or `{*name}` is a literal here (see
/// [`well_formed`]).
fn segment(raw: &str) -> Segment<'_> {
    let Some(inner) = raw.strip_prefix('{').and_then(|r| r.strip_suffix('}')) else {
        return Segment::Literal(raw);
    };
    if inner.is_empty() || inner.contains(['{', '}']) {
        return Segment::Literal(raw);
    }
    match inner.strip_prefix('*') {
        Some(name) => Segment::CatchAll(name),
        None => Segment::Param(inner),
    }
}

/// The route shape of `path` (axum syntax): every parameter `{}` and every
/// catch all `{*}`, so `/group/{id}` and `/group/{slug}` are one shape.
pub fn route_shape(path: &str) -> String {
    path.split('/')
        .map(|raw| match segment(raw) {
            Segment::Literal(literal) => literal,
            Segment::Param(_) => "{}",
            Segment::CatchAll(_) => "{*}",
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// The parameter names of `path` (axum syntax), in order.
fn param_names(path: &str) -> Vec<&str> {
    path.split('/')
        .filter_map(|raw| match segment(raw) {
            Segment::Param(name) | Segment::CatchAll(name) => Some(name),
            Segment::Literal(_) => None,
        })
        .collect()
}

/// `declared` (axum syntax) with each parameter named as the first path
/// registered with a parameter at that place named it, recorded in `names`.
/// A name is never used twice in one path: the first path to reach a place
/// with a name already taken earlier in it (`/pair/{left}/{id}` after
/// `/pair/{id}`) registers it numbered (`/pair/{id}/{id_2}`), so the route
/// hands over both values.
fn registered_path(declared: &str, names: &mut HashMap<String, String>) -> String {
    let mut prefix = String::new();
    let mut out = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    for (i, raw) in declared.split('/').enumerate() {
        if i > 0 {
            prefix.push('/');
        }
        let (marker, declared_name) = match segment(raw) {
            Segment::Literal(literal) => {
                prefix.push_str(literal);
                out.push(literal.to_string());
                continue;
            }
            Segment::Param(name) => ("{}", name),
            Segment::CatchAll(name) => ("{*}", name),
        };
        prefix.push_str(marker);
        let name = names
            .entry(prefix.clone())
            .or_insert_with(|| {
                let mut name = declared_name.to_string();
                let mut n = 2;
                while used.contains(&name) {
                    name = format!("{declared_name}_{n}");
                    n += 1;
                }
                name
            })
            .clone();
        out.push(if marker == "{}" {
            format!("{{{name}}}")
        } else {
            format!("{{*{name}}}")
        });
        used.insert(name);
    }
    out.join("/")
}

/// A route's declared request headers, lowercased, and each name refused
/// with the reason.
fn declared_request_headers(declared: &[String]) -> (Vec<String>, Vec<(String, &'static str)>) {
    let mut kept: Vec<String> = Vec::new();
    let mut refused = Vec::new();
    for name in declared.iter().map(|name| name.to_ascii_lowercase()) {
        let reason = if HeaderName::from_bytes(name.as_bytes()).is_err() {
            "not a valid header name"
        } else if NEVER_FORWARDED.contains(&name.as_str()) {
            "never handed to a plugin"
        } else if kept.contains(&name) {
            continue;
        } else if kept.len() == MAX_REQUEST_HEADERS {
            "past the first 16"
        } else {
            kept.push(name);
            continue;
        };
        refused.push((name, reason));
    }
    (kept, refused)
}

/// The `declared` headers `headers` carries, a repeated one joined with
/// `, ` (RFC 9110 section 5.3) and a value that is not UTF-8 left out.
fn forwarded_headers(headers: &HeaderMap, declared: &[String]) -> HashMap<String, String> {
    declared
        .iter()
        .filter_map(|name| {
            let values: Vec<&str> = headers
                .get_all(name.as_str())
                .iter()
                .filter_map(|value| std::str::from_utf8(value.as_bytes()).ok())
                .collect();
            (!values.is_empty()).then(|| (name.clone(), values.join(", ")))
        })
        .collect()
}

/// Translate a menu path pattern to axum's syntax: `/x/:id` → `/x/{id}`.
///
/// The registry's own matcher (`menu::registry::match_pattern`) uses the `:name`
/// form, so a plugin author writes one syntax for both.
fn to_axum_path(path: &str) -> String {
    path.split('/')
        .map(|segment| match segment.strip_prefix(':') {
            Some(name) => format!("{{{name}}}"),
            None => segment.to_string(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether a method changes state, and so needs CSRF protection when the caller
/// is authenticated by an ambient session cookie.
fn is_state_changing(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// Serve one plugin-owned request.
#[allow(clippy::too_many_arguments)] // One axum handler; each argument is a distinct extractor.
async fn serve(
    menu: Arc<MenuDefinition>,
    State(state): State<AppState>,
    session: Session,
    bearer: Option<Extension<ApiTokenAuth>>,
    language: Option<Extension<ResolvedLanguage>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    method: Method,
    Path(params): Path<HashMap<String, String>>,
    Query(query): Query<HashMap<String, String>>,
    http_request: Request,
) -> Response {
    // A disabled plugin serves nothing, the same 404 the gated kernel routes
    // give — a route registered at startup must not outlive its plugin.
    if !state.is_plugin_enabled(&menu.plugin) {
        // On a site that does not run it (hosted tenancy part 10), the answer
        // of a path nothing serves, so the route cannot be told from an
        // absent one.
        if state.is_network_enabled(&menu.plugin) {
            return crate::routes::helpers::render_not_found();
        }
        return error_response(StatusCode::NOT_FOUND, "Not found");
    }

    let user = crate::routes::item::get_user_context(&session, &state).await;

    // Permission gate. Empty `permission` means public, matching the registry's
    // convention everywhere else.
    // On a site's own host a network permission with a site counterpart is
    // decided by the counterpart (`role::holds_here`).
    if !menu.permission.is_empty() && !crate::models::role::holds_here(&user, &menu.permission) {
        let status = if user.authenticated {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::UNAUTHORIZED
        };
        return error_response(status, "Access denied");
    }

    // A write that names no permission is one only `full` reaches: the scope
    // table needs `full` for anything it does not list, and a plugin route
    // that declares no permission lists nothing.
    if is_state_changing(&method) && menu.permission.is_empty() && user.is_scope_limited() {
        return error_response(StatusCode::FORBIDDEN, "Access denied");
    }

    // A `multipart/form-data` request is parsed and its files stored here,
    // before dispatch; everything else keeps the exact body handling this
    // route always had. See `read_multipart_fields` for the CSRF and storage
    // ordering this branch relies on.
    let (body, files, form_post) = if is_multipart_content_type(&headers) {
        match read_multipart_fields(
            &state,
            &session,
            &headers,
            is_state_changing(&method) && bearer.is_none(),
            user.id,
            http_request,
        )
        .await
        {
            Ok((body, files)) => (body, files, None),
            Err(response) => return response,
        }
    } else {
        // Read at most `MAX_REQUEST_BODY` off the wire: the router's layered
        // limit is the upload body limit, which a raised ceiling makes far
        // larger than a non-upload request may ever use.
        let body = match axum::body::to_bytes(http_request.into_body(), MAX_REQUEST_BODY).await {
            Ok(body) => body,
            Err(e) => {
                let too_large = std::error::Error::source(&e)
                    .is_some_and(|s| s.is::<http_body_util::LengthLimitError>());
                return if too_large {
                    error_response(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large")
                } else {
                    error_response(StatusCode::BAD_REQUEST, "Failed to read request body")
                };
            }
        };

        // CSRF, with the bearer exemption argued in the module docs.
        //
        // The token is accepted from the `X-CSRF-Token` header or from a
        // `_token` field in a form-urlencoded body, because a plain HTML
        // `<form>` can only do the second. The body is borrowed here rather
        // than decoded: a non-UTF-8 body yields no field, so it is refused by
        // this gate with 403 exactly as it was before, and the 400 below
        // still names the real problem for a caller that got the token right.
        // A post of a form this plugin served in `ApiResponse::form` is
        // checked by `FormService::process` below, which verifies its `_token`
        // itself: a token is single use, so this gate must not spend it first.
        let form_post = if is_state_changing(&method) && bearer.is_none() {
            plugin_form_post(&headers, &body)
        } else {
            None
        };
        if let Some(posted) = &form_post
            && posted
                .values_of(crate::routes::helpers::CSRF_FORM_FIELD)
                .len()
                != 1
        {
            return error_response(
                StatusCode::FORBIDDEN,
                "Invalid or missing CSRF token. Reload the page and try again.",
            );
        }

        if is_state_changing(&method) && bearer.is_none() && form_post.is_none() {
            let body_str = std::str::from_utf8(&body).unwrap_or("");
            if crate::routes::helpers::require_csrf_header_or_field(&session, &headers, body_str)
                .await
                .is_err()
            {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Invalid or missing CSRF token. Include an X-CSRF-Token header, a _token \
                     field in a form-urlencoded body, or authenticate with an \
                     Authorization: Bearer token.",
                );
            }
        }

        if body.len() > MAX_REQUEST_BODY {
            return error_response(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
        }
        let Ok(body) = String::from_utf8(body.to_vec()) else {
            return error_response(StatusCode::BAD_REQUEST, "Request body is not valid UTF-8");
        };
        (body, Vec::new(), form_post)
    };

    // A stand in for the token the plugin embeds in a form it serves. `tap_page`
    // is a one shot call with no way to ask for a token, and minting writes the
    // session, which a page with no form must not do (it would never be cached
    // publicly). `finish` swaps the stand in for a real token only when the
    // plugin's body carries it. Not given to a bearer caller, which needs no
    // token (see the module docs).
    let csrf_token = if bearer.is_none() {
        stand_in_token()
    } else {
        String::new()
    };

    let mut request = ApiRequest::new(
        menu.callback.clone(),
        method.as_str(),
        uri.path(),
        user.id.to_string(),
        user.authenticated,
    );
    request.params = params;
    request.query = query;
    request.body = body;
    request.csrf_token = csrf_token;
    request.files = files;
    request.headers = forwarded_headers(&headers, &menu.request_headers);
    request.language = crate::i18n::request_language();

    // Dispatch with services attached — this is the whole point. A tap with no
    // DB handle could not write the table this exists to let it write.
    //
    // The stages and language a `query` read is made in are this request's:
    // the one stage resolver's answer for this viewer, and the negotiated
    // language (none for the site default, which needs no overlay).
    let stages = crate::routes::helpers::read_stages(
        &state,
        &user,
        crate::routes::helpers::session_stage(&session).await,
    )
    .await;
    let page_language = language.map_or_else(
        || ResolvedLanguage(state.default_language()),
        |Extension(lang)| lang,
    );
    let tap_state = RequestState::new(user, state.tap_services().clone()).with_read_context(
        stages,
        crate::routes::gather::query_language(&state, &page_language.0),
    );

    // A submission of a form this plugin served: checked before the plugin
    // hears of it, and answered by the kernel when it fails.
    let mut submitted = None;
    if let Some(posted) = form_post {
        match check_plugin_form(&state, &session, &menu.plugin, &posted, &tap_state).await {
            FormCheck::Passed(form_state) => {
                request.form_values = Some(crate::form::posted_values(
                    &posted,
                    &form_state.rendered_fields,
                ));
                submitted = Some((form_state, posted));
            }
            FormCheck::Refused(response) => return response,
            FormCheck::Invalid(form_state, errors) => {
                // A live block's form comes back on the page the block is on.
                if let Some(shown_on) = form_state.extra.get(FORM_LIVE) {
                    return super::live_blocks::show_failed(
                        &state,
                        &session,
                        page_language,
                        shown_on,
                        super::live_blocks::FailedBlock::new(&form_state.form_id, &posted, &errors),
                    )
                    .await;
                }
                let failed = FailedForm {
                    form_id: &form_state.form_id,
                    posted: &posted,
                    errors: &errors,
                    headers: &headers,
                };
                return show_failed_form(
                    &state,
                    &session,
                    &menu.plugin,
                    &tap_state,
                    &form_state,
                    &request.csrf_token,
                    failed,
                )
                .await;
            }
        }
    }

    let parsed = match dispatch_api(&state, &menu.plugin, &request, &tap_state).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    // A redirect the kernel refuses is a 500, so its submission did not happen.
    if let Some((form_state, posted)) = &submitted
        && parsed.status < 400
        && parsed
            .location
            .as_deref()
            .is_none_or(|location| redirect_target(&state, parsed.status, location).is_some())
    {
        state
            .forms()
            .submitted(form_state, posted, None, &tap_state)
            .await;
    }
    finish(
        &state,
        &session,
        &menu.plugin,
        &tap_state,
        &request,
        &menu.request_headers,
        parsed,
        None,
    )
    .await
}

/// Call the plugin's `tap_page` with `request` and decode its answer.
async fn dispatch_api(
    state: &AppState,
    plugin: &str,
    request: &ApiRequest,
    tap_state: &RequestState,
) -> Result<ApiResponse, Response> {
    let Ok(payload) = serde_json::to_string(request) else {
        return Err(error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error",
        ));
    };
    let result = state
        .tap_dispatcher()
        .dispatch_to_plugin("tap_page", &payload, plugin, tap_state.clone())
        .await;

    match result {
        Some(result) => match parse_api_response(&result.output) {
            Some(parsed) => Ok(parsed),
            None => {
                tracing::warn!(
                    plugin = %plugin,
                    callback = %request.callback,
                    "tap_page returned an unparseable response"
                );
                Err(error_response(
                    StatusCode::BAD_GATEWAY,
                    "Plugin returned an invalid response",
                ))
            }
        },
        None => {
            tracing::warn!(
                plugin = %plugin,
                callback = %request.callback,
                "tap_page dispatch failed"
            );
            Err(error_response(
                StatusCode::BAD_GATEWAY,
                "Plugin handler failed",
            ))
        }
    }
}

/// A random value shaped like a CSRF token (64 lowercase hex digits) and
/// stored nowhere, so it verifies as nothing.
fn stand_in_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Replace the stand in `request` carried with one real token, minted only if
/// the plugin's body or title holds it. A header or a redirect location is left alone,
/// because a token never belongs in a URL or a cacheable header.
async fn substitute_csrf_token(session: &Session, request: &ApiRequest, parsed: &mut ApiResponse) {
    let stand_in = &request.csrf_token;
    if stand_in.is_empty() {
        return;
    }
    let in_header = parsed
        .headers
        .values()
        .any(|v| v.contains(stand_in.as_str()))
        || parsed
            .location
            .as_deref()
            .is_some_and(|l| l.contains(stand_in.as_str()));
    if in_header {
        tracing::debug!("a plugin put its CSRF token in a header or location; left as is");
    }
    // A redirect's body is never served.
    if parsed.location.is_some() {
        return;
    }
    let hits = |text: &str| -> Vec<usize> {
        text.match_indices(stand_in.as_str())
            .map(|(at, _)| at)
            .collect()
    };
    let (in_body, in_title) = (hits(&parsed.body), hits(&parsed.title));
    if in_body.is_empty() && in_title.is_empty() {
        return;
    }
    // Token and stand in are the same length, so each hit is overwritten where
    // it lies and the body is not copied.
    let token = crate::form::csrf::generate_csrf_token(session).await;
    for (text, at) in [(&mut parsed.body, in_body), (&mut parsed.title, in_title)] {
        for i in at {
            text.replace_range(i..i + stand_in.len(), &token);
        }
    }
}

/// Serve a plugin's answer: its form, if it sent one, built and rendered
/// after the body, then the body themed or as is.
///
/// A themed body that is a render tree (a JSON object with `#type`) is drawn
/// by the theme's element templates rather than shown as JSON.
async fn finish(
    state: &AppState,
    session: &Session,
    plugin: &str,
    tap_state: &RequestState,
    request: &ApiRequest,
    declared_headers: &[String],
    mut parsed: ApiResponse,
    failed: Option<FailedForm<'_>>,
) -> Response {
    substitute_csrf_token(session, request, &mut parsed).await;
    // A refused redirect is a 500 that shows none of the plugin's messages.
    let redirect = match parsed.location.take() {
        Some(location) => match redirect_response(state, plugin, &parsed, &location) {
            Some(response) => Some(response),
            None => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Plugin returned an invalid redirect",
                );
            }
        },
        None => None,
    };
    // The plugin's status messages, kept for the next page this visitor sees:
    // the themed page below takes them at once (`inject_site_context`).
    for message in parsed.messages.take().map(|m| *m).unwrap_or_default() {
        let level = match message.level {
            trovato_sdk::types::MessageLevel::Error => super::flash::Level::Error,
            trovato_sdk::types::MessageLevel::Warning => super::flash::Level::Warning,
            _ => super::flash::Level::Status,
        };
        // Plain text from the plugin, kept as data: not a translation source,
        // and a brace in it is not a placeholder.
        let text = crate::i18n::UiMessage::new("{text}").arg("text", message.text);
        super::flash::set(session, level, text).await;
    }
    if let Some(response) = redirect {
        return response;
    }
    let form_html = match parsed.form.take() {
        Some(value) => {
            match render_plugin_form(
                state,
                session,
                plugin,
                tap_state,
                request,
                declared_headers,
                value,
                failed,
            )
            .await
            {
                Ok(html) => Some(html),
                Err(response) => return response,
            }
        }
        None => None,
    };
    if parsed.theme {
        parsed.body = state.theme().render_plugin_output(&parsed.body);
    }
    // A form of a plugin that sends mail says so when the site cannot send it:
    // the same notice the kernel's own mail forms show, above the form.
    let form_html = form_html.map(|html| {
        let notice_due = parsed.theme
            && !crate::theme::ThemeEngine::is_admin_path(&request.path)
            && state.visible_site_problems().is_some_and(|p| p.no_mail)
            && state
                .plugin_runtime()
                .get_plugin(plugin)
                .is_some_and(|p| p.declares_host_interface("mail"));
        if !notice_due {
            return html;
        }
        match state
            .theme()
            .tera()
            .render("elements/site-mail-notice.html", &tera::Context::new())
        {
            Ok(notice) => notice + &html,
            Err(e) => {
                tracing::error!(error = %e, "failed to render the site mail notice");
                html
            }
        }
    });
    if let Some(html) = form_html {
        parsed.body.push_str(&html);
        if !parsed.theme {
            parsed.content_type = "text/html; charset=utf-8".to_string();
        }
    }
    if parsed.theme {
        themed_response(state, session, plugin, &request.path, parsed).await
    } else {
        raw_response(plugin, parsed)
    }
}

// ─── Plugin forms (B83b) ─────────────────────────────────────────────

/// The saved form state key naming the plugin that served the form.
const FORM_PLUGIN: &str = "plugin";

/// The saved form state key listing the form's required inputs, as
/// `[name, title]` pairs.
const FORM_REQUIRED: &str = "required";

/// The saved form state key recording the request whose answer carried the
/// form, so a failed submission can ask the plugin for that page again.
const FORM_PAGE: &str = "page";

/// The saved form state key recording the live block the form is in
/// ([`super::live_blocks`]), in place of [`FORM_PAGE`].
pub(super) const FORM_LIVE: &str = "live";

/// The saved form state key recording the site the form was served on.
const FORM_SITE: &str = "site";

/// The saved form state key recording the browser session the form was served
/// to, by the session's [`visitor`] value: every anonymous visitor has one user
/// id, and the saved state holds the address and query of their page.
const FORM_VISITOR: &str = "visitor";

/// The session key of [`visitor`].
const SESSION_VISITOR: &str = "form_visitor";

/// The value the forms of `session` are saved under, made on first use.
async fn visitor(session: &Session) -> String {
    if let Ok(Some(known)) = session.get::<String>(SESSION_VISITOR).await {
        return known;
    }
    let new = uuid::Uuid::new_v4().simple().to_string();
    if let Err(e) = session.insert(SESSION_VISITOR, &new).await {
        tracing::error!(error = %e, "failed to keep a session's form visitor; its forms will read as expired");
    }
    new
}

/// The site a request is for, as a saved form records it.
fn form_site() -> uuid::Uuid {
    crate::tenant_scope::site_host_tenant().unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID)
}

/// A submission that failed its checks, to show on the form again.
#[derive(Clone, Copy)]
struct FailedForm<'a> {
    /// The id of the form that was posted.
    form_id: &'a str,
    /// What the visitor posted.
    posted: &'a PostedForm,
    /// Why it was refused.
    errors: &'a [ValidationError],
    /// The request headers it was posted with.
    headers: &'a HeaderMap,
}

/// The outcome of checking a plugin form submission.
enum FormCheck {
    /// Every check passed: dispatch to the plugin with the values.
    Passed(FormState),
    /// Show the form again with these errors.
    Invalid(FormState, Vec<ValidationError>),
    /// Refuse with this response: a bad token or an expired form.
    Refused(Response),
}

/// The posted fields of a form-urlencoded body that names exactly one
/// `_form_build_id`, which is what a form the kernel built posts. `None` for
/// any other body, which keeps the route's existing handling.
fn plugin_form_post(headers: &HeaderMap, body: &[u8]) -> Option<PostedForm> {
    if !crate::routes::helpers::is_form_urlencoded(headers) {
        return None;
    }
    let posted = PostedForm(url::form_urlencoded::parse(body).into_owned().collect());
    match posted.values_of("_form_build_id").as_slice() {
        [build_id] if !build_id.is_empty() => Some(posted),
        _ => None,
    }
}

/// Check a submission of a plugin's form with `FormService::process`: its
/// token, that the saved state was built by `plugin` on this site for this
/// visitor's session, its required inputs, then `tap_form_validate`.
async fn check_plugin_form(
    state: &AppState,
    session: &Session,
    plugin: &str,
    posted: &PostedForm,
    tap_state: &RequestState,
) -> FormCheck {
    let build_id = posted.get("_form_build_id").unwrap_or_default();
    let (site, visitor) = (form_site().to_string(), visitor(session).await);
    let result = state
        .forms()
        .process(build_id, posted, session, tap_state, |form_state| {
            let saved = |key: &str| form_state.extra.get(key).and_then(|v| v.as_str());
            // A form served by a release that recorded no site or session has
            // neither, and is gone within hours.
            let elsewhere = saved(FORM_SITE).is_some_and(|s| s != site)
                || saved(FORM_VISITOR).is_some_and(|v| v != visitor);
            if saved(FORM_PLUGIN) != Some(plugin) || elsewhere {
                return Err(vec![ValidationError::form(crate::form::FORM_EXPIRED)]);
            }
            let errors = missing_required(form_state, posted);
            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors)
            }
        })
        .await;
    let expired = || {
        FormCheck::Refused(crate::routes::helpers::render_error(
            "The form has expired. Reload the page and try again.",
        ))
    };
    match result {
        Ok((form_state, ())) => FormCheck::Passed(form_state),
        Err(ProcessError::Csrf) => FormCheck::Refused(error_response(
            StatusCode::FORBIDDEN,
            "Invalid or missing CSRF token. Reload the page and try again.",
        )),
        Err(ProcessError::Invalid(errors)) => {
            if errors
                .iter()
                .any(|e| e.field.is_none() && e.message == crate::form::FORM_EXPIRED)
            {
                return expired();
            }
            match state.forms().recall(build_id, tap_state.user.id).await {
                Some(form_state) => FormCheck::Invalid(form_state, errors),
                None => expired(),
            }
        }
    }
}

/// An "is required" error for each required input the submission left empty,
/// in the language of the request: one sentence, "{title} is required.", with
/// the input's title (the plugin's interface text) translated into it.
fn missing_required(form_state: &FormState, posted: &PostedForm) -> Vec<ValidationError> {
    let Some(required) = form_state
        .extra
        .get(FORM_REQUIRED)
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    required
        .iter()
        .filter_map(|pair| {
            let name = pair.get(0)?.as_str()?;
            let title = pair.get(1).and_then(|t| t.as_str()).unwrap_or(name);
            posted
                .values_of(name)
                .iter()
                .all(|v| v.trim().is_empty())
                .then(|| {
                    let title = crate::i18n::text(title, &[]);
                    ValidationError::field(
                        name,
                        crate::i18n::text("{title} is required.", &[("title", &title)]),
                    )
                })
        })
        .collect()
}

/// Answer a failed submission: ask the plugin again for the page the form
/// was served on, and show the form there with the errors and what the
/// visitor typed, under 422.
///
/// The page is the request recorded when the form was built, for this same
/// visitor, so the callback is one the kernel already dispatched for them.
async fn show_failed_form(
    state: &AppState,
    session: &Session,
    plugin: &str,
    tap_state: &RequestState,
    form_state: &FormState,
    csrf_token: &str,
    failed: FailedForm<'_>,
) -> Response {
    let page = form_state.extra.get(FORM_PAGE);
    let text = |key: &str| {
        page.and_then(|p| p.get(key))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let map = |key: &str| -> HashMap<String, String> {
        page.and_then(|p| p.get(key))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    };
    let mut request = ApiRequest::new(
        text("callback"),
        text("method"),
        text("path"),
        tap_state.user.id.to_string(),
        tap_state.user.authenticated,
    );
    request.params = map("params");
    request.query = map("query");
    request.csrf_token = csrf_token.to_string();
    let declared: Vec<String> = page
        .and_then(|p| p.get("request_headers"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    request.headers = forwarded_headers(failed.headers, &declared);
    request.language = crate::i18n::request_language();

    let mut parsed = match dispatch_api(state, plugin, &request, tap_state).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if parsed.status < 400 {
        parsed.status = StatusCode::UNPROCESSABLE_ENTITY.as_u16();
    }
    let shown_again = parsed
        .form
        .as_ref()
        .and_then(|f| f.get("form_id"))
        .and_then(|id| id.as_str())
        == Some(failed.form_id);
    if !shown_again {
        // The page no longer offers the form: say what was wrong on its own.
        let messages: Vec<&str> = failed.errors.iter().map(|e| e.message.as_str()).collect();
        return error_response(StatusCode::UNPROCESSABLE_ENTITY, &messages.join(" "));
    }
    finish(
        state,
        session,
        plugin,
        tap_state,
        &request,
        &declared,
        parsed,
        Some(failed),
    )
    .await
}

/// Build a plugin's form with `FormService::build` and render it with the
/// site's form templates, with the errors and values of `failed` when it is
/// that form shown again.
async fn render_plugin_form(
    state: &AppState,
    session: &Session,
    plugin: &str,
    tap_state: &RequestState,
    request: &ApiRequest,
    declared_headers: &[String],
    value: serde_json::Value,
    failed: Option<FailedForm<'_>>,
) -> Result<String, Response> {
    let form = match plugin_form(plugin, value, &request.path) {
        Ok(form) => form,
        Err(reason) => {
            tracing::warn!(plugin = %plugin, callback = %request.callback, "{reason}");
            return Err(error_response(
                StatusCode::BAD_GATEWAY,
                "Plugin returned an invalid form",
            ));
        }
    };
    let failed = failed
        .filter(|f| f.form_id == form.form_id)
        .map(|f| (f.posted, f.errors));
    let page = serde_json::json!({
        "callback": request.callback,
        "method": request.method,
        "path": request.path,
        "params": request.params,
        "query": request.query,
        "request_headers": declared_headers,
    });
    draw_plugin_form(
        state,
        session,
        plugin,
        tap_state,
        form,
        (FORM_PAGE, page),
        failed,
    )
    .await
    .map_err(|e| {
        tracing::error!(plugin = %plugin, error = %e, "failed to build a plugin form");
        crate::routes::helpers::render_server_error("The form could not be displayed.")
    })
}

/// Build `form`, which [`plugin_form`] made of `plugin`'s answer, with
/// `FormService::build`, and draw it with the site's form templates. `shown_on`
/// is the saved state's record of where it is shown, for a failed submission
/// to come back to: [`FORM_PAGE`] for a page the plugin answered,
/// [`FORM_LIVE`] for a live block. `failed` is what was posted and why it was
/// refused, when this is that form shown again.
pub(super) async fn draw_plugin_form(
    state: &AppState,
    session: &Session,
    plugin: &str,
    tap_state: &RequestState,
    mut form: Form,
    shown_on: (&str, serde_json::Value),
    failed: Option<(&PostedForm, &[ValidationError])>,
) -> anyhow::Result<String> {
    if let Some((posted, _)) = failed {
        refill(&mut form.elements, posted);
    }

    let rendered = form.rendered_inputs();
    let required: Vec<[String; 2]> = form
        .all_elements()
        .into_iter()
        .filter(|(name, element)| element.required && rendered.iter().any(|r| r == name))
        .map(|(name, element)| {
            [
                name.to_string(),
                element.title.clone().unwrap_or_else(|| name.to_string()),
            ]
        })
        .collect();
    let mut form_state = FormState::new(form.form_id.clone(), "");
    form_state.user_id = Some(tap_state.user.id);
    form_state
        .extra
        .insert(FORM_PLUGIN.to_string(), serde_json::json!(plugin));
    form_state
        .extra
        .insert(FORM_REQUIRED.to_string(), serde_json::json!(required));
    form_state
        .extra
        .insert(FORM_SITE.to_string(), serde_json::json!(form_site()));
    form_state.extra.insert(
        FORM_VISITOR.to_string(),
        serde_json::json!(visitor(session).await),
    );
    let (kind, record) = shown_on;
    form_state.extra.insert(kind.to_string(), record);

    let form = state
        .forms()
        .build(form, session, tap_state, form_state)
        .await?;
    state
        .theme()
        .render_form_with_errors(&form, failed.map(|(_, errors)| errors).unwrap_or_default())
}

/// The plugins' `route` entries this site serves, read once for all the live
/// blocks of a page: what the `action` of each form is checked against.
pub(super) struct FormTargets(Vec<FormTarget>);

/// One method of one served route.
struct FormTarget {
    method: String,
    /// The route's shape ([`route_shape`]).
    shape: String,
    /// The plugins that share it, in the order [`SharedRoute::choose`] asks.
    plugins: Vec<String>,
}

impl FormTargets {
    /// The routes the current site serves.
    pub(super) fn here(state: &AppState) -> Self {
        let menus: Vec<MenuDefinition> = state.menu_registry().all().cloned().collect();
        Self::among(&menus, &state.plugin_route_skips().on(form_site()))
    }

    fn among(menus: &[MenuDefinition], skipped: &[SkippedRoute]) -> Self {
        let (served, _) = served_api_entries(menus);
        Self(
            served
                .into_iter()
                .filter(|entry| !not_routed(entry, skipped))
                .map(|entry| FormTarget {
                    plugins: entry.entries.iter().map(|m| m.plugin.clone()).collect(),
                    method: entry.method,
                    shape: entry.shape,
                })
                .collect(),
        )
    }

    /// Whether a `POST` to `action`, an address on this site, reaches one of
    /// `plugin`'s own entries: the closest route, whatever its methods, takes
    /// a `POST`, and of the plugins sharing it `plugin` is the one that
    /// answers, the first that `runs` here.
    pub(super) fn posts_to(&self, plugin: &str, action: &str, runs: impl Fn(&str) -> bool) -> bool {
        let path = action.split(['?', '#']).next().unwrap_or_default();
        // A browser drops these, or walks up at a dot segment, and posts to
        // another address than the one read here.
        if action.chars().any(|c| c.is_whitespace() || c.is_control())
            || path.split('/').any(is_dot_segment)
        {
            return false;
        }
        let matching: Vec<(Vec<u8>, &FormTarget)> = self
            .0
            .iter()
            .filter_map(|target| Some((closeness(&target.shape, path)?, target)))
            .collect();
        let Some(closest) = matching.iter().map(|(closeness, _)| closeness).min() else {
            return false;
        };
        matching
            .iter()
            .find(|(closeness, target)| closeness == closest && target.method == "POST")
            .and_then(|(_, target)| target.plugins.iter().find(|name| runs(name)))
            .is_some_and(|name| name == plugin)
    }
}

/// Whether a browser reads `segment` as `.` or `..`.
fn is_dot_segment(segment: &str) -> bool {
    matches!(
        segment.to_ascii_lowercase().replace("%2e", ".").as_str(),
        "." | ".."
    )
}

/// How closely a route shape ([`route_shape`]) matches `path`, segment by
/// segment: 0 for a literal, 1 for a parameter, 2 for a catch all. Lower is
/// closer, as axum chooses. `None` when it does not match.
fn closeness(shape: &str, path: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut given = path.split('/');
    for segment in shape.split('/') {
        let value = given.next()?;
        match segment {
            "{*}" if !value.is_empty() => {
                out.push(2);
                return Some(out);
            }
            "{}" if !value.is_empty() => out.push(1),
            "{}" | "{*}" => return None,
            literal if literal.replace("{{", "{").replace("}}", "}") == value => out.push(0),
            _ => return None,
        }
    }
    given.next().is_none().then_some(out)
}

/// The kernel [`Form`] a plugin's `ApiResponse::form` describes, with the
/// parts only the kernel may set filled in: a fresh build id, an empty token
/// for `build` to mint, `post`, and `path` as the action when none is given.
///
/// Refused when it is not a form, when its id does not start with the
/// plugin's name and an underscore (so a plugin cannot serve, or have
/// submitted as, a form of the kernel's or another plugin's), or when its
/// action is not a path on this site (the token would go with it).
pub(super) fn plugin_form(
    plugin: &str,
    value: serde_json::Value,
    path: &str,
) -> Result<Form, &'static str> {
    let serde_json::Value::Object(mut map) = value else {
        return Err("plugin form is not a JSON object");
    };
    let form_id = map
        .get("form_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    match form_id
        .strip_prefix(plugin)
        .and_then(|rest| rest.strip_prefix('_'))
    {
        Some(rest) if !rest.is_empty() => {}
        _ => return Err("plugin form_id must start with the plugin's name and an underscore"),
    }
    let action = map
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if action.is_empty() {
        map.insert("action".into(), serde_json::json!(path));
    } else if !action.starts_with('/') || action.starts_with("//") || action.contains('\\') {
        return Err("plugin form action must be a path on this site");
    }
    map.insert(
        "form_build_id".into(),
        serde_json::json!(uuid::Uuid::new_v4().to_string()),
    );
    map.insert("token".into(), serde_json::json!(""));
    map.insert("method".into(), serde_json::json!("post"));
    map.remove("ajax_token");
    map.entry("elements")
        .or_insert_with(|| serde_json::json!({}));
    serde_json::from_value(serde_json::Value::Object(map))
        .map_err(|_| "plugin form does not have the shape of a form")
}

/// Put what the visitor posted back into the inputs it came from, so a form
/// shown again keeps what they typed. Passwords and files are left empty.
fn refill(elements: &mut std::collections::BTreeMap<String, FormElement>, posted: &PostedForm) {
    for (name, element) in elements.iter_mut() {
        let value = match &element.element_type {
            ElementType::Password
            | ElementType::File
            | ElementType::Submit { .. }
            | ElementType::Markup { .. }
            | ElementType::Fieldset { .. }
            | ElementType::Container
            | ElementType::Widget { .. }
            | ElementType::HumanCheck { .. } => None,
            ElementType::Checkbox => Some(serde_json::Value::Bool(posted.contains(name))),
            ElementType::Checkboxes { .. } | ElementType::Select { multiple: true, .. } => {
                Some(serde_json::json!(posted.values_of(name)))
            }
            _ => Some(serde_json::json!(posted.get(name).unwrap_or_default())),
        };
        if let Some(value) = value {
            element.default_value = Some(value);
        }
        refill(&mut element.children, posted);
    }
}

/// Whether `headers` declare a `multipart/form-data` body. Matches on the
/// media type alone, the same way `routes::helpers::is_form_urlencoded`
/// matches its content type, so a `boundary` or `charset` parameter does not
/// change the answer.
fn is_multipart_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("multipart/form-data")
        })
        .unwrap_or(false)
}

/// Fields and files read out of one multipart part stream, before any
/// authorization decision is made from them.
#[derive(Default)]
struct RawMultipart {
    /// Every non-file field, each name with all of its values in arrival
    /// order. [`multipart_fields_json`] turns it into the body the plugin
    /// receives: a name sent once is a JSON string, a name sent more than
    /// once, or ending in `[]`, is an array.
    fields: std::collections::BTreeMap<String, Vec<String>>,
    /// Bytes of names and values held in `fields`, so a body of many repeated
    /// values is refused at [`MAX_REQUEST_BODY`] before it is grouped and
    /// encoded.
    field_bytes: usize,
    /// Every value a field named [`crate::routes::helpers::CSRF_FORM_FIELD`]
    /// carried, in arrival order. More than one is a forged or malformed body,
    /// not a coin flip — resolved the same way the url-encoded body's
    /// `single_form_field` resolves a duplicate.
    token_values: Vec<String>,
    /// File parts, in arrival order: field name, filename, declared content
    /// type, bytes. Not yet stored — storing happens only once the caller's
    /// CSRF token has been checked.
    files: Vec<(String, String, Option<String>, Vec<u8>)>,
}

/// Whether a multipart read failed because the body crossed a size limit,
/// whether the router's layer or the request's own bound stopped it: either
/// can sit anywhere in the error's chain of causes.
fn hit_body_limit(error: &axum::extract::multipart::MultipartError) -> bool {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return true;
    }
    let error: &(dyn std::error::Error + 'static) = error;
    let mut current = Some(error);
    while let Some(e) = current {
        if e.is::<http_body_util::LengthLimitError>() {
            return true;
        }
        current = e.source();
    }
    false
}

/// Read every part of a multipart body into memory, without storing any file
/// yet.
///
/// A body past the router's layered limit, or a malformed stream, fails here;
/// either way the answer is the same shape `read_upload_part` in
/// `routes::file` gives: 413 when the limit is what stopped it, 400 otherwise.
async fn read_raw_multipart(
    multipart: &mut Multipart,
    ceiling: u64,
) -> Result<RawMultipart, Response> {
    let mut raw = RawMultipart::default();
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(e) if hit_body_limit(&e) => {
                return Err(error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    &format!(
                        "Request body too large (max {})",
                        crate::file::format_size(ceiling)
                    ),
                ));
            }
            Err(_) => {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    "Failed to read multipart data",
                ));
            }
        };
        let name = field.name().unwrap_or("").to_string();
        if let Some(filename) = field.file_name().map(str::to_string) {
            let content_type = field.content_type().map(str::to_string);
            let data = match field.bytes().await {
                Ok(bytes) => bytes.to_vec(),
                Err(e) if hit_body_limit(&e) => {
                    return Err(error_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        &format!(
                            "Request body too large (max {})",
                            crate::file::format_size(ceiling)
                        ),
                    ));
                }
                Err(_) => {
                    return Err(error_response(
                        StatusCode::BAD_REQUEST,
                        "Failed to read multipart data",
                    ));
                }
            };
            raw.files.push((name, filename, content_type, data));
        } else {
            let value = match field.text().await {
                Ok(value) => value,
                Err(e) if hit_body_limit(&e) => {
                    return Err(error_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        &format!(
                            "Request body too large (max {})",
                            crate::file::format_size(ceiling)
                        ),
                    ));
                }
                Err(_) => {
                    return Err(error_response(
                        StatusCode::BAD_REQUEST,
                        "Failed to read multipart data",
                    ));
                }
            };
            if name == crate::routes::helpers::CSRF_FORM_FIELD {
                raw.token_values.push(value.clone());
            }
            raw.field_bytes = raw
                .field_bytes
                .saturating_add(name.len())
                .saturating_add(value.len());
            if raw.field_bytes > MAX_REQUEST_BODY {
                return Err(error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Request body too large",
                ));
            }
            raw.fields.entry(name).or_default().push(value);
        }
    }
    Ok(raw)
}

/// Encode the non-file multipart fields as the JSON object a plugin receives.
///
/// A name sent once is a string, as it always was; a name sent more than once
/// is an array of strings in arrival order; a name ending in `[]` (the HTML
/// convention for a multi value control) is always an array, even for one
/// value, so a checkbox group does not change type with how many boxes are
/// ticked. The CSRF field is left out.
fn multipart_fields_json(
    fields: std::collections::BTreeMap<String, Vec<String>>,
) -> serde_json::Value {
    let mut object = serde_json::Map::new();
    for (name, mut values) in fields {
        if name == crate::routes::helpers::CSRF_FORM_FIELD {
            continue;
        }
        let value = if values.len() == 1 && !name.ends_with("[]") {
            serde_json::Value::String(values.remove(0))
        } else {
            serde_json::Value::Array(values.into_iter().map(serde_json::Value::String).collect())
        };
        object.insert(name, value);
    }
    serde_json::Value::Object(object)
}

/// Parse a multipart plugin-served request: check CSRF against whatever
/// `_token` field it carried, then store each file part through
/// [`crate::file::FileService`] and return the non-file fields re-encoded as a
/// JSON object (the body a JSON caller would have sent) alongside the stored
/// files' ids and metadata.
///
/// **Ordering matters.** The whole body is read into memory first (buffering
/// cost no different from the `Bytes` branch, which already reads the whole
/// non-multipart body before anything is checked), but no file is written
/// through `FileService` — and so nothing is durable — until *after* the CSRF
/// check passes. A request failing that check costs memory, never storage.
async fn read_multipart_fields(
    state: &AppState,
    session: &Session,
    headers: &HeaderMap,
    needs_csrf: bool,
    uploader: uuid::Uuid,
    http_request: Request,
) -> Result<(String, Vec<UploadedFile>), Response> {
    // Bound the whole request, not each part: several valid files must not add
    // up to more than the body limit.
    let limit = state.files().upload_body_limit();
    let http_request =
        http_request.map(|body| axum::body::Body::new(http_body_util::Limited::new(body, limit)));
    let mut multipart = match Multipart::from_request(http_request, state).await {
        Ok(multipart) => multipart,
        Err(rejection) => return Err(rejection.into_response()),
    };
    let raw = read_raw_multipart(&mut multipart, state.files().upload_ceiling()).await?;

    if needs_csrf {
        let token = match raw.token_values.as_slice() {
            [one] => Some(one.as_str()),
            _ => None,
        };
        if crate::routes::helpers::require_csrf_header_or_resolved_field(session, headers, token)
            .await
            .is_err()
        {
            return Err(error_response(
                StatusCode::FORBIDDEN,
                "Invalid or missing CSRF token. Include an X-CSRF-Token header, a _token \
                 field in the multipart body, or authenticate with an \
                 Authorization: Bearer token.",
            ));
        }
    }

    let mut files = Vec::with_capacity(raw.files.len());
    for (field, filename, content_type, data) in raw.files {
        let mime_type = crate::file::resolve_mime_type(content_type.as_deref(), &filename);
        match state
            .files()
            .upload(uploader, &filename, &mime_type, &data)
            .await
        {
            Ok(stored) => files.push(UploadedFile::new(
                field,
                stored.id.to_string(),
                stored.filename,
                stored.mime_type,
                stored.size,
                stored.url,
            )),
            Err(e) => {
                let status = crate::routes::file::upload_error_status(&e);
                if status == StatusCode::INTERNAL_SERVER_ERROR {
                    tracing::warn!(error = %e, field = %field, "plugin-served file upload failed");
                }
                return Err(error_response(status, &e.to_string()));
            }
        }
    }

    let fields = multipart_fields_json(raw.fields);
    let Ok(body) = serde_json::to_string(&fields) else {
        return Err(error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error",
        ));
    };
    if body.len() > MAX_REQUEST_BODY {
        return Err(error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Request body too large",
        ));
    }

    Ok((body, files))
}

/// Decode a plugin's `tap_page` output.
///
/// `#[plugin_tap]` serializes a tap's return with `serde_json::to_string`, so an
/// `ApiResponse` arrives as a JSON object — but a `String`-returning tap would
/// arrive as a JSON *string*, so the same decode the view path needs applies
/// here (G-VIEW-OUTPUT-JSON-ENCODED). Both are accepted.
fn parse_api_response(raw: &str) -> Option<ApiResponse> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    // A JSON string envelope wrapping the real object.
    let value = match value {
        serde_json::Value::String(ref inner) => {
            serde_json::from_str::<serde_json::Value>(inner).unwrap_or(value)
        }
        other => other,
    };
    serde_json::from_value(value).ok()
}

/// What a plugin's raw response is, by its content type (B364).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawKind {
    /// A script: refused, as `script-src 'self'` would run it.
    Script,
    /// A document that could hold a script (HTML, SVG, XML): sandboxed.
    Document,
    /// Anything else (JSON, text, an image, a download).
    Other,
}

/// The kind of a raw response served as `content_type`. Its essence (before
/// any `;` parameter) is compared without case. Every JavaScript type a
/// browser runs is a script; HTML, XHTML, XML and every `+xml` type are
/// documents.
fn raw_kind(content_type: &str) -> RawKind {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let Some((kind, subtype)) = essence.split_once('/') else {
        return RawKind::Other;
    };
    if subtype.contains("javascript")
        || subtype.contains("ecmascript")
        || matches!(subtype, "jscript" | "livescript")
    {
        return RawKind::Script;
    }
    let document = matches!(
        (kind, subtype),
        ("text", "html" | "xml" | "xsl") | ("application", "xml" | "xhtml+xml")
    ) || subtype.ends_with("+xml");
    if document {
        RawKind::Document
    } else {
        RawKind::Other
    }
}

/// Serve a plugin's body verbatim, with its status and content type.
///
/// Since B364 a raw response may not be a script: `script-src 'self'` would
/// run a plugin's route as a script on any page that loads it, so a
/// JavaScript content type is refused with 500 and a log line. A document
/// type is served under `Content-Security-Policy: sandbox`
/// ([`crate::middleware::security_headers::SandboxedDocument`]), so a
/// plugin's raw HTML runs no script and posts no form. Every raw response
/// carries `X-Content-Type-Options: nosniff`, so a browser never reads one as
/// another type. A plugin page that needs a form or the site's scripts
/// renders in the site theme (`ApiResponse::themed`), under the site's own
/// policy.
fn raw_response(plugin: &str, parsed: ApiResponse) -> Response {
    // A status outside the valid range is a plugin saying something
    // meaningless; serve 500 rather than silently clamping it to a code the
    // plugin never chose.
    let status = status_or_500(parsed.status);
    let content_type = HeaderValue::from_str(&parsed.content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/json"));
    // Classified from its bytes: a value with a non ASCII byte (in a
    // parameter) is a header `to_str` refuses, and must not pass as no type.
    let kind = raw_kind(&String::from_utf8_lossy(content_type.as_bytes()));
    if kind == RawKind::Script {
        tracing::warn!(
            plugin = %plugin,
            content_type = %parsed.content_type,
            "refused a plugin's raw response: a script content type is never served"
        );
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Plugin returned a script, which is not served",
        );
    }

    let mut response = (status, parsed.body).into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if kind == RawKind::Document {
        response
            .extensions_mut()
            .insert(crate::middleware::security_headers::SandboxedDocument);
    }
    apply_plugin_headers(plugin, &parsed.headers, false, &mut response);
    // The plugin's own body, whatever its status: never rewritten into an
    // error page.
    response
        .extensions_mut()
        .insert(crate::middleware::PluginBody);
    response
}

/// Serve a plugin's body as page content inside the site's page template.
///
/// This is the seam a public-facing plugin page needs. `tap_page` output is served
/// as-is by default, which is right for an admin screen and wrong for a page a
/// visitor reaches: it arrives with no navigation, no header and no styling, and a
/// plugin has no way to reproduce those (`page.html` is the theme's, and the
/// site's may not be `page.html` at all).
///
/// The rendering is the same path an item page takes:
/// [`crate::routes::helpers::inject_site_context`] for the site context, then
/// [`crate::theme::ThemeEngine::render_page`] for template resolution, so a site
/// that overrides `page--contact.html` gets its override here too.
///
/// The body is **not** sanitized, exactly as it is not on the raw path — the
/// contract every view tap has. Theming changes what surrounds a plugin's HTML,
/// not what it is.
///
/// A template failure is the one server error page, as it is for every other
/// route: the theme that failed would be needed to make the plugin's body a page.
async fn themed_response(
    state: &AppState,
    session: &Session,
    plugin: &str,
    path: &str,
    mut parsed: ApiResponse,
) -> Response {
    let mut context = tera::Context::new();
    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    // The kernel behaviours the plugin's markup names (`data-behaviour`),
    // attached as a lens's are: each module once, only here. A map among
    // them makes this a page with a map, which may load tiles from the
    // install's tile server and no other; the plugin cannot name another.
    // A plugin's admin page (`page--admin.html`) draws no page behaviours,
    // so it attaches none and gains no tile server: a map there stays its
    // list of places.
    let admin_page = crate::theme::ThemeEngine::is_admin_path(path);
    let (named, stylesheets) = if admin_page {
        Default::default()
    } else {
        (
            crate::display::behaviour::named_in(&parsed.body),
            crate::display::behaviour::stylesheets_named_in(&parsed.body),
        )
    };
    // The plugin's body goes in with the context, so a section menu tile can
    // list its headings; it is read, and given ids, only if one does.
    let sections = crate::content::headings::PageSections::new(std::mem::take(&mut parsed.body));
    crate::routes::helpers::inject_site_context_with_sections(
        state,
        session,
        &viewer,
        &mut context,
        path,
        Some(&sections),
        None,
    )
    .await;
    let (body, headings) = sections.into_parts();
    if !named.is_empty() {
        crate::routes::helpers::merge_page_assets(
            state.theme(),
            &mut context,
            &stylesheets,
            &crate::display::behaviour::scripts(&named),
            state.runtime().map_tiles.as_ref(),
        );
    }
    // A plugin's admin page gets the kernel's own sidebar context, the same
    // one `render_admin_template` builds for a kernel admin page: before this,
    // `page--admin.html` rendered for a plugin path with no `admin_nav` at
    // all, because this function is the one other place that template is
    // reached from and it never set it (BL-162). The rule is
    // `ThemeEngine::is_admin_path`, the same one `render_page` below uses to
    // pick `page--admin.html` as a suggestion and the themed error page uses
    // to decide the same thing.
    let shell = if admin_page {
        crate::routes::helpers::add_site_problems_banner(state, &viewer, &mut context);
        crate::routes::helpers::add_second_factor_banner(state, &viewer, &mut context).await;
        let shell =
            crate::routes::admin_nav::insert_context(state, &viewer, path, &mut context).await;
        // Where this viewer works, and the switcher, as on every kernel
        // admin page (`render_admin_template`).
        if let Some(indicator) =
            crate::routes::stage_ui::admin_indicator(state, &viewer, session, path, &shell).await
        {
            context.insert("admin_stage", &indicator);
        }
        Some(shell)
    } else {
        None
    };
    // The title is the page's heading as well as its `<title>`: a plugin page
    // arrived with no `<h1>` at all, because `render_page` puts the title in the
    // context and the theme's page template only used it in the document title.
    // `page_heading` is how a caller whose content carries no heading of its own
    // asks the template for one — an item or a gather page renders its own, so
    // they do not set it and do not get a second.
    //
    // The title is the plugin's interface text, in English: translated here,
    // in the language the page renders in (the viewer's admin language on an
    // admin path, the request's elsewhere), through the catalog the kernel's
    // own titles use. A title the plugin marked as the site's data is shown
    // as it is, as is every title of a plugin built before the kernel
    // translated them, which had no way to mark one.
    let compiled = state.plugin_runtime().get_plugin(plugin);
    if translates_title(compiled.as_deref().map(|p| &p.info), parsed.title_is_data) {
        let lang = match &shell {
            Some(shell) => shell.lang.clone(),
            None => crate::i18n::current_language().unwrap_or_else(|| state.default_language()),
        };
        parsed.title = plugin_text(state, &lang, &parsed.title);
    }
    if !parsed.title.trim().is_empty() {
        context.insert("page_heading", &parsed.title);
    }

    let mut render = || {
        state
            .theme()
            .render_page(path, &parsed.title, &body, &mut context)
    };
    let rendered = match &shell {
        // In the viewer's admin language, with the heading copied into the
        // title, as every kernel admin page is (`AdminShell::render`).
        Some(shell) => shell
            .scope(render)
            .map(|html| crate::routes::admin_nav::finish_page(&html)),
        None => render(),
    };
    let html = match rendered {
        Ok(html) => match &headings {
            Some(headings) => crate::content::headings::settle(html, headings),
            None => html,
        },
        Err(e) => {
            tracing::error!(
                path = %path,
                error = %e,
                "failed to render a plugin page into the site theme"
            );
            return crate::routes::helpers::render_server_error(
                "This page could not be displayed.",
            );
        }
    };

    let mut response = (status_or_500(parsed.status), html).into_response();
    response
        .extensions_mut()
        .insert(crate::middleware::PluginBody);
    // A themed page is HTML whatever the plugin put in `content_type`.
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    apply_plugin_headers(plugin, &parsed.headers, true, &mut response);
    response
}

/// The plugin API from which the kernel translates a themed page's title.
const TITLES_TRANSLATED_SINCE: (u32, u32) = (0, 108);

/// Whether the kernel translates the title of a themed page the plugin
/// `info` describes returned: not one the plugin marked as data, and not one
/// of a plugin built for an API before [`TITLES_TRANSLATED_SINCE`], which
/// could not mark its data titles and gets its title shown as written.
fn translates_title(info: Option<&crate::plugin::PluginInfo>, title_is_data: bool) -> bool {
    !title_is_data && info.is_some_and(|info| info.declares_api_at_least(TITLES_TRANSLATED_SINCE))
}

/// A plugin's interface string, `source` (English, the msgid), in `lang`
/// from the site's catalog, or as written when the catalog has none. Not a
/// template: no placeholder in it is filled.
fn plugin_text(state: &AppState, lang: &str, source: &str) -> String {
    if source.trim().is_empty() {
        return source.to_string();
    }
    crate::i18n::translate(
        state.locale().map(|l| l.as_ref()),
        lang,
        &crate::i18n::Message::new(source),
        &[],
    )
}

/// The status and `Location` of a redirect the kernel follows, or `None`.
fn redirect_target(
    state: &AppState,
    status: u16,
    location: &str,
) -> Option<(StatusCode, HeaderValue)> {
    let status = StatusCode::from_u16(status)
        .ok()
        .filter(|status| matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308))?;
    let allow_http = state.runtime().site_url.starts_with("http://");
    if !is_safe_location(location, allow_http) {
        return None;
    }
    Some((status, HeaderValue::from_str(location).ok()?))
}

/// The redirect a plugin asked for, or `None`, logged, when its status or
/// location is not one the kernel follows.
fn redirect_response(
    state: &AppState,
    plugin: &str,
    parsed: &ApiResponse,
    location: &str,
) -> Option<Response> {
    let Some((status, value)) = redirect_target(state, parsed.status, location) else {
        // Without the query or fragment: a provider's URL carries session
        // tokens and signatures there.
        let shown = location.split(['?', '#']).next().unwrap_or_default();
        tracing::warn!(
            plugin = %plugin,
            status = parsed.status,
            location = %shown.escape_debug(),
            "refusing a plugin redirect: the status must be 301, 302, 303, 307 or 308 and \
             the location a path on this site, an https:// URL, or an http:// URL on an \
             http:// site"
        );
        return None;
    };
    let mut response = status.into_response();
    response.headers_mut().insert(header::LOCATION, value);
    response
        .extensions_mut()
        .insert(crate::middleware::PluginBody);
    apply_plugin_headers(plugin, &parsed.headers, false, &mut response);
    Some(response)
}

/// Whether a plugin may send a visitor to `location`: a path starting with
/// one `/` (`//` and `/\` are another host to a browser), or an absolute
/// `https://` URL with a host, `http://` too when `allow_http`.
fn is_safe_location(location: &str, allow_http: bool) -> bool {
    if location
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    if let Some(rest) = location.strip_prefix('/') {
        return !rest.starts_with(['/', '\\']);
    }
    let absolute =
        location.starts_with("https://") || allow_http && location.starts_with("http://");
    absolute
        && url::Url::parse(location).is_ok_and(|url| url.host_str().is_some_and(|h| !h.is_empty()))
}

/// Set the headers a plugin asked for that are on `PLUGIN_RESPONSE_HEADERS`
/// and hold no control character. A themed page is not a download, so it
/// takes no `content-disposition`.
///
/// Every `cache-control` the plugin named is appended as its own line,
/// sorted by name then value, for the cache layer to merge
/// (`crate::middleware::edge_cache::merge_plugin_cache_control`, B400h).
/// Public for the edge cache differential test.
pub fn apply_plugin_headers(
    plugin: &str,
    headers: &HashMap<String, String>,
    themed: bool,
    response: &mut Response,
) {
    /// The (plugin, header) pairs already warned about, so a plugin setting a
    /// refused header on every response logs it once per process. Bounded in
    /// entries and name length, because a plugin may make up names from
    /// request data.
    const MAX_WARNED: usize = 1024;
    const MAX_NAME: usize = 64;
    static WARNED: std::sync::Mutex<std::collections::BTreeSet<(String, String)>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());

    // Every `cache-control` the plugin named, whatever the case of the name,
    // reaches the cache layer as its own line, sorted by name then value so
    // the order never depends on the map's: the cache layer merges them
    // (`edge_cache::merge_plugin_cache_control`, B400h).
    let mut cache_control: Vec<(&str, &str, HeaderValue)> = Vec::new();
    for (name, value) in headers {
        let original = name.as_str();
        let name = name.to_ascii_lowercase();
        let Some(&allowed) = PLUGIN_RESPONSE_HEADERS.iter().find(|h| **h == name) else {
            let name: String = name.chars().take(MAX_NAME).collect();
            let first = {
                let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
                warned.len() < MAX_WARNED && warned.insert((plugin.to_string(), name.clone()))
            };
            if first {
                tracing::warn!(plugin = %plugin, header = %name, "ignoring a response header plugins may not set");
            }
            continue;
        };
        if themed && allowed == "content-disposition" {
            continue;
        }
        match HeaderValue::from_str(value) {
            Ok(header_value)
                if allowed == "cache-control" && !value.chars().any(char::is_control) =>
            {
                cache_control.push((original, value, header_value));
            }
            Ok(header_value) if !value.chars().any(char::is_control) => {
                response
                    .headers_mut()
                    .insert(HeaderName::from_static(allowed), header_value);
            }
            _ => tracing::warn!(
                plugin = %plugin,
                header = %name,
                "dropping a response header whose value holds a control character"
            ),
        }
    }
    cache_control.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    for (_, _, header_value) in cache_control {
        response
            .headers_mut()
            .append(header::CACHE_CONTROL, header_value);
    }
}

/// A plugin's status code, or 500 when it named something that is not one.
fn status_or_500(status: u16) -> StatusCode {
    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// A kernel-authored JSON error, distinct in shape from a plugin's own body.
///
/// The `AppError` body every kernel route answers with (`code`, `message`,
/// `request_id`), plus `error` carrying the same string as `message`. Plugin
/// clients written before the shapes were unified read `error`; the key stays
/// beside `message` until 2.0 so they keep working.
pub(super) fn error_response(status: StatusCode, message: &str) -> Response {
    let error = crate::error::AppError::with_status(status, message);
    let mut body = serde_json::to_value(error.body()).unwrap_or_default();
    if let Some(object) = body.as_object_mut() {
        object.insert("error".to_string(), serde_json::Value::from(message));
    }
    let mut response = (status, axum::Json(body)).into_response();
    // A browser gets the error page (or the login form for a 401); a script
    // keeps this body, `error` key included.
    response
        .extensions_mut()
        .insert(crate::middleware::ErrorPage {
            status,
            message: message.to_string(),
        });
    response
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// The closest route is the one axum would choose, so a live block's form
    /// cannot name another plugin's route through a shape of its own plugin's.
    #[test]
    fn the_closest_route_shape_is_the_one_chosen() {
        assert_eq!(closeness("/a/b", "/a/b"), Some(vec![0, 0, 0]));
        assert_eq!(closeness("/a/{}", "/a/b"), Some(vec![0, 0, 1]));
        assert_eq!(closeness("/a/{*}", "/a/b/c"), Some(vec![0, 0, 2]));
        assert_eq!(closeness("/a/{{b}}", "/a/{b}"), Some(vec![0, 0, 0]));
        for (shape, path) in [
            ("/a/b", "/a/b/"),
            ("/a/b", "/a"),
            ("/a/{}", "/a/"),
            ("/a/{}", "/a/b/c"),
            ("/a/{*}", "/a/"),
            ("/a/b", "/a/c"),
        ] {
            assert_eq!(closeness(shape, path), None, "{shape} {path}");
        }
        assert!(closeness("/a/b", "/a/b") < closeness("/a/{}", "/a/b"));
        assert!(closeness("/a/{}", "/a/b") < closeness("/a/{*}", "/a/b"));
    }

    /// The router picks a path before it looks at the method, so a literal
    /// route that takes no `POST` hides a parameter route that does.
    #[test]
    fn a_form_posts_only_where_the_router_takes_a_post() {
        let route = |plugin: &str, method: &str, path: &str| -> MenuDefinition {
            serde_json::from_value(serde_json::json!({
                "plugin": plugin, "method": method, "path": path, "title": "t",
                "callback": "c", "handler_type": API_HANDLER_TYPE,
            }))
            .unwrap()
        };
        let menus = [
            route("seats", "GET", "/events/new"),
            route("seats", "POST", "/events/:id"),
            route("other", "POST", "/events/:slug"),
            route("other", "POST", "/events/list"),
        ];
        let targets = FormTargets::among(&menus, &[]);
        let all = |_: &str| true;
        assert!(targets.posts_to("seats", "/events/7?a=1", all));
        assert!(!targets.posts_to("seats", "/events/new", all));
        assert!(!targets.posts_to("seats", "/events/list", all));
        assert!(!targets.posts_to("seats", "/events/../x", all));
        assert!(!targets.posts_to("other", "/events/7", all));
        assert!(targets.posts_to("other", "/events/7", |name| name == "other"));
    }

    #[test]
    fn a_dot_segment_is_one_however_it_is_written() {
        for dots in [".", "..", "%2e", "%2E.", ".%2e"] {
            assert!(is_dot_segment(dots), "{dots}");
        }
        for plain in ["", "...", "a.", "%2f"] {
            assert!(!is_dot_segment(plain), "{plain}");
        }
    }

    /// A themed page's title is translated for a plugin built for the API
    /// that translates titles, unless it marked the title as data; a plugin
    /// built before, which had no way to mark one, gets every title shown as
    /// it wrote it, so the site's data in one is never looked up.
    #[test]
    fn only_a_plugin_built_knowing_titles_are_translated_has_its_title_translated() {
        let built_for = |api_version: &str| -> crate::plugin::PluginInfo {
            toml::from_str(&format!(
                "name = \"titled\"\ndescription = \"test\"\nversion = \"0.1.0\"\n\
                 api_version = \"{api_version}\"\n"
            ))
            .unwrap()
        };
        assert!(translates_title(Some(&built_for("0.108")), false));
        assert!(translates_title(Some(&built_for("0.109")), false));
        assert!(translates_title(Some(&built_for("1.0")), false));
        assert!(!translates_title(Some(&built_for("0.108")), true));
        assert!(!translates_title(Some(&built_for("0.107")), false));
        assert!(!translates_title(Some(&built_for("0.2")), false));
        assert!(!translates_title(Some(&built_for("nonsense")), false));
        assert!(!translates_title(None, false));
    }

    #[test]
    fn repeated_multipart_names_become_arrays_and_single_names_stay_strings() {
        let fields = [
            ("tag", vec!["a", "b", "c"]),
            ("title", vec!["x"]),
            ("opts[]", vec!["one"]),
            ("_token", vec!["t"]),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.into_iter().map(String::from).collect()))
        .collect();
        let json = multipart_fields_json(fields);
        assert_eq!(json["tag"], serde_json::json!(["a", "b", "c"]));
        assert_eq!(json["title"], serde_json::json!("x"));
        assert_eq!(json["opts[]"], serde_json::json!(["one"]));
        assert!(json.get("_token").is_none());
    }

    /// Run a hand built multipart body through the real reader.
    async fn read_body(parts: &[(&str, Option<&str>, &str)]) -> Result<RawMultipart, Response> {
        let boundary = "B344";
        let mut body = String::new();
        for (name, file, value) in parts {
            body.push_str(&format!("--{boundary}\r\n"));
            match file {
                Some(f) => body.push_str(&format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{f}\"\r\nContent-Type: text/plain\r\n\r\n"
                )),
                None => body.push_str(&format!(
                    "Content-Disposition: form-data; name=\"{name}\"\r\n\r\n"
                )),
            }
            body.push_str(value);
            body.push_str("\r\n");
        }
        body.push_str(&format!("--{boundary}--\r\n"));
        let request = axum::http::Request::post("/")
            .header(
                axum::http::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(axum::body::Body::from(body))
            .expect("request builds");
        let mut multipart = Multipart::from_request(request, &())
            .await
            .expect("multipart parses");
        read_raw_multipart(&mut multipart, 64 << 20).await
    }

    #[tokio::test]
    async fn the_reader_keeps_every_repeated_value_beside_a_file() {
        let raw = read_body(&[
            ("tag", None, "a"),
            ("tag", None, "b"),
            ("file", Some("f.txt"), "bytes"),
            ("tag", None, "c"),
            ("title", None, "x"),
            ("opts[]", None, "only"),
        ])
        .await
        .map_err(|_| "reader refused")
        .expect("reads");
        assert_eq!(raw.files.len(), 1);
        let json = multipart_fields_json(raw.fields);
        assert_eq!(json["tag"], serde_json::json!(["a", "b", "c"]));
        assert_eq!(json["title"], serde_json::json!("x"));
        assert_eq!(json["opts[]"], serde_json::json!(["only"]));
    }

    #[tokio::test]
    async fn the_reader_reports_two_token_values_so_the_gate_refuses_them() {
        let raw = read_body(&[("_token", None, "one"), ("_token", None, "two")])
            .await
            .map_err(|_| "reader refused")
            .expect("reads");
        assert_eq!(raw.token_values, vec!["one", "two"]);
    }

    #[tokio::test]
    async fn the_reader_refuses_text_fields_past_the_body_limit() {
        let big = "v".repeat(MAX_REQUEST_BODY / 2 + 1);
        let refused = read_body(&[("a", None, &big), ("a", None, &big)]).await;
        let status = refused.err().map(|r| r.status());
        assert_eq!(status, Some(StatusCode::PAYLOAD_TOO_LARGE));
    }

    #[test]
    fn a_plugin_form_gets_the_kernels_parts_filled_in() {
        let form = plugin_form(
            "my_plugin",
            serde_json::json!({
                "form_id": "my_plugin_note",
                "method": "get",
                "token": "planted",
                "form_build_id": "planted",
                "elements": {"note": {"type": "textfield", "required": true}}
            }),
            "/my/page",
        )
        .unwrap();
        assert_eq!(
            form.action, "/my/page",
            "the request path when none is given"
        );
        assert_eq!(form.method, "post", "a form the kernel checks is posted");
        assert!(
            form.token.is_empty(),
            "build mints the token, not the plugin"
        );
        assert_ne!(form.form_build_id, "planted");
        assert!(form.elements["note"].required);
    }

    #[test]
    fn a_plugin_form_id_must_carry_the_plugins_name() {
        for form_id in [
            "user_login",
            "other_plugin_note",
            "my_plugin",
            "my_plugin_",
            "my_pluginx_a",
        ] {
            assert!(
                plugin_form("my_plugin", serde_json::json!({ "form_id": form_id }), "/p").is_err(),
                "{form_id} must be refused"
            );
        }
        assert!(
            plugin_form(
                "my_plugin",
                serde_json::json!({"form_id": "my_plugin_a"}),
                "/p"
            )
            .is_ok()
        );
    }

    #[test]
    fn a_plugin_form_must_post_to_this_site() {
        for action in [
            "https://elsewhere.test/x",
            "//elsewhere.test/x",
            "javascript:x",
            "/\\elsewhere",
        ] {
            let value = serde_json::json!({"form_id": "my_plugin_a", "action": action});
            assert!(plugin_form("my_plugin", value, "/p").is_err(), "{action}");
        }
        let value = serde_json::json!({"form_id": "my_plugin_a", "action": "/my/other"});
        assert_eq!(
            plugin_form("my_plugin", value, "/p").unwrap().action,
            "/my/other"
        );
    }

    #[test]
    fn a_form_shown_again_keeps_what_was_posted_except_secrets() {
        let mut form = plugin_form(
            "p",
            serde_json::json!({
                "form_id": "p_f",
                "elements": {
                    "name": {"type": "textfield"},
                    "agree": {"type": "checkbox", "default_value": true},
                    "secret": {"type": "password"},
                    "group": {"type": "fieldset", "children": {"inner": {"type": "textarea", "rows": 2}}}
                }
            }),
            "/p",
        )
        .unwrap();
        let posted = PostedForm(vec![
            ("name".into(), "Ada".into()),
            ("secret".into(), "hunter2".into()),
            ("inner".into(), "nested".into()),
        ]);
        refill(&mut form.elements, &posted);
        assert_eq!(
            form.elements["name"].default_value,
            Some(serde_json::json!("Ada"))
        );
        assert_eq!(
            form.elements["agree"].default_value,
            Some(serde_json::json!(false)),
            "an unticked box comes back unticked"
        );
        assert_eq!(form.elements["secret"].default_value, None);
        assert_eq!(
            form.elements["group"].children["inner"].default_value,
            Some(serde_json::json!("nested"))
        );
    }

    #[test]
    fn a_required_input_left_blank_is_named() {
        let mut state = FormState::new("p_f", "b");
        state.extra.insert(
            FORM_REQUIRED.to_string(),
            serde_json::json!([["name", "Your name"], ["note", "Note"]]),
        );
        let posted = PostedForm(vec![
            ("name".into(), "  ".into()),
            ("note".into(), "x".into()),
        ]);
        let errors = missing_required(&state, &posted);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].field.as_deref(), Some("name"));
        assert_eq!(errors[0].message, "Your name is required.");
    }

    #[test]
    fn only_a_urlencoded_body_naming_one_build_id_is_a_form_post() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        assert!(plugin_form_post(&headers, b"_token=t&_form_build_id=b&x=1").is_some());
        assert!(plugin_form_post(&headers, b"_token=t&x=1").is_none());
        assert!(plugin_form_post(&headers, b"_form_build_id=&x=1").is_none());
        assert!(plugin_form_post(&headers, b"_form_build_id=a&_form_build_id=b").is_none());
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        assert!(plugin_form_post(&headers, b"_form_build_id=b").is_none());
    }

    fn menu(path: &str, method: &str, callback: &str, handler_type: &str) -> MenuDefinition {
        MenuDefinition {
            path: path.to_string(),
            title: "t".into(),
            plugin: "p".into(),
            permission: String::new(),
            callback: callback.to_string(),
            parent: None,
            weight: 0,
            visible: false,
            method: method.to_string(),
            handler_type: handler_type.to_string(),
            local_task: false,
            request_headers: Vec::new(),
        }
    }

    #[test]
    fn menu_paths_translate_to_axum_syntax() {
        assert_eq!(to_axum_path("/argus/stories"), "/argus/stories");
        assert_eq!(
            to_axum_path("/argus/story/:id/react"),
            "/argus/story/{id}/react"
        );
        assert_eq!(to_axum_path("/a/:x/b/:y"), "/a/{x}/b/{y}");
    }

    #[test]
    fn only_state_changing_methods_need_a_token() {
        assert!(!is_state_changing(&Method::GET));
        assert!(!is_state_changing(&Method::HEAD));
        assert!(!is_state_changing(&Method::OPTIONS));
        assert!(is_state_changing(&Method::POST));
        assert!(is_state_changing(&Method::PUT));
        assert!(is_state_changing(&Method::DELETE));
    }

    #[test]
    fn the_router_registers_only_usable_api_entries() {
        // Building must not panic on any of these, and a duplicate must not
        // reach axum's route table (it panics on a conflict, and a plugin must
        // not be able to take the process down).
        let menus = vec![
            menu("/ok", "POST", "handler", "route"),
            menu("/ok", "POST", "handler", "route"), // duplicate
            menu("/page", "GET", "handler", "page"), // not an api entry
            menu("/nocallback", "POST", "", "route"),
            menu("relative", "POST", "handler", "route"),
            menu("/patch", "PATCH", "handler", "route"), // unsupported method
            menu("/ok", "GET", "handler", "route"),      // same path, other method
        ];
        let _router = build_plugin_api_router(&menus, 1024);
    }

    /// A `route` entry declared by `plugin`.
    fn declared(plugin: &str, method: &str, path: &str) -> MenuDefinition {
        MenuDefinition {
            plugin: plugin.to_string(),
            ..menu(path, method, "handler", "route")
        }
    }

    /// BG53: `/group/:id` and `/group/:slug` are one route shape, which axum
    /// registers once. Both plugins' entries are kept, as one served route,
    /// and neither is skipped.
    #[test]
    fn two_plugins_declaring_one_shape_are_one_served_route() {
        let menus = vec![
            declared("plugin_a", "GET", "/group/:id"),
            declared("plugin_b", "GET", "/group/:slug"),
        ];
        let (served, skipped) = served_api_entries(&menus);
        let skipped: Vec<_> = skipped
            .iter()
            .map(|(menu, reason)| format!("{} {}: {reason}", menu.plugin, menu.path))
            .collect();
        assert!(
            skipped.is_empty(),
            "a shared shape is not skipped: {skipped:?}"
        );
        let paths: Vec<_> = served.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths.len(), 1, "one shape is one route: {paths:?}");
        let plugins: Vec<_> = served[0]
            .entries
            .iter()
            .map(|m| m.plugin.as_str())
            .collect();
        assert_eq!(plugins, ["plugin_a", "plugin_b"], "both, in registry order");
        assert_eq!(served[0].shape, "/group/{}");
        assert_eq!(served[0].path, "/group/{id}", "named as first registered");
    }

    /// A path sharing a parameter's place with another plugin's route takes
    /// the name registered there, and its plugin is handed the value under
    /// the name it declared.
    #[test]
    fn a_shared_parameter_is_handed_under_the_declared_name() {
        let menus = vec![
            declared("a", "GET", "/group/:id"),
            declared("b", "GET", "/group/:slug/members"),
            declared("b", "GET", "/group/:slug"),
        ];
        let (served, skipped) = served_api_entries(&menus);
        assert!(skipped.is_empty());
        let paths: Vec<_> = served.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, ["/group/{id}", "/group/{id}/members"]);
        let candidate = Candidate::new(&menus[1], "/group/{id}/members");
        let params = HashMap::from([("id".to_string(), "x".to_string())]);
        assert_eq!(
            candidate.handed(params.clone()),
            HashMap::from([("slug".to_string(), "x".to_string())])
        );
        let same = Candidate::new(&menus[0], "/group/{id}");
        assert_eq!(same.handed(params.clone()), params, "no rename, as given");
    }

    /// A plugin's second entry for one method and shape is skipped; another
    /// method of the same shape is not.
    #[test]
    fn one_plugin_declaring_a_shape_twice_is_skipped_once() {
        let menus = vec![
            declared("a", "GET", "/x/:id"),
            declared("a", "GET", "/x/:key"),
            declared("a", "POST", "/x/:key"),
        ];
        let (served, skipped) = served_api_entries(&menus);
        assert_eq!(served.len(), 2);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].0.path, "/x/:key");
        assert_eq!(skipped[0].1, "duplicate method and path");
    }

    /// `routes`' paths answering GET, as the kernel's would.
    fn kernel_of(paths: &[&str]) -> Router {
        let mut router = Router::new();
        for path in paths {
            router = router.route(path, axum::routing::get(|| async { "kernel" }));
        }
        router
    }

    /// The probe says which paths the kernel answers without running a
    /// handler: the same shape, a catch all over it, or another method at the
    /// path (405), but not a literal beside a parameter.
    #[test]
    fn the_kernel_probe_answers_for_the_kernels_paths() {
        let probe = KernelProbe::new(&kernel_of(&[
            "/user/login",
            "/item/{id}",
            "/static/{*path}",
        ]));
        assert!(probe.claims("GET", "/user/login"));
        assert!(probe.claims("POST", "/user/login"), "another method: 405");
        assert!(probe.claims("GET", "/item/{slug}"), "one shape");
        assert!(probe.claims("GET", "/static/{name}"), "under a catch all");
        assert!(
            !probe.claims("GET", "/user/{name}"),
            "a literal is not a shape"
        );
        assert!(!probe.claims("GET", "/free/{x}"));
        assert!(!KernelProbe::new(&Router::new()).claims("GET", "/user/login"));
    }

    /// A plugin route on a kernel path, or one axum refuses beside the
    /// gather routes, is skipped with the reason; the rest are served.
    #[test]
    fn a_route_the_kernel_or_a_gather_serves_is_skipped() {
        let probe = KernelProbe::new(&kernel_of(&["/user/login"]));
        let gather: Router<AppState> =
            Router::new().route("/trips/{year}", axum::routing::get(|| async { "gather" }));
        let menus = vec![
            declared("a", "GET", "/user/login"),
            declared("a", "GET", "/trips/:id"),
            declared("a", "GET", "/probe/:id"),
        ];
        let built = build_plugin_routes(
            &menus,
            1024,
            &RouteChecks {
                kernel: Some(&probe),
                beside: Some(gather),
            },
        );
        let skipped: Vec<_> = built
            .skipped
            .iter()
            .map(|s| (s.path.as_str(), s.reason.as_str()))
            .collect();
        assert_eq!(
            skipped,
            [("/user/login", KERNEL_PATH), ("/trips/:id", BESIDE_PATH)]
        );
        assert!(built.router.has_routes(), "/probe/{{id}} is served");
    }

    /// Recorded for decision 1 of BG53, tried against axum 0.8 (matchit
    /// 0.8): a catch all and a parameter at one place are two shapes, but
    /// axum refuses to register them side by side, so the one registered
    /// second is skipped, never a panic. Two catch alls under two names are
    /// one shape, served by one route.
    #[test]
    fn a_catch_all_beside_a_parameter_conflicts_and_is_skipped() {
        let menus = vec![
            declared("a", "GET", "/attachments/:id"),
            declared("b", "GET", "/attachments/{*rest}"),
            declared("c", "GET", "/attachments/{*path}"),
        ];
        let (served, _) = served_api_entries(&menus);
        let shapes: Vec<_> = served.iter().map(|s| s.shape.as_str()).collect();
        assert_eq!(shapes, ["/attachments/{}", "/attachments/{*}"]);
        let built = build_plugin_routes(&menus, 1024, &RouteChecks::default());
        let skipped: Vec<_> = built
            .skipped
            .iter()
            .map(|s| (s.plugin.as_str(), s.reason.as_str()))
            .collect();
        assert_eq!(skipped, [("b", REFUSED_PATH), ("c", REFUSED_PATH)]);

        let reversed = vec![
            declared("b", "GET", "/attachments/{*rest}"),
            declared("a", "GET", "/attachments/:id"),
        ];
        let built = build_plugin_routes(&reversed, 1024, &RouteChecks::default());
        let skipped: Vec<_> = built.skipped.iter().map(|s| s.plugin.as_str()).collect();
        assert_eq!(skipped, ["a"], "the first registered keeps its place");
    }

    /// A kernel route of one segment does not claim a plugin's catch all at
    /// the same place: the kernel answers `/item/a`, the plugin `/item/a/b`.
    /// A kernel catch all does claim it.
    #[test]
    fn a_kernel_route_under_a_plugin_catch_all_leaves_it_served() {
        let probe = KernelProbe::new(&kernel_of(&["/item/{id}", "/static/{*path}"]));
        assert!(!probe.claims("GET", "/item/{*rest}"));
        assert!(probe.claims("GET", "/static/{*rest}"));
        let built = build_plugin_routes(
            &[declared("a", "GET", "/item/{*rest}")],
            1024,
            &RouteChecks {
                kernel: Some(&probe),
                beside: None,
            },
        );
        assert!(built.skipped.is_empty(), "{:?}", built.skipped);
    }

    /// A parameter name taken earlier in a path is not reused later in it:
    /// `/pair/:left/:id` after `/pair/:id` is registered `/pair/{id}/{id_2}`,
    /// axum hands over both values, and the plugin gets each under its own
    /// name.
    #[tokio::test]
    async fn a_name_taken_earlier_in_a_path_hands_over_both_values() {
        let menus = vec![
            declared("a", "GET", "/pair/:id"),
            declared("a", "GET", "/pair/:left/:id"),
        ];
        let (served, skipped) = served_api_entries(&menus);
        assert!(skipped.is_empty());
        let paths: Vec<_> = served.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, ["/pair/{id}", "/pair/{id}/{id_2}"]);

        let router: Router = Router::new().route(
            &served[1].path,
            axum::routing::get(|Path(params): Path<HashMap<String, String>>| async move {
                let mut pairs: Vec<_> = params.into_iter().collect();
                pairs.sort();
                format!("{pairs:?}")
            }),
        );
        let response = tower::ServiceExt::oneshot(
            router,
            axum::http::Request::get("/pair/a/b")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let params: HashMap<String, String> = HashMap::from([
            ("id".to_string(), "a".to_string()),
            ("id_2".to_string(), "b".to_string()),
        ]);
        assert_eq!(
            String::from_utf8_lossy(&body),
            r#"[("id", "a"), ("id_2", "b")]"#
        );
        let candidate = Candidate::new(&menus[1], &served[1].path);
        assert_eq!(
            candidate.handed(params),
            HashMap::from([
                ("left".to_string(), "a".to_string()),
                ("id".to_string(), "b".to_string()),
            ])
        );
    }

    /// A gather at a path under one method takes only that method from the
    /// plugin routes there: another method at the path is served, and the
    /// two merge.
    #[test]
    fn a_gather_at_one_method_leaves_the_others_served() {
        let gather: Router<AppState> =
            Router::new().route("/trips", axum::routing::get(|| async { "gather" }));
        let menus = vec![
            declared("a", "GET", "/trips"),
            declared("a", "POST", "/trips"),
        ];
        let built = build_plugin_routes(
            &menus,
            1024,
            &RouteChecks {
                kernel: None,
                beside: Some(gather.clone()),
            },
        );
        let skipped: Vec<_> = built
            .skipped
            .iter()
            .map(|s| (s.method.as_str(), s.reason.as_str()))
            .collect();
        assert_eq!(skipped, [("GET", BESIDE_PATH)]);
        assert!(built.router.has_routes(), "POST /trips is served");
        let merged =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| gather.merge(built.router)));
        assert!(
            merged.is_ok(),
            "the gather's GET and the plugin's POST merge"
        );
    }

    /// A path with an empty or stray brace is skipped as malformed, in
    /// either order, and never grouped with the well formed route whose
    /// shape it would otherwise share.
    #[test]
    fn a_malformed_path_is_skipped_and_never_grouped() {
        for menus in [
            vec![
                declared("x", "GET", "/x/{}"),
                declared("y", "GET", "/x/:id"),
            ],
            vec![
                declared("y", "GET", "/x/:id"),
                declared("x", "GET", "/x/{}"),
            ],
        ] {
            let (served, skipped) = served_api_entries(&menus);
            let skipped: Vec<_> = skipped
                .iter()
                .map(|(m, r)| (m.plugin.as_str(), *r))
                .collect();
            assert_eq!(skipped, [("x", "malformed path")]);
            let served: Vec<Vec<&str>> = served
                .iter()
                .map(|s| s.entries.iter().map(|m| m.plugin.as_str()).collect())
                .collect();
            assert_eq!(served, [vec!["y"]]);
        }
        for path in ["/x/:", "/x/{*}", "/x/a{b", "/x/{a}b"] {
            let menus = [declared("x", "GET", path)];
            let (served, skipped) = served_api_entries(&menus);
            assert!(served.is_empty(), "{path} served");
            assert_eq!(skipped[0].1, "malformed path", "{path}");
        }
        let menus = [declared("x", "GET", "/x/{{a}}")];
        let (served, _) = served_api_entries(&menus);
        assert_eq!(served.len(), 1, "a doubled brace is a literal brace");
    }

    /// A shape two plugins declare counts as shared only when the router
    /// serves it: a route both declare at a kernel path is served by neither.
    #[test]
    fn a_shape_the_router_skips_is_shared_by_no_one() {
        let probe = KernelProbe::new(&kernel_of(&["/kernel-page"]));
        let menus = vec![
            declared("a", "GET", "/kernel-page"),
            declared("b", "GET", "/kernel-page"),
            declared("a", "GET", "/probe/:id"),
            declared("b", "GET", "/probe/:slug"),
        ];
        let skipped = build_plugin_routes(
            &menus,
            1024,
            &RouteChecks {
                kernel: Some(&probe),
                beside: None,
            },
        )
        .skipped;
        assert_eq!(
            shapes_shared_with(&menus, "b", &skipped),
            [("a".to_string(), "GET /probe/{id}".to_string())]
        );
        assert_eq!(
            shapes_shared_with(&menus, "b", &[]).len(),
            2,
            "both, with nothing skipped"
        );
    }

    /// The API document leaves out a plugin route the router skipped.
    #[test]
    fn the_api_document_lists_only_routes_the_router_serves() {
        let menus = vec![
            declared("a", "GET", "/attachments/:id"),
            declared("b", "GET", "/attachments/{*rest}"),
        ];
        let paths = |doc: &serde_json::Value| -> Vec<String> {
            doc["paths"]
                .as_object()
                .map(|paths| {
                    paths
                        .keys()
                        .filter(|p| p.starts_with("/attachments/"))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        };
        let skipped = build_plugin_routes(&menus, 1024, &RouteChecks::default()).skipped;
        let document =
            crate::routes::route_metadata::RouteRegistry::openapi_document(&menus, &skipped);
        assert_eq!(paths(&document), ["/attachments/{id}"]);
        let unfiltered =
            crate::routes::route_metadata::RouteRegistry::openapi_document(&menus, &[]);
        assert_eq!(paths(&unfiltered).len(), 2, "both, before the build");
    }

    /// Two plugins of one shape on one site are warned about once per site
    /// and shape, whatever the number of requests.
    #[test]
    fn two_plugins_on_one_site_are_warned_about_once_per_site_and_shape() {
        let (one, two) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
        let shape = format!("GET /warn-once-{one}/{{}}");
        assert!(first_shared_on(one, &shape));
        assert!(!first_shared_on(one, &shape));
        assert!(!first_shared_on(one, &shape));
        assert!(first_shared_on(two, &shape), "another site");
        assert!(first_shared_on(one, "GET /another/{}"), "another shape");
    }

    /// BG53: no combination of plugin routes panics the router build: axum
    /// panics on a conflict, and a plugin must not take the process down.
    #[test]
    fn no_combination_of_plugin_routes_panics_the_router_build() {
        let cases: Vec<(&str, Vec<MenuDefinition>)> = vec![
            (
                "one shape under two names",
                vec![
                    declared("a", "GET", "/group/:id"),
                    declared("b", "GET", "/group/:slug"),
                ],
            ),
            (
                "one shape under two names, two methods",
                vec![
                    declared("a", "GET", "/group/:id"),
                    declared("b", "POST", "/group/:slug"),
                ],
            ),
            (
                "a parameter and a deeper path under another name",
                vec![
                    declared("a", "GET", "/group/:id"),
                    declared("a", "GET", "/group/:id/content"),
                    declared("b", "GET", "/group/:slug/members"),
                ],
            ),
            (
                "a catch all against a parameter",
                vec![
                    declared("a", "GET", "/files/:id"),
                    declared("b", "GET", "/files/{*rest}"),
                ],
            ),
            (
                "a parameter against a catch all",
                vec![
                    declared("a", "GET", "/files/{*rest}"),
                    declared("b", "GET", "/files/:id"),
                ],
            ),
            (
                "two catch alls under two names",
                vec![
                    declared("a", "GET", "/files/{*rest}"),
                    declared("b", "GET", "/files/{*path}"),
                ],
            ),
            (
                "one plugin, one shape twice",
                vec![
                    declared("a", "GET", "/x/:id"),
                    declared("a", "GET", "/x/:key"),
                ],
            ),
            (
                "a parameter in braces and one with a colon",
                vec![
                    declared("a", "GET", "/y/{id}"),
                    declared("b", "GET", "/y/:slug"),
                ],
            ),
            (
                "an old style catch all",
                vec![declared("a", "GET", "/old/*rest")],
            ),
            ("a bare colon", vec![declared("a", "GET", "/bare/:")]),
            (
                "an empty parameter",
                vec![declared("a", "GET", "/empty/{}")],
            ),
            (
                "a parameter inside a segment",
                vec![
                    declared("a", "GET", "/w/{id}.json"),
                    declared("b", "GET", "/w/:slug"),
                ],
            ),
            (
                "a literal beside a parameter",
                vec![
                    declared("a", "GET", "/v/new"),
                    declared("b", "GET", "/v/:id"),
                ],
            ),
            (
                "a name repeated in one path",
                vec![declared("a", "GET", "/r/:id/s/:id")],
            ),
        ];
        for (case, menus) in cases {
            let built = std::thread::spawn(move || {
                let _router = build_plugin_api_router(&menus, 1024);
            })
            .join();
            assert!(built.is_ok(), "the router build panicked: {case}");
        }
    }

    /// The defect two shipped plugins had: a callback on a page-style entry. The
    /// path 404s and the handler function is dead code, and nothing said so.
    #[test]
    fn a_page_entry_with_a_callback_is_reported_as_unreachable() {
        let menus = vec![
            MenuDefinition {
                path: "/rss/insights.xml".to_string(),
                title: "RSS".to_string(),
                plugin: "trovato_feeds".to_string(),
                permission: String::new(),
                callback: "feed_insights".to_string(),
                parent: None,
                weight: 0,
                visible: true,
                method: "GET".to_string(),
                handler_type: "page".to_string(),
                local_task: false,
                request_headers: Vec::new(),
            },
            MenuDefinition {
                path: "/tpa/notes".to_string(),
                title: "Notes".to_string(),
                plugin: "test_plugin_api".to_string(),
                permission: String::new(),
                callback: "list_notes".to_string(),
                parent: None,
                weight: 0,
                visible: true,
                method: "GET".to_string(),
                handler_type: "route".to_string(),
                local_task: false,
                request_headers: Vec::new(),
            },
            MenuDefinition {
                path: "/admin/config/seo".to_string(),
                title: "SEO".to_string(),
                plugin: "trovato_seo".to_string(),
                permission: "administer seo".to_string(),
                callback: String::new(),
                parent: None,
                weight: 0,
                visible: true,
                method: "GET".to_string(),
                handler_type: "page".to_string(),
                local_task: false,
                request_headers: Vec::new(),
            },
        ];

        let reported = unreachable_callbacks(&menus);

        assert_eq!(
            reported,
            vec![("trovato_feeds".to_string(), "/rss/insights.xml".to_string())],
            "only the page entry that names a callback is unreachable"
        );
    }

    /// A whitespace-only callback is not a declaration, and must not be reported:
    /// the router skips it for the same reason.
    #[test]
    fn a_blank_callback_is_not_reported() {
        let menus = vec![MenuDefinition {
            path: "/blank".to_string(),
            title: "Blank".to_string(),
            plugin: "p".to_string(),
            permission: String::new(),
            callback: "   ".to_string(),
            parent: None,
            weight: 0,
            visible: true,
            method: "GET".to_string(),
            handler_type: "page".to_string(),
            local_task: false,
            request_headers: Vec::new(),
        }];

        assert!(unreachable_callbacks(&menus).is_empty());
    }

    #[test]
    fn only_a_site_path_or_an_https_url_is_a_safe_location() {
        for (location, allow_http, safe) in [
            ("/thanks", false, true),
            ("/", false, true),
            ("https://pay.example.com/c/1", false, true),
            ("http://pay.example.com/c/1", true, true),
            ("http://pay.example.com/c/1", false, false),
            ("//evil.example", false, false),
            ("/\\evil.example", false, false),
            ("javascript:alert(1)", false, false),
            ("ftp://x", false, false),
            ("https://", false, false),
            ("thanks", false, false),
            ("/a b", false, false),
            ("/a\r\nSet-Cookie: x=1", false, false),
            ("https://pay.example.com/\u{2028}", false, false),
        ] {
            assert_eq!(is_safe_location(location, allow_http), safe, "{location:?}");
        }
    }

    #[test]
    fn only_allowed_headers_without_control_characters_are_served() {
        let headers: HashMap<String, String> = [
            ("cache-control", "no-cache"),
            ("etag", "\"a\u{85}b\""),
            ("link", "</a>\r\nSet-Cookie: x=1"),
            ("set-cookie", "x=1"),
            ("content-disposition", "attachment"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
        let mut response = ().into_response();
        apply_plugin_headers("p", &headers, true, &mut response);
        let served: Vec<&str> = response.headers().keys().map(|n| n.as_str()).collect();
        assert_eq!(served, ["cache-control"]);
    }

    #[test]
    fn every_cache_control_a_plugin_names_reaches_the_cache_layer_in_a_fixed_order() {
        let headers: HashMap<String, String> = [
            ("cache-control", "max-age=60"),
            ("Cache-Control", "public"),
            ("CACHE-CONTROL", "s-maxage=30"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
        let mut response = ().into_response();
        apply_plugin_headers("p", &headers, false, &mut response);
        let served: Vec<&str> = response
            .headers()
            .get_all(header::CACHE_CONTROL)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(served, ["s-maxage=30", "public", "max-age=60"]);
    }

    #[test]
    fn declared_request_headers_are_lowercased_and_credentials_refused() {
        let mut declared: Vec<String> =
            ["Accept-Language", "accept-language", "Cookie", "bad name"]
                .map(String::from)
                .to_vec();
        declared.extend((0..20).map(|i| format!("x-h{i}")));
        let (kept, refused) = declared_request_headers(&declared);
        assert_eq!(kept.len(), MAX_REQUEST_HEADERS);
        assert_eq!(kept[0], "accept-language");
        assert_eq!(
            refused
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            [
                "cookie", "bad name", "x-h15", "x-h16", "x-h17", "x-h18", "x-h19"
            ]
        );
    }

    #[test]
    fn a_plugin_response_is_parsed_from_either_envelope() {
        let object = r#"{"status":201,"body":"{\"ok\":true}","content_type":"application/json"}"#;
        let response = raw_response("p", parse_api_response(object).expect("object envelope"));
        assert_eq!(response.status(), StatusCode::CREATED);

        // What a `String`-returning tap would produce.
        let wrapped = serde_json::to_string(object).unwrap();
        let response = raw_response("p", parse_api_response(&wrapped).expect("string envelope"));
        assert_eq!(response.status(), StatusCode::CREATED);

        assert!(parse_api_response("not json").is_none());
        assert!(parse_api_response(r#"{"nope":1}"#).is_none());
    }

    #[test]
    fn a_response_carries_messages_and_an_older_one_has_none() {
        let older = r#"{"status":200,"body":"","content_type":"application/json"}"#;
        assert!(
            parse_api_response(older)
                .expect("parses")
                .messages()
                .is_empty()
        );

        let raw = r#"{"status":200,"body":"","messages":[
            {"level":"error","text":"No."},{"level":"shout","text":"Hm."},{"text":"Ok."}]}"#;
        let parsed = parse_api_response(raw).expect("parses");
        let levels: Vec<_> = parsed.messages().iter().map(|m| m.level).collect();
        use trovato_sdk::types::MessageLevel;
        assert_eq!(
            levels,
            vec![
                MessageLevel::Error,
                MessageLevel::Status,
                MessageLevel::Status
            ],
            "an unknown or missing level is a status message"
        );

        let sent = ApiResponse::with_status(200, "")
            .with_message(trovato_sdk::types::StatusMessage::warning("Look."));
        let parsed = parse_api_response(&serde_json::to_string(&sent).unwrap()).unwrap();
        assert_eq!(parsed.messages(), sent.messages());
    }

    #[test]
    fn an_out_of_range_status_does_not_panic() {
        let raw = r#"{"status":9999,"body":"","content_type":"application/json"}"#;
        let response = raw_response("p", parse_api_response(raw).expect("parses"));
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn a_missing_content_type_defaults_to_json() {
        let raw = r#"{"status":200,"body":"{}"}"#;
        let response = raw_response("p", parse_api_response(raw).expect("parses"));
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/json"
        );
    }

    /// Theming is opt-in, so a response that does not ask for it is not themed —
    /// which is what keeps every existing admin screen and JSON endpoint byte
    /// identical.
    #[test]
    fn a_response_that_does_not_ask_for_the_theme_does_not_get_it() {
        let raw = r#"{"status":200,"body":"<p>hi</p>","content_type":"text/html"}"#;
        let parsed = parse_api_response(raw).expect("parses");
        assert!(!parsed.theme, "theme must default to false");

        // And the whole existing corpus of plugin responses predates the field.
        let older = r#"{"status":200,"body":"{}"}"#;
        assert!(!parse_api_response(older).expect("parses").theme);
    }

    #[test]
    fn a_response_can_ask_for_the_theme_and_carry_a_title() {
        let raw = r#"{"status":200,"body":"<p>hi</p>","content_type":"text/html","theme":true,"title":"Contact"}"#;
        let parsed = parse_api_response(raw).expect("parses");
        assert!(parsed.theme);
        assert_eq!(parsed.title, "Contact");
    }

    /// The SDK constructor and the wire format have to agree, or a plugin asks for
    /// theming and the kernel does not hear it.
    #[test]
    fn the_sdk_themed_constructor_serializes_to_what_the_kernel_reads() {
        let response = ApiResponse::themed("Contact", "<p>hi</p>");
        let json = serde_json::to_string(&response).expect("serialize");

        let parsed = parse_api_response(&json).expect("parses");
        assert!(parsed.theme);
        assert_eq!(parsed.title, "Contact");
        assert_eq!(parsed.body, "<p>hi</p>");
        assert_eq!(parsed.status, 200);
    }

    #[test]
    fn a_themed_response_can_carry_a_status_of_its_own() {
        let response = ApiResponse::themed_with_status(422, "Try again", "<p>bad input</p>");
        let json = serde_json::to_string(&response).expect("serialize");

        let parsed = parse_api_response(&json).expect("parses");
        assert!(parsed.theme);
        assert_eq!(parsed.status, 422);
        assert_eq!(parsed.title, "Try again");
    }

    fn raw(content_type: &str) -> Response {
        raw_response(
            "p",
            parse_api_response(
                &serde_json::json!({"status": 200, "body": "x", "content_type": content_type})
                    .to_string(),
            )
            .expect("parses"),
        )
    }

    #[test]
    fn a_raw_script_is_refused() {
        for content_type in [
            "application/javascript",
            "text/javascript; charset=utf-8",
            "TEXT/JavaScript",
            "application/x-javascript",
            "text/ecmascript",
            "text/jscript",
            // A non ASCII byte in a parameter makes the header value one
            // `to_str` refuses; the type is still read.
            "text/javascript; x=\"é\"",
        ] {
            let response = raw(content_type);
            assert_eq!(
                response.status(),
                StatusCode::INTERNAL_SERVER_ERROR,
                "{content_type}"
            );
            assert_ne!(
                response.headers().get(header::CONTENT_TYPE).unwrap(),
                content_type,
                "{content_type}"
            );
        }
    }

    #[test]
    fn a_raw_document_is_sandboxed_and_every_raw_response_is_nosniff() {
        for content_type in [
            "text/html; charset=utf-8",
            "image/svg+xml",
            "application/xhtml+xml",
            "text/xml",
            "application/xml",
            "text/html; x=\"é\"",
            "application/atom+xml",
        ] {
            let response = raw(content_type);
            assert_eq!(response.status(), StatusCode::OK, "{content_type}");
            assert!(
                response
                    .extensions()
                    .get::<crate::middleware::security_headers::SandboxedDocument>()
                    .is_some(),
                "{content_type}"
            );
            assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        }
        for content_type in ["application/json", "text/plain", "image/png", "text/csv"] {
            let response = raw(content_type);
            assert_eq!(response.status(), StatusCode::OK, "{content_type}");
            assert!(
                response
                    .extensions()
                    .get::<crate::middleware::security_headers::SandboxedDocument>()
                    .is_none(),
                "{content_type}"
            );
            assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        }
    }

    /// B364: a path the kernel serves is the kernel's under every method, so
    /// a plugin route there under a method the kernel does not serve is
    /// skipped too.
    #[test]
    fn a_route_at_a_kernel_path_is_skipped_under_any_method() {
        let probe = KernelProbe::new(&kernel_of(&["/user/login", "/item/{id}"]));
        assert!(probe.claims_path("/user/login"));
        assert!(probe.claims_path("/item/{slug}"));
        assert!(!probe.claims_path("/free"));
        let menus = vec![
            declared("a", "DELETE", "/user/login"),
            declared("a", "PUT", "/item/:id"),
            declared("a", "DELETE", "/free"),
        ];
        let built = build_plugin_routes(
            &menus,
            1024,
            &RouteChecks {
                kernel: Some(&probe),
                beside: None,
            },
        );
        let skipped: Vec<_> = built
            .skipped
            .iter()
            .map(|s| (s.method.as_str(), s.path.as_str(), s.reason.as_str()))
            .collect();
        assert_eq!(
            skipped,
            [
                ("DELETE", "/user/login", KERNEL_PATH),
                ("PUT", "/item/:id", KERNEL_PATH)
            ]
        );
        assert!(built.router.has_routes(), "DELETE /free is served");
    }

    /// B364: under `/user` nothing is a plugin's; under another reserved
    /// prefix a free path is served only under a segment naming the plugin,
    /// or where the in tree inventory granted it.
    #[test]
    fn a_route_under_a_reserved_prefix_is_served_only_where_it_names_its_plugin() {
        let menus = vec![
            declared("trovato_widgets", "GET", "/user/widgets"),
            declared("trovato_widgets", "GET", "/user"),
            declared("trovato_widgets", "GET", "/admin/people/export"),
            declared("trovato_widgets", "POST", "/api/v1/widget-sync"),
            declared("trovato_widgets", "GET", "/oauth/widgets-extra"),
            declared("trovato_widgets", "GET", "/admin/config/widgets"),
            declared(
                "trovato_widgets",
                "GET",
                "/admin/config/trovato-widgets/:id",
            ),
            declared("trovato_widgets", "GET", "/widgets"),
            // Another plugin's grant is not this one's.
            declared("trovato_widgets", "GET", "/admin/structure/books/x"),
            declared("trovato_book", "GET", "/admin/structure/books/:book"),
        ];
        let built = build_plugin_routes(&menus, 1024, &RouteChecks::default());
        let skipped: Vec<_> = built
            .skipped
            .iter()
            .map(|s| (s.path.as_str(), s.reason.as_str()))
            .collect();
        assert_eq!(
            skipped,
            [
                ("/user/widgets", ACCOUNT_PATH),
                ("/user", ACCOUNT_PATH),
                ("/admin/people/export", RESERVED_PATH),
                ("/api/v1/widget-sync", RESERVED_PATH),
                ("/oauth/widgets-extra", RESERVED_PATH),
                ("/admin/structure/books/x", RESERVED_PATH),
            ]
        );
    }

    /// A route starting with a parameter or a catch all would match free
    /// paths under `/user` and `/admin`, so it is skipped.
    #[test]
    fn a_route_starting_with_a_parameter_is_skipped() {
        let menus = vec![
            declared("trovato_widgets", "GET", "/:section/widgets"),
            declared("trovato_widgets", "GET", "/{*rest}"),
            declared("trovato_widgets", "GET", "/widgets/:id"),
        ];
        let built = build_plugin_routes(&menus, 1024, &RouteChecks::default());
        let skipped: Vec<_> = built
            .skipped
            .iter()
            .map(|s| (s.path.as_str(), s.reason.as_str()))
            .collect();
        assert_eq!(
            skipped,
            [
                ("/:section/widgets", LEADING_PARAMETER),
                ("/{*rest}", LEADING_PARAMETER),
            ]
        );
    }

    /// One plugin granted a reserved route and one refused it, in either
    /// registry order: the router serves the granted one, the groups every
    /// other reader builds (the OpenAPI document, a site's enabling) hold it
    /// alone, and neither counts the refused plugin as sharing it.
    #[test]
    fn a_refused_plugin_leaves_a_granted_shared_route_whole() {
        let granted = declared("trovato_book", "GET", "/admin/structure/books/:book");
        let refused = declared("trovato_widgets", "GET", "/admin/structure/books/:id");
        for menus in [
            vec![granted.clone(), refused.clone()],
            vec![refused.clone(), granted.clone()],
        ] {
            let built = build_plugin_routes(&menus, 1024, &RouteChecks::default());
            assert_eq!(built.skipped.len(), 1);
            assert_eq!(built.skipped[0].plugin, "trovato_widgets");
            assert_eq!(built.skipped[0].reason, RESERVED_PATH);
            let (served, _) = served_api_entries(&menus);
            assert_eq!(served.len(), 1);
            assert_eq!(served[0].menu.plugin, "trovato_book");
            assert_eq!(served[0].entries.len(), 1);
            assert!(!not_routed(&served[0], &built.skipped));
            assert!(shapes_shared_with(&menus, "trovato_book", &built.skipped).is_empty());
            assert!(shapes_shared_with(&menus, "trovato_widgets", &built.skipped).is_empty());
        }
    }

    /// A plugin called by the short name of a shipped one, or by a word in
    /// its path, gets none of its reserved paths (B366).
    #[test]
    fn a_bare_name_takes_no_shipped_plugins_path() {
        for (plugin, path) in [
            ("books", "/admin/structure/books/:book"),
            ("group_types", "/admin/structure/group-types"),
            ("external_login", "/admin/config/external-login/:provider"),
        ] {
            let menu = declared(plugin, "POST", path);
            assert_eq!(
                reserved_reason(&menu, path),
                Some(RESERVED_PATH),
                "{plugin}"
            );
        }
        // Its own segment below a granted prefix is still its own.
        let path = "/admin/structure/books/widgets";
        assert_eq!(
            reserved_reason(&declared("widgets", "GET", path), path),
            None
        );

        let path = "/admin/config/content/doc-ingest";
        let shipped = declared("trovato_doc_ingest", "GET", path);
        let bare = declared("doc_ingest", "GET", path);
        let free = declared("doc_ingest", "GET", "/doc-ingest");
        let menus = [bare.clone(), shipped, free];
        let (served, skipped) = served_api_entries(&menus);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].1, SHIPPED_PATH);
        let serving: Vec<&str> = served
            .iter()
            .flat_map(|entry| &entry.entries)
            .map(|menu| menu.plugin.as_str())
            .collect();
        assert_eq!(serving, ["trovato_doc_ingest", "doc_ingest"]);
        // Where the shipped plugin does not run the path is the other's.
        assert!(served_api_entries(&[bare]).1.is_empty());
    }

    /// Every in tree plugin route under a reserved prefix today is served:
    /// the inventory in the B364 pull request.
    #[test]
    fn the_in_tree_plugins_keep_their_reserved_paths() {
        let inventory = [
            ("trovato_book", "/admin/structure/books"),
            ("trovato_book", "/admin/structure/books/:book/remove"),
            ("trovato_doc_ingest", "/admin/config/content/doc-ingest"),
            (
                "trovato_doc_ingest",
                "/admin/config/content/doc-ingest/:id/remove",
            ),
            ("trovato_groups", "/admin/structure/group-types"),
            ("trovato_groups", "/admin/structure/group-types/:type"),
            ("trovato_oidc_login", "/admin/config/external-login"),
            (
                "trovato_oidc_login",
                "/admin/config/external-login/:provider",
            ),
            ("trovato_semantic", "/admin/config/search/semantic"),
            ("trovato_semantic", "/admin/config/search/semantic/backfill"),
            ("test_plugin_api", "/admin/tpa/dashboard"),
        ];
        for (plugin, path) in inventory {
            assert_eq!(
                reserved_reason(&declared(plugin, "GET", path), path),
                None,
                "{plugin} {path}"
            );
        }
    }
}
