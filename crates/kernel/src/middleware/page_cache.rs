//! The shared page cache's request flow (B313).
//!
//! [`page_cache_lookup`] sits directly outside `negotiate_language` and inside
//! `check_maintenance` (in `main.rs` and in the test harness), so a hit has
//! already passed the rate limit, installation and maintenance gates. On a
//! miss it only remembers the entry key and the purge counter on the
//! response; `store_after_render`, called by the `edge_cache` middleware
//! once the response is final (the session layer's `Set-Cookie` included),
//! stores it when the one shareability rule (`edge_cache::DecisionInput`)
//! allows. See `cache::page` for the storage and `docs/deployment/cdn.md`.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    body::{Body, HttpBody, to_bytes},
    extract::{ConnectInfo, State},
    http::{HeaderName, HeaderValue, Method, Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::cache::page::{self, Lookup, MAX_BODY_BYTES, PageCache};
use crate::edge_cache::tags::{self, SITE};
use crate::middleware::edge_cache::{DecisionInput, request_facts, request_may_be_shared};
use crate::models::tenant::{DEFAULT_TENANT_ID, TenantContext};
use crate::state::AppState;

/// `X-Trovato-Page-Cache`: `hit` when served from the page cache, `miss` when
/// the page was rendered and offered to it. Absent when the page cache did not
/// take part.
pub const PAGE_CACHE_HEADER: HeaderName = HeaderName::from_static("x-trovato-page-cache");

/// Response extension: this response came from the page cache.
#[derive(Debug, Clone, Copy)]
pub struct PageCacheHit;

/// Response extension a miss carries to the `edge_cache` layer.
#[derive(Debug, Clone)]
struct PendingStore {
    key: String,
    purges: u64,
    head: bool,
    /// The path, kept only while a test gate is installed.
    path: Option<String>,
}

/// A test's way to hold one request between its render and its store, to
/// order a write against a render in flight. Keyed by path so no other
/// request waits.
#[doc(hidden)]
pub struct StoreGate {
    /// The request path to hold.
    pub path: String,
    /// Notified when that request reaches the store.
    pub reached: Arc<tokio::sync::Notify>,
    /// The request waits for this before it stores.
    pub proceed: Arc<tokio::sync::Notify>,
}

/// Set while a test has a gate installed, so production requests skip the
/// path copy and the lock.
#[doc(hidden)]
pub static STORE_GATE_ACTIVE: AtomicBool = AtomicBool::new(false);

/// The one installed [`StoreGate`], if any (tests only).
#[doc(hidden)]
pub static STORE_GATE: Mutex<Option<StoreGate>> = Mutex::new(None);

fn host_of(request: &Request<Body>) -> Option<String> {
    let from_header = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    from_header
        .or_else(|| request.uri().authority().map(|a| a.as_str().to_string()))
        .filter(|h| !h.is_empty())
}

/// The lookup middleware; see the module docs.
pub async fn page_cache_lookup(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let ttl = state.runtime().page_cache.ttl_secs;
    if ttl == 0 {
        return next.run(request).await;
    }
    // Boxed so the many locals of the enabled path do not enlarge the future
    // of every request, which the nested front page probe stacks twice.
    Box::pin(lookup_enabled(state, request, next, ttl)).await
}

async fn lookup_enabled(state: AppState, request: Request<Body>, next: Next, ttl: u64) -> Response {
    let (get_or_head, session_cookie, authorization) = request_facts(&request);
    if !request_may_be_shared(get_or_head, session_cookie, authorization) {
        return next.run(request).await;
    }
    let Some(host) = host_of(&request) else {
        return next.run(request).await;
    };
    let tenant = request
        .extensions()
        .get::<TenantContext>()
        .map_or(DEFAULT_TENANT_ID, |t| t.id);
    // A tenant chosen by a request header, not by the host in the key, is
    // never shared.
    if tenant != DEFAULT_TENANT_ID && request.headers().contains_key("x-tenant-id") {
        return next.run(request).await;
    }
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    let https = crate::client_addr::forwarded_https(
        peer,
        request.headers(),
        state.rate_limiter().trusted_proxies(),
    );
    let uri = request.uri();
    // The front page dispatcher rewrites `/` to its target before the stack runs
    // and records the address asked for: both are part of the key, or `/` and
    // the target page would share one entry (their menus differ).
    let key_path = match request
        .extensions()
        .get::<crate::middleware::RequestedPath>()
    {
        Some(asked) => format!("{}\n{}", asked.0, uri.path()),
        None => uri.path().to_string(),
    };
    let Some(key) = page::entry_key(tenant, https, &host, &key_path, uri.query().unwrap_or(""))
    else {
        return next.run(request).await;
    };
    // A page links the stylesheets and scripts of the build that rendered it,
    // so servers with other files, after an upgrade or during one, keep their
    // pages apart; and a page with a map writes the tile server, its
    // attribution and the map module as the install's settings were, so a
    // change to them (maps off, another server) keeps pages apart too.
    let key = format!(
        "{key}:{}:{}",
        state.theme().all_assets_version(),
        crate::display::map::cache_version(state.runtime().map_tiles.as_ref())
    );
    let head = *request.method() == Method::HEAD;
    let path = STORE_GATE_ACTIVE
        .load(Ordering::Relaxed)
        .then(|| uri.path().to_string());

    let cache = PageCache::new(state.redis().clone(), state.metrics().clone(), ttl);
    match cache.lookup(&key).await {
        Lookup::Hit(entry) => {
            // The `edge_cache` layer outside reads these into its tag header.
            for tag in &entry.tags {
                tags::record_tag(tag);
            }
            let length = entry.body.len();
            let body = if head {
                Body::empty()
            } else {
                Body::from(entry.body)
            };
            let mut response = Response::new(body);
            *response.status_mut() = StatusCode::from_u16(entry.status).unwrap_or(StatusCode::OK);
            let headers = response.headers_mut();
            if let Ok(v) = HeaderValue::from_str(&entry.content_type) {
                headers.insert(header::CONTENT_TYPE, v);
            }
            if let Some(Ok(v)) = entry.content_language.as_deref().map(HeaderValue::from_str) {
                headers.insert(header::CONTENT_LANGUAGE, v);
            }
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
            headers.insert(PAGE_CACHE_HEADER, HeaderValue::from_static("hit"));
            response.extensions_mut().insert(PageCacheHit);
            // The page was stored with a map: it may load tiles again.
            if entry.map {
                response
                    .extensions_mut()
                    .insert(crate::middleware::security_headers::MapPolicy::tiles());
            }
            response
        }
        Lookup::Miss { purges } => {
            let mut response = next.run(request).await;
            if let Some(purges) = purges {
                response.extensions_mut().insert(PendingStore {
                    key,
                    purges,
                    head,
                    path,
                });
            }
            response
        }
    }
}

/// Store a finished response when the lookup left a pending key and the one
/// shareability rule allows it; mark it `miss`. A body whose size is not known
/// up front, or is over the cap, passes through untouched.
pub(crate) async fn store_after_render(
    state: &AppState,
    response: &mut Response,
    input: &DecisionInput,
    collected: &Mutex<BTreeSet<String>>,
) {
    let Some(pending) = response.extensions_mut().remove::<PendingStore>() else {
        return;
    };
    if pending.head || !input.page_cacheable() {
        return;
    }
    // A plugin's raw document is served under a second policy, `sandbox`,
    // which a hit would not carry (B364): it is never stored.
    if response
        .extensions()
        .get::<crate::middleware::security_headers::SandboxedDocument>()
        .is_some()
    {
        return;
    }
    let ttl = state.runtime().page_cache.ttl_secs;
    let Some(content_type) = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
    else {
        return;
    };
    let size_ok = response
        .body()
        .size_hint()
        .exact()
        .is_some_and(|n| n <= MAX_BODY_BYTES as u64);
    if !size_ok {
        return;
    }
    let body = std::mem::take(response.body_mut());
    let bytes = match to_bytes(body, MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(error = %e, "page cache: the response body failed while buffering");
            *response = StatusCode::INTERNAL_SERVER_ERROR.into_response();
            return;
        }
    };
    *response.body_mut() = Body::from(bytes.clone());
    let Ok(text) = String::from_utf8(bytes.to_vec()) else {
        return;
    };

    let mut page_tags: BTreeSet<String> =
        collected.lock().unwrap_or_else(|e| e.into_inner()).clone();
    page_tags.insert(SITE.to_string());
    let language = response
        .headers()
        .get(header::CONTENT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let gate = if STORE_GATE_ACTIVE.load(Ordering::Relaxed) {
        let mut slot = STORE_GATE.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .as_ref()
            .is_some_and(|g| Some(&g.path) == pending.path.as_ref())
        {
            STORE_GATE_ACTIVE.store(false, Ordering::Relaxed);
            slot.take()
        } else {
            None
        }
    } else {
        None
    };
    if let Some(gate) = gate {
        gate.reached.notify_one();
        gate.proceed.notified().await;
    }

    // Whether the page has a map (`security_headers::scope_map_page`, inside
    // this layer), kept with it so a hit may load tiles too.
    let map = response
        .extensions()
        .get::<crate::middleware::security_headers::MapPolicy>()
        .is_some();
    let cache = PageCache::new(state.redis().clone(), state.metrics().clone(), ttl);
    cache
        .store(
            &pending.key,
            pending.purges,
            response.status().as_u16(),
            &content_type,
            language.as_deref(),
            text,
            page_tags.into_iter().collect(),
            map,
        )
        .await;
    response
        .headers_mut()
        .insert(PAGE_CACHE_HEADER, HeaderValue::from_static("miss"));
}
