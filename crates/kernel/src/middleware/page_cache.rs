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
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    body::{Body, HttpBody, to_bytes},
    extract::{ConnectInfo, State},
    http::{HeaderName, HeaderValue, Method, Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::cache::page::{self, Lookup, MAX_BODY_BYTES, PageCache, Purges};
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

/// Response extension: a plugin that guards fields is missing, or did not
/// answer while this response was made (B663). It may lack fields it will have
/// again, so no cache may share it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FieldsWithheld;

/// Response extension: the site a response was made for (the request's
/// tenant, or the default one), which the `edge_cache` layer scopes the tag
/// header to (B644).
#[derive(Debug, Clone, Copy)]
pub struct PageSite(pub uuid::Uuid);

/// Response extension a miss carries to the `edge_cache` layer.
#[derive(Debug, Clone)]
struct PendingStore {
    key: String,
    site: uuid::Uuid,
    purges: Purges,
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

/// The entry key a request is looked up and stored under, or `None` when the
/// page cache takes no part: the request half of the one shareability rule
/// (`edge_cache::request_may_be_shared`), a non empty `Host`, a tenant not
/// chosen by a request header, and a path and query within their limits
/// (`page::entry_key`). `https` resolves the scheme through the trusted proxy
/// gate; it runs only for a request the page cache may serve. The server's asset and map versions are appended by the
/// caller. The differential test against the Lean model (B400s,
/// `verification/Trovato/PageCache.lean`, `lookupKey`) runs this.
pub fn lookup_key(request: &Request<Body>, https: impl FnOnce() -> bool) -> Option<String> {
    let (get_or_head, session_cookie, authorization) = request_facts(request);
    if !request_may_be_shared(get_or_head, session_cookie, authorization) {
        return None;
    }
    let host = host_of(request)?;
    let tenant = request_site(request);
    // A tenant chosen by a request header, not by the host in the key, is
    // never shared.
    if tenant != DEFAULT_TENANT_ID && request.headers().contains_key("x-tenant-id") {
        return None;
    }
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
    page::entry_key(tenant, https(), &host, &key_path, uri.query().unwrap_or(""))
}

/// The site a request is for: its resolved tenant, or the default one.
pub fn request_site(request: &Request<Body>) -> uuid::Uuid {
    request
        .extensions()
        .get::<TenantContext>()
        .map_or(DEFAULT_TENANT_ID, |t| t.id)
}

/// The lookup middleware; see the module docs.
pub async fn page_cache_lookup(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let site = PageSite(request_site(&request));
    // A page made while a guard of fields is missing lacks fields the repaired
    // site shows, and an entry from before must not stand in for it (B663).
    if state.plugin_runtime().guard_missing_here() {
        let mut response = next.run(request).await;
        response.extensions_mut().insert(FieldsWithheld);
        response.extensions_mut().insert(site);
        return response;
    }
    let ttl = state.runtime().page_cache.ttl_secs;
    // Boxed so the many locals of the enabled path do not enlarge the future
    // of every request, which the nested front page probe stacks twice.
    let answer: Pin<Box<dyn Future<Output = Response> + Send>> = if ttl == 0 {
        Box::pin(next.run(request))
    } else {
        Box::pin(lookup_enabled(state, request, next, ttl))
    };
    let (mut response, unanswered) = crate::plugin::field_guards::in_a_request(answer).await;
    if unanswered {
        response.extensions_mut().remove::<PendingStore>();
        response.extensions_mut().insert(FieldsWithheld);
    }
    response.extensions_mut().insert(site);
    response
}

async fn lookup_enabled(state: AppState, request: Request<Body>, next: Next, ttl: u64) -> Response {
    // The scheme is resolved only for a request the page cache may serve.
    let https = || {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip());
        crate::client_addr::forwarded_https(
            peer,
            request.headers(),
            state.rate_limiter().trusted_proxies(),
        )
    };
    let Some(key) = lookup_key(&request, https) else {
        return next.run(request).await;
    };
    let uri = request.uri();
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
    let site = request_site(&request);
    let path = STORE_GATE_ACTIVE
        .load(Ordering::Relaxed)
        .then(|| uri.path().to_string());

    let cache = PageCache::new(state.redis().clone(), state.metrics().clone(), ttl);
    match cache.lookup(&key, site).await {
        Lookup::Hit(entry) => hit_response(entry, head),
        Lookup::Miss { purges } => {
            let mut response = next.run(request).await;
            if let Some(purges) = purges {
                response.extensions_mut().insert(PendingStore {
                    key,
                    site,
                    purges,
                    head,
                    path,
                });
            }
            response
        }
    }
}

/// The response a hit serves: the stored status, content type, language and
/// body (none for a `HEAD`), marked as a hit, with the stored tags recorded
/// for the `edge_cache` layer outside, which reads them into its tag header.
/// The differential test (B400s) runs this inside a tag scope.
pub fn hit_response(entry: page::Entry, head: bool) -> Response {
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
        allow_map_tiles(&mut response);
    }
    response
}

/// Let a page with a map load its tiles: the one place outside the security
/// headers layer that grants it
/// (`security_headers::tests::only_the_kernel_marks_a_map_page`).
fn allow_map_tiles(response: &mut Response) {
    response
        .extensions_mut()
        .insert(crate::middleware::security_headers::MapPolicy::tiles());
}

/// What [`PageCache::store`] is given for a finished response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Storable {
    /// The response status.
    pub status: u16,
    /// `Content-Type`.
    pub content_type: String,
    /// `Content-Language`, when the response has one.
    pub content_language: Option<String>,
    /// The body, buffered.
    pub body: String,
    /// The tags the render recorded, and `site`, in order.
    pub tags: Vec<String>,
    /// The page has a map.
    pub map: bool,
}

/// The store gate of [`store_after_render`]: what to store of a finished
/// response, or `None` when it is not stored. `head` is whether the request
/// was a `HEAD`, `input` what `edge_cache::prepare_headers` gathered, and
/// `collected` takes the tags the render recorded, once every check before
/// them has passed. A body whose size is not known
/// up front, or is over the cap, passes through untouched; a body that fails
/// while buffering leaves a 500. The differential test against the Lean model
/// (B400s, `storeGate` in `verification/Trovato/PageCache.lean`) runs this
/// through `edge_cache::page_cache_storable`.
pub(crate) async fn storable(
    head: bool,
    input: &DecisionInput,
    response: &mut Response,
    collected: impl FnOnce() -> BTreeSet<String>,
) -> Option<Storable> {
    if head || !input.page_cacheable() {
        return None;
    }
    // A plugin's raw document is served under a second policy, `sandbox`,
    // which a hit would not carry (B364): it is never stored.
    if response
        .extensions()
        .get::<crate::middleware::security_headers::SandboxedDocument>()
        .is_some()
    {
        return None;
    }
    // A hit replays no `Vary` of the response's (only the `Cookie` the edge
    // layer adds), and the key does not vary on the headers it names: a page
    // sent with one is never stored, or the hit would leave other edge
    // headers than the miss that stored it (`hit_equals_miss`, B400s).
    if response.headers().contains_key(header::VARY) {
        return None;
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)?;
    let size_ok = response
        .body()
        .size_hint()
        .exact()
        .is_some_and(|n| n <= MAX_BODY_BYTES as u64);
    if !size_ok {
        return None;
    }
    let body = std::mem::take(response.body_mut());
    let bytes = match to_bytes(body, MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(error = %e, "page cache: the response body failed while buffering");
            *response = StatusCode::INTERNAL_SERVER_ERROR.into_response();
            return None;
        }
    };
    *response.body_mut() = Body::from(bytes.clone());
    let Ok(body) = String::from_utf8(bytes.to_vec()) else {
        return None;
    };

    let mut page_tags = collected();
    page_tags.insert(SITE.to_string());
    let content_language = response
        .headers()
        .get(header::CONTENT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // Whether the page has a map (`security_headers::scope_map_page`, inside
    // this layer), kept with it so a hit may load tiles too.
    let map = response
        .extensions()
        .get::<crate::middleware::security_headers::MapPolicy>()
        .is_some();
    Some(Storable {
        status: response.status().as_u16(),
        content_type,
        content_language,
        body,
        tags: page_tags.into_iter().collect(),
        map,
    })
}

/// Mark a response as a plugin's raw document (`SandboxedDocument`) or as a
/// page with a map (`MapPolicy`), as the layers inside the store do: for the
/// differential test, which builds responses without those layers. Only in a
/// build with `test-hooks`, which no release build has.
#[cfg(feature = "test-hooks")]
pub fn mark_response(response: &mut Response, sandboxed: bool, map: bool) {
    if sandboxed {
        response
            .extensions_mut()
            .insert(crate::middleware::security_headers::SandboxedDocument);
    }
    if map {
        allow_map_tiles(response);
    }
}

/// Store a finished response when the lookup left a pending key and
/// [`storable`] allows it; mark it `miss`.
pub(crate) async fn store_after_render(
    state: &AppState,
    response: &mut Response,
    input: &DecisionInput,
    collected: &Mutex<BTreeSet<String>>,
) {
    let Some(pending) = response.extensions_mut().remove::<PendingStore>() else {
        return;
    };
    let snapshot = || collected.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(page) = storable(pending.head, input, response, snapshot).await else {
        return;
    };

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

    // Near a full Redis, no page is stored: the sessions beside the pages
    // must never be refused a write (B644). What is stored is still served.
    if !state.page_cache_memory().allows_store(state.redis()).await {
        state.metrics().count_page_store_refused();
        response
            .headers_mut()
            .insert(PAGE_CACHE_HEADER, HeaderValue::from_static("miss"));
        return;
    }
    let ttl = state.runtime().page_cache.ttl_secs;
    let cache = PageCache::new(state.redis().clone(), state.metrics().clone(), ttl);
    cache
        .store(
            &pending.key,
            pending.site,
            pending.purges,
            page.status,
            &page.content_type,
            page.content_language.as_deref(),
            page.body,
            page.tags,
            page.map,
        )
        .await;
    response
        .headers_mut()
        .insert(PAGE_CACHE_HEADER, HeaderValue::from_static("miss"));
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A shareable anonymous HTML 200 no handler took the caching decision of.
    fn shareable() -> DecisionInput {
        DecisionInput {
            s_maxage: 600,
            method_is_get_or_head: true,
            status_is_200: true,
            is_html: true,
            has_session_cookie: false,
            has_authorization: false,
            sets_cookie: false,
            language_publicly_cacheable: true,
            handler_set_cache_control: false,
        }
    }

    fn html(body: &str) -> Response {
        let mut response = Response::new(Body::from(body.to_string()));
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        response
    }

    #[tokio::test]
    async fn a_shareable_page_is_stored_with_the_site_tag() {
        let mut response = html("<p>x</p>");
        let tags = BTreeSet::from(["item:1".to_string()]);
        let page = storable(false, &shareable(), &mut response, || tags)
            .await
            .expect("stored");
        assert_eq!(page.body, "<p>x</p>");
        assert_eq!(page.tags, vec!["item:1".to_string(), SITE.to_string()]);
    }

    /// A hit carries no `Vary` but `Cookie` (it does not store the response's
    /// headers), so a page whose handler or plugin sent `Vary` would reach the
    /// edge with other headers on a hit than on the miss that stored it, and
    /// one variant would be served for every value of the header it named
    /// (theorem `hit_equals_miss`, B400s). Such a page is never stored.
    /// A response the gate refuses never copies the render's tags: the copy
    /// is taken only once every check before it has passed.
    #[tokio::test]
    async fn a_refused_response_never_copies_the_tags() {
        let mut response = html("<p>x</p>");
        let never = || -> BTreeSet<String> { panic!("the tags were copied") };
        assert!(
            storable(true, &shareable(), &mut response, never)
                .await
                .is_none()
        );
        let mut personal = shareable();
        personal.has_session_cookie = true;
        assert!(
            storable(false, &personal, &mut response, never)
                .await
                .is_none()
        );
        response
            .headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept-Language"));
        assert!(
            storable(false, &shareable(), &mut response, never)
                .await
                .is_none()
        );
    }

    /// A request the page cache never serves does not resolve its scheme
    /// through the trusted proxy ranges.
    #[test]
    fn a_request_the_cache_never_serves_resolves_no_scheme() {
        let never = || -> bool { panic!("the scheme was resolved") };
        let post = Request::builder()
            .method(Method::POST)
            .uri("/a")
            .header(header::HOST, "a.test")
            .body(Body::empty())
            .unwrap();
        assert!(lookup_key(&post, never).is_none());
        let authorized = Request::builder()
            .uri("/a")
            .header(header::HOST, "a.test")
            .header(header::AUTHORIZATION, "Bearer t")
            .body(Body::empty())
            .unwrap();
        assert!(lookup_key(&authorized, never).is_none());
        let no_host = Request::builder().uri("/a").body(Body::empty()).unwrap();
        assert!(lookup_key(&no_host, never).is_none());
        let get = Request::builder()
            .uri("/a")
            .header(header::HOST, "a.test")
            .body(Body::empty())
            .unwrap();
        assert!(lookup_key(&get, || false).is_some());
    }

    #[tokio::test]
    async fn a_response_that_varies_on_a_request_header_is_never_stored() {
        let mut response = html("<p>x</p>");
        response
            .headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept-Language"));
        assert!(
            storable(false, &shareable(), &mut response, BTreeSet::new)
                .await
                .is_none()
        );
    }
}
