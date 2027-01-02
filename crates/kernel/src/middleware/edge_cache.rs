//! Edge caching headers (B303): tells a CDN whether a response may be shared,
//! for how long, and what it was built from.
//!
//! Added outside the session layer, so it sees the session layer's
//! `Set-Cookie`, and inside the security headers layer, in both `main.rs`
//! and `crates/kernel-test-common/src/lib.rs`. It opens a tag collector around `next.run`, so
//! every item load ([`crate::edge_cache::tags::record_item`]) and gather run
//! ([`crate::edge_cache::tags::record_items`]) on the request's own task
//! records itself, then decides the headers on the finished response.
//!
//! See `docs/deployment/cdn.md` for the full policy; `decide` (below) is
//! where it is pinned, as a pure function the real middleware is a thin
//! wrapper around (`crate::middleware::security_headers` is this shape too).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header},
    middleware::Next,
    response::Response,
};

use crate::edge_cache::tags::SITE;
use crate::middleware::PluginBody;
use crate::middleware::language::{LanguageSource, ResolvedLanguageSource};
use crate::session::SESSION_COOKIE_NAME;
use crate::state::AppState;

/// `EDGE_CACHE_TAG_HEADER` default: Cloudflare's surrogate-key header name.
pub const DEFAULT_TAG_HEADER: &str = "Surrogate-Key";

/// Above this many bytes in the joined tag header, `item:` tags are dropped
/// and only `items`/`site` are kept: any write that would purge an `item:`
/// tag also purges `items`, so nothing goes stale.
const MAX_TAG_HEADER_BYTES: usize = 8 * 1024;

/// The settings this middleware reads (`EDGE_CACHE_MAX_AGE`,
/// `EDGE_CACHE_S_MAXAGE`, `EDGE_CACHE_TAG_HEADER`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeCacheConfig {
    /// `EDGE_CACHE_MAX_AGE`, seconds for browsers (default 0).
    pub max_age: u64,
    /// `EDGE_CACHE_S_MAXAGE`, seconds for shared caches (default 0, which
    /// keeps the public half off: see `decide`, below).
    pub s_maxage: u64,
    /// `EDGE_CACHE_TAG_HEADER` (default [`DEFAULT_TAG_HEADER`]).
    pub tag_header: String,
}

impl Default for EdgeCacheConfig {
    fn default() -> Self {
        Self {
            max_age: 0,
            s_maxage: 0,
            tag_header: DEFAULT_TAG_HEADER.to_string(),
        }
    }
}

impl EdgeCacheConfig {
    /// Resolve from a settings lookup, refusing a value that cannot be right.
    pub(crate) fn from_lookup(lookup: crate::config::Lookup<'_>) -> anyhow::Result<Self> {
        use anyhow::Context;

        let max_age = match lookup("EDGE_CACHE_MAX_AGE") {
            Some(raw) => raw
                .trim()
                .parse()
                .context("EDGE_CACHE_MAX_AGE must be a non-negative number of seconds")?,
            None => 0,
        };
        let s_maxage = match lookup("EDGE_CACHE_S_MAXAGE") {
            Some(raw) => raw
                .trim()
                .parse()
                .context("EDGE_CACHE_S_MAXAGE must be a non-negative number of seconds")?,
            None => 0,
        };
        // A value that is present but blank (or all whitespace) is a mistake
        // to report, not a reason to fall back to the default: only an
        // *absent* setting takes the default.
        let tag_header = match lookup("EDGE_CACHE_TAG_HEADER") {
            Some(raw) => raw.trim().to_string(),
            None => DEFAULT_TAG_HEADER.to_string(),
        };
        if !is_valid_header_token(&tag_header) {
            anyhow::bail!("EDGE_CACHE_TAG_HEADER ({tag_header:?}) is not a valid HTTP header name");
        }
        if RESERVED_TAG_HEADER_NAMES.contains(&tag_header.to_ascii_lowercase().as_str()) {
            anyhow::bail!(
                "EDGE_CACHE_TAG_HEADER ({tag_header:?}) would overwrite a header this response \
                 already sets"
            );
        }

        Ok(Self {
            max_age,
            s_maxage,
            tag_header,
        })
    }
}

/// Header names this middleware, or the response it decorates, already owns:
/// a tag header configured to one of these would silently overwrite it.
const RESERVED_TAG_HEADER_NAMES: &[&str] = &[
    "cache-control",
    "vary",
    "content-length",
    "content-type",
    "set-cookie",
];

/// Whether `s` is a legal HTTP header name (RFC 7230 `token`).
fn is_valid_header_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// A response extension a handler sets beside its own `Cache-Control`: the
/// `Cache-Control` to send instead when the finished response sets a cookie
/// (the session layer saving a session just signed in, say), so a response
/// meant to be `public` never carries a `Set-Cookie` into a shared cache.
/// `/_theme/{sha256}.css` sets it (themes part (c)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheControlIfSetsCookie(pub &'static str);

/// A response extension: the page holds a live page builder block (B651), which
/// a plugin draws anew for every view, so nothing may keep the page. Set by
/// [`scope_live_page`], and read into [`DecisionInput::live`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct LivePage(());

tokio::task_local! {
    /// Set while a response is drawn: whether its page holds a live block.
    static LIVE_PAGE: std::sync::atomic::AtomicBool;
}

/// Run `fut`, a response being drawn, and mark the response [`LivePage`] when
/// its page held a live block ([`record_live_page`]).
async fn scope_live_page<F>(fut: F) -> Response
where
    F: std::future::Future<Output = Response>,
{
    // Boxed for the reason `security_headers::scope_map_page` is.
    let fut = Box::pin(fut);
    let (mut response, live) = LIVE_PAGE
        .scope(std::sync::atomic::AtomicBool::new(false), async {
            let response = fut.await;
            let live = LIVE_PAGE.with(|l| l.load(std::sync::atomic::Ordering::Relaxed));
            (response, live)
        })
        .await;
    if live {
        mark_live(&mut response);
    }
    response
}

/// Mark a response as one whose page holds a live block.
pub(crate) fn mark_live(response: &mut Response) {
    response.extensions_mut().insert(LivePage(()));
}

/// Record that the page being drawn holds a live block. Outside a drawn
/// response it does nothing.
pub(crate) fn record_live_page() {
    let _ = LIVE_PAGE.try_with(|l| l.store(true, std::sync::atomic::Ordering::Relaxed));
}

/// What [`decide`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// The handler already set `Cache-Control`; leave the response as it is.
    LeaveAlone,
    /// `Cache-Control: public, max-age=<>, s-maxage=<>`, `Vary: Cookie` and the
    /// tag header.
    Public,
    /// `Cache-Control: private, no-store`.
    PrivateNoStore,
    /// Neither: an anonymous error response, or a page whose language a
    /// header chose. No `Cache-Control` from this layer, as before B303.
    Nothing,
}

/// Everything [`decide`] needs, gathered from the request and the response it
/// produced.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DecisionInput {
    /// `EDGE_CACHE_S_MAXAGE`; the public half is off at 0.
    pub s_maxage: u64,
    pub method_is_get_or_head: bool,
    pub status_is_200: bool,
    pub is_html: bool,
    pub has_session_cookie: bool,
    pub has_authorization: bool,
    pub sets_cookie: bool,
    /// Whether the request's language is the same for every visitor of this
    /// URL (a URL prefix, or the default language on a single-language site).
    pub language_publicly_cacheable: bool,
    pub handler_set_cache_control: bool,
    /// The page holds a live block ([`LivePage`]): no cache keeps it, whoever
    /// looks.
    pub live: bool,
}

impl DecisionInput {
    /// The part of the shareability rule decidable from the request alone.
    pub(crate) fn request_part(&self) -> bool {
        request_may_be_shared(
            self.method_is_get_or_head,
            self.has_session_cookie,
            self.has_authorization,
        )
    }

    /// The part decidable from the finished response.
    pub(crate) fn response_part(&self) -> bool {
        self.status_is_200
            && self.is_html
            && !self.sets_cookie
            && self.language_publicly_cacheable
            && !self.live
    }

    /// The one shareability rule: both parts. The edge headers and the page
    /// cache (`cache::page`) both ask this and nothing else.
    pub(crate) fn could_be_shared(&self) -> bool {
        self.request_part() && self.response_part()
    }

    /// What the page cache may store: shareable, and no handler took the
    /// caching decision itself.
    pub(crate) fn page_cacheable(&self) -> bool {
        self.could_be_shared() && !self.handler_set_cache_control
    }
}

/// The request half of the shareability rule: a `GET` or `HEAD` carrying
/// neither the session cookie nor `Authorization`.
pub(crate) fn request_may_be_shared(
    method_is_get_or_head: bool,
    has_session_cookie: bool,
    has_authorization: bool,
) -> bool {
    method_is_get_or_head && !has_session_cookie && !has_authorization
}

/// Read the request half of the rule's inputs from a request.
pub(crate) fn request_facts(request: &Request<Body>) -> (bool, bool, bool) {
    request_facts_of(request.method(), request.headers())
}

/// [`request_facts`] from a request's method and headers: whether it is a
/// `GET` or `HEAD`, carries the session cookie, and carries `Authorization`.
fn request_facts_of(method: &Method, headers: &HeaderMap) -> (bool, bool, bool) {
    (
        matches!(*method, Method::GET | Method::HEAD),
        request_has_cookie(headers, SESSION_COOKIE_NAME),
        headers.contains_key(header::AUTHORIZATION),
    )
}

/// The pure decision core (see module docs): fails closed. Anything not
/// proven anonymous, cookie-free, `GET`/`HEAD`, 200, HTML and
/// language-fixed-by-the-URL is never [`Decision::Public`].
pub(crate) fn decide(input: &DecisionInput) -> Decision {
    if input.handler_set_cache_control {
        return Decision::LeaveAlone;
    }

    if input.s_maxage > 0 && input.could_be_shared() {
        return Decision::Public;
    }

    // The private half is always on: it only stops a shared cache from
    // storing a personal response, which no correct cache should store
    // anyway, whatever EDGE_CACHE_S_MAXAGE is set to.
    if input.has_session_cookie
        || input.has_authorization
        || !input.method_is_get_or_head
        || input.sets_cookie
        || input.live
    {
        return Decision::PrivateNoStore;
    }

    Decision::Nothing
}

/// Whether `headers` carries a `Cookie` header naming `name`.
///
/// A request may legally repeat the `Cookie` field (split across more than
/// one header line), so this reads every one of them with [`HeaderMap::get_all`]
/// rather than only the first (`HeaderMap::get`): a session cookie carried
/// in a second `Cookie` line must still mark the response private.
fn request_has_cookie(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|raw| {
            raw.split(';').any(|pair| {
                pair.split_once('=')
                    .map(|(k, _)| k.trim() == name)
                    .unwrap_or(false)
            })
        })
}

/// Merge `Cookie` into any existing `Vary` header, without duplicating it and
/// without dropping any other variation dimension a handler already set.
///
/// A handler may send more than one `Vary` field (rather than one
/// comma-joined value), so this reads every one of them with
/// [`HeaderMap::get_all`] and re-joins them into the single merged header
/// this function leaves behind.
fn merge_vary_cookie(headers: &mut HeaderMap) {
    const COOKIE: &[u8] = b"Cookie";
    // Read as bytes, not `to_str`: a value holding a byte outside visible
    // ASCII is still a list of dimensions, and skipping the whole value would
    // drop every one of them. Members are trimmed of space and tab (RFC 9110
    // `OWS`) only.
    let mut values: Vec<Vec<u8>> = Vec::new();
    for existing in headers.get_all(header::VARY).iter() {
        for part in existing.as_bytes().split(|b| *b == b',') {
            let part = trim_ows_bytes(part);
            if !part.is_empty() && !values.iter().any(|v| v.eq_ignore_ascii_case(part)) {
                values.push(part.to_vec());
            }
        }
    }
    if !values.iter().any(|v| v.eq_ignore_ascii_case(COOKIE)) {
        values.push(COOKIE.to_vec());
    }
    if let Ok(value) = HeaderValue::from_bytes(&values.join(&b", "[..])) {
        // `insert` (unlike `append`) replaces every existing value for this
        // header with the one merged value built above.
        headers.insert(header::VARY, value);
    }
}

/// `bytes` without the space and tab at either end.
fn trim_ows_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| *b != b' ' && *b != b'\t')
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| *b != b' ' && *b != b'\t')
        .map_or(start, |i| i + 1);
    &bytes[start..end.max(start)]
}

/// One `Cache-Control` directive a plugin may send (B400h). Anything else a
/// plugin writes is dropped, never passed through.
///
/// Mirrored by `Directive` in `verification/Trovato/EdgeCache.lean`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Directive {
    /// `public`.
    Public,
    /// `private`.
    Private,
    /// `no-store`.
    NoStore,
    /// `no-cache`.
    NoCache,
    /// `max-age=<seconds>`.
    MaxAge(u64),
    /// `s-maxage=<seconds>`.
    SMaxAge(u64),
    /// `must-revalidate`.
    MustRevalidate,
    /// `proxy-revalidate`.
    ProxyRevalidate,
    /// `no-transform`.
    NoTransform,
    /// `immutable`.
    Immutable,
    /// `stale-while-revalidate=<seconds>`.
    StaleWhileRevalidate(u64),
    /// `stale-if-error=<seconds>`.
    StaleIfError(u64),
}

/// The space and tab a `Cache-Control` list may hold around each member
/// (RFC 9110 `OWS`).
fn is_ows(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// A run of ASCII digits as seconds, or `None` when it is empty, holds
/// anything else, or does not fit a `u64`.
fn parse_seconds(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

/// One comma separated member of a `Cache-Control` value, or `None` when it is
/// not on the allowlist or does not parse. Names are ASCII case insensitive;
/// a duration is bare digits (no quotes, no spaces around `=`). `private` and
/// `no-cache` with any value (`private="Set-Cookie"`) read as the
/// unqualified directive.
pub fn parse_directive(member: &str) -> Option<Directive> {
    let (name, value) = match member.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (member, None),
    };
    let name = name.to_ascii_lowercase();
    match (name.as_str(), value) {
        ("public", None) => Some(Directive::Public),
        ("private", None) => Some(Directive::Private),
        ("no-store", None) => Some(Directive::NoStore),
        ("no-cache", None) => Some(Directive::NoCache),
        ("must-revalidate", None) => Some(Directive::MustRevalidate),
        ("proxy-revalidate", None) => Some(Directive::ProxyRevalidate),
        ("no-transform", None) => Some(Directive::NoTransform),
        ("immutable", None) => Some(Directive::Immutable),
        // `private="field"` and `no-cache="field"` restrict only the named
        // fields; the unqualified directive restricts the whole response, so
        // reading the qualified one as unqualified only ever tightens.
        ("private", Some(_)) => Some(Directive::Private),
        ("no-cache", Some(_)) => Some(Directive::NoCache),
        ("max-age", Some(v)) => parse_seconds(v).map(Directive::MaxAge),
        ("s-maxage", Some(v)) => parse_seconds(v).map(Directive::SMaxAge),
        ("stale-while-revalidate", Some(v)) => {
            parse_seconds(v).map(Directive::StaleWhileRevalidate)
        }
        ("stale-if-error", Some(v)) => parse_seconds(v).map(Directive::StaleIfError),
        _ => None,
    }
}

/// A `Cache-Control` line split on the commas outside quoted strings: a
/// comma inside `"..."` (where `\\` escapes the next character) belongs to
/// its member, so `x="a, public"` is one member, not two.
fn split_members(line: &str) -> Vec<&str> {
    let mut members = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (i, b) in line.bytes().enumerate() {
        if quoted {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                quoted = false;
            }
        } else if b == b'"' {
            quoted = true;
        } else if b == b',' {
            members.push(&line[start..i]);
            start = i + 1;
        }
    }
    members.push(&line[start..]);
    members
}

/// Every directive that parses in every `Cache-Control` line, in order:
/// each line is split on the commas outside quoted strings
/// (`split_members`), each member trimmed of space and tab, empty members
/// skipped and the rest kept only when [`parse_directive`] accepts them.
pub fn parse_directives<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<Directive> {
    lines
        .into_iter()
        .flat_map(split_members)
        .map(|member| member.trim_matches(is_ows))
        .filter(|member| !member.is_empty())
        .filter_map(parse_directive)
        .collect()
}

/// A set of `Cache-Control` directives, each at most once (B400h): what a
/// plugin's lines merge into, and what [`render_cache_control`] writes.
///
/// Mirrored by `CacheControl` in `verification/Trovato/EdgeCache.lean`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheControl {
    /// `public`.
    pub public: bool,
    /// `private`.
    pub private: bool,
    /// `no-store`.
    pub no_store: bool,
    /// `no-cache`.
    pub no_cache: bool,
    /// `max-age`, the smallest given.
    pub max_age: Option<u64>,
    /// `s-maxage`, the smallest given.
    pub s_maxage: Option<u64>,
    /// `must-revalidate`.
    pub must_revalidate: bool,
    /// `proxy-revalidate`.
    pub proxy_revalidate: bool,
    /// `no-transform`.
    pub no_transform: bool,
    /// `immutable`.
    pub immutable: bool,
    /// `stale-while-revalidate`, the smallest given.
    pub stale_while_revalidate: Option<u64>,
    /// `stale-if-error`, the smallest given.
    pub stale_if_error: Option<u64>,
}

/// The smaller of two optional durations, where `None` is no bound.
fn min_seconds(a: Option<u64>, b: u64) -> Option<u64> {
    Some(a.map_or(b, |a| a.min(b)))
}

impl CacheControl {
    /// Add one directive: a flag is set, a duration keeps the smallest value.
    #[must_use]
    pub fn with(self, directive: Directive) -> Self {
        let mut c = self;
        match directive {
            Directive::Public => c.public = true,
            Directive::Private => c.private = true,
            Directive::NoStore => c.no_store = true,
            Directive::NoCache => c.no_cache = true,
            Directive::MaxAge(v) => c.max_age = min_seconds(c.max_age, v),
            Directive::SMaxAge(v) => c.s_maxage = min_seconds(c.s_maxage, v),
            Directive::MustRevalidate => c.must_revalidate = true,
            Directive::ProxyRevalidate => c.proxy_revalidate = true,
            Directive::NoTransform => c.no_transform = true,
            Directive::Immutable => c.immutable = true,
            Directive::StaleWhileRevalidate(v) => {
                c.stale_while_revalidate = min_seconds(c.stale_while_revalidate, v);
            }
            Directive::StaleIfError(v) => c.stale_if_error = min_seconds(c.stale_if_error, v),
        }
        c
    }

    /// Only tighten: `no-store` beats `private`, which beats `public`, so
    /// `public` goes beside either, and `s-maxage` beside `no-store`.
    #[must_use]
    pub fn tightened(self) -> Self {
        let mut c = self;
        if c.no_store {
            c.public = false;
            c.s_maxage = None;
        }
        if c.private {
            c.public = false;
        }
        c
    }

    /// Whether this holds no directive at all.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether a shared cache may store a response carrying this: neither
    /// `private` nor `no-store`.
    pub fn shared_cacheable(&self) -> bool {
        !self.private && !self.no_store
    }
}

/// The merged, tightened directives of a plugin's `Cache-Control` lines.
pub fn merge_plugin_cache_control<'a>(lines: impl IntoIterator<Item = &'a str>) -> CacheControl {
    parse_directives(lines)
        .into_iter()
        .fold(CacheControl::default(), CacheControl::with)
        .tightened()
}

/// The one `Cache-Control` value for `c`, its directives in a fixed order.
pub fn render_cache_control(c: &CacheControl) -> String {
    let flag = |on: bool, name: &str| on.then(|| name.to_string());
    let secs = |v: Option<u64>, name: &str| v.map(|v| format!("{name}={v}"));
    [
        flag(c.public, "public"),
        flag(c.private, "private"),
        flag(c.no_store, "no-store"),
        flag(c.no_cache, "no-cache"),
        secs(c.max_age, "max-age"),
        secs(c.s_maxage, "s-maxage"),
        flag(c.must_revalidate, "must-revalidate"),
        flag(c.proxy_revalidate, "proxy-revalidate"),
        flag(c.no_transform, "no-transform"),
        flag(c.immutable, "immutable"),
        secs(c.stale_while_revalidate, "stale-while-revalidate"),
        secs(c.stale_if_error, "stale-if-error"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ")
}

/// The facts the cache layer reads beside the response's own headers (B400h):
/// the request's, the response's that are not headers, and the settings.
/// Built by [`layer_facts`], for the middleware and the differential test
/// alike.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LayerFacts {
    /// `EDGE_CACHE_MAX_AGE`.
    pub max_age: u64,
    /// `EDGE_CACHE_S_MAXAGE`.
    pub s_maxage: u64,
    /// The request is a `GET` or `HEAD`.
    pub method_is_get_or_head: bool,
    /// The request carries the session cookie, in any `Cookie` line.
    pub has_session_cookie: bool,
    /// The request carries `Authorization`.
    pub has_authorization: bool,
    /// The response's status is 200.
    pub status_is_200: bool,
    /// The response's language is fixed by its URL.
    pub language_publicly_cacheable: bool,
    /// The response is a plugin's ([`PluginBody`]).
    pub plugin_body: bool,
    /// The handler's [`CacheControlIfSetsCookie`], if it set one.
    pub cache_control_if_sets_cookie: Option<&'static str>,
    /// The page holds a live block ([`LivePage`]).
    pub live: bool,
}

/// The first half of the layer, before the page cache stores anything:
/// substitute a handler's [`CacheControlIfSetsCookie`], merge a plugin's
/// `Cache-Control` (B400h), and gather what [`decide`] reads.
///
/// A plugin's lines become one tightened header, or none when nothing on the
/// allowlist parses or when the request or response is private (a session
/// cookie, `Authorization`, a method other than `GET` or `HEAD`, a response
/// that sets a cookie, a page with a live block), which leaves `private, no-store` to [`decide`]. A
/// plugin header a shared cache may store gains `Vary: Cookie`.
pub(crate) fn prepare_headers(facts: &LayerFacts, headers: &mut HeaderMap) -> DecisionInput {
    if headers.contains_key(header::SET_COOKIE)
        && let Some(value) = facts.cache_control_if_sets_cookie
    {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    }

    let sets_cookie = headers.contains_key(header::SET_COOKIE);
    if facts.plugin_body && headers.contains_key(header::CACHE_CONTROL) {
        let private = facts.has_session_cookie
            || facts.has_authorization
            || !facts.method_is_get_or_head
            || sets_cookie
            || facts.live;
        // Private: nothing of the plugin's is kept, so nothing is parsed.
        let merged = if private {
            CacheControl::default()
        } else {
            let lines: Vec<String> = headers
                .get_all(header::CACHE_CONTROL)
                .iter()
                .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
                .collect();
            merge_plugin_cache_control(lines.iter().map(String::as_str))
        };
        headers.remove(header::CACHE_CONTROL);
        if !merged.is_empty()
            && let Ok(value) = HeaderValue::from_str(&render_cache_control(&merged))
        {
            headers.insert(header::CACHE_CONTROL, value);
            if merged.shared_cacheable() {
                merge_vary_cookie(headers);
            }
        }
    }

    DecisionInput {
        s_maxage: facts.s_maxage,
        method_is_get_or_head: facts.method_is_get_or_head,
        status_is_200: facts.status_is_200,
        is_html: headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_html_content_type),
        has_session_cookie: facts.has_session_cookie,
        has_authorization: facts.has_authorization,
        sets_cookie,
        language_publicly_cacheable: facts.language_publicly_cacheable,
        handler_set_cache_control: headers.contains_key(header::CACHE_CONTROL),
        live: facts.live,
    }
}

/// The second half of the layer: write what [`decide`] decided. Returns
/// whether the decision was [`Decision::Public`], when the caller adds the tag
/// header.
pub(crate) fn write_decision(
    decision: Decision,
    facts: &LayerFacts,
    headers: &mut HeaderMap,
) -> bool {
    match decision {
        Decision::LeaveAlone | Decision::Nothing => false,
        Decision::PrivateNoStore => {
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            false
        }
        Decision::Public => {
            let cache_control = format!(
                "public, max-age={}, s-maxage={}",
                facts.max_age, facts.s_maxage
            );
            if let Ok(value) = HeaderValue::from_str(&cache_control) {
                headers.insert(header::CACHE_CONTROL, value);
            }
            merge_vary_cookie(headers);
            true
        }
    }
}

/// What `layer_facts` reads from the settings and the site.
#[derive(Debug, Clone, Copy)]
pub struct LayerSettings {
    /// `EDGE_CACHE_MAX_AGE`.
    pub max_age: u64,
    /// `EDGE_CACHE_S_MAXAGE`.
    pub s_maxage: u64,
    /// The site has at most one language.
    pub single_language_site: bool,
}

/// The [`LayerFacts`] for a finished response: the request facts
/// ([`request_facts`]), the response's status and extensions ([`PluginBody`],
/// [`CacheControlIfSetsCookie`], [`ResolvedLanguageSource`], the page cache's
/// hit marker) and the settings. The middleware and the differential test
/// both build their facts here.
pub(crate) fn layer_facts(
    (method_is_get_or_head, has_session_cookie, has_authorization): (bool, bool, bool),
    response: &Response,
    settings: &LayerSettings,
) -> LayerFacts {
    let language_source = response
        .extensions()
        .get::<ResolvedLanguageSource>()
        .map(|s| s.0);
    // A page cache hit skipped language negotiation, but it was stored only
    // after passing this same test.
    let page_cache_hit = response
        .extensions()
        .get::<crate::middleware::page_cache::PageCacheHit>()
        .is_some();
    let language_publicly_cacheable = page_cache_hit
        || matches!(language_source, Some(LanguageSource::UrlPrefix))
        || (matches!(language_source, Some(LanguageSource::Default))
            && settings.single_language_site);
    LayerFacts {
        max_age: settings.max_age,
        s_maxage: settings.s_maxage,
        method_is_get_or_head,
        has_session_cookie,
        has_authorization,
        status_is_200: response.status() == StatusCode::OK,
        language_publicly_cacheable,
        plugin_body: response.extensions().get::<PluginBody>().is_some(),
        cache_control_if_sets_cookie: response
            .extensions()
            .get::<CacheControlIfSetsCookie>()
            .map(|c| c.0),
        live: response.extensions().get::<LivePage>().is_some(),
    }
}

/// The whole header decision of [`set_cache_headers`] but the page cache and
/// the tag header, on a finished response, from the request's method and
/// headers: what the differential test against the Lean model (B400h) runs.
/// It builds its facts with the middleware's own `layer_facts`.
pub fn cache_layer_headers(
    method: &Method,
    request_headers: &HeaderMap,
    settings: &LayerSettings,
    response: &mut Response,
) {
    let facts = layer_facts(
        request_facts_of(method, request_headers),
        response,
        settings,
    );
    let input = prepare_headers(&facts, response.headers_mut());
    write_decision(decide(&input), &facts, response.headers_mut());
}

/// What the page cache would store of a finished response, from the request's
/// method and headers: the first half of the layer (`prepare_headers`, on
/// facts built by the middleware's own `layer_facts`), then the page cache's
/// store gate (`page_cache::storable`) with the tags the render recorded.
/// What the differential test against the Lean model of the page cache
/// (B400s) runs.
pub async fn page_cache_storable(
    method: &Method,
    request_headers: &HeaderMap,
    settings: &LayerSettings,
    response: &mut Response,
    collected: &BTreeSet<String>,
) -> Option<crate::middleware::page_cache::Storable> {
    let facts = layer_facts(
        request_facts_of(method, request_headers),
        response,
        settings,
    );
    let input = prepare_headers(&facts, response.headers_mut());
    crate::middleware::page_cache::storable(*method == Method::HEAD, &input, response, || {
        collected.clone()
    })
    .await
}

/// Fastly and Varnish's `Surrogate-Key` convention separates keys with
/// whitespace, not commas: a comma is a legal character inside a key there,
/// so joining with one would merge every tag into a single, unpurgeable key.
/// Cloudflare's `Cache-Tag` and Akamai's `Edge-Cache-Tag` both split on
/// commas. The separator therefore follows the configured header's name, not
/// a single hardcoded choice.
fn tag_separator(tag_header: &str) -> &'static str {
    if tag_header.eq_ignore_ascii_case(DEFAULT_TAG_HEADER) {
        " "
    } else {
        ","
    }
}

/// The tag header's value: every collected tag plus [`SITE`], joined with
/// [`tag_separator`], or (over [`MAX_TAG_HEADER_BYTES`]) `items` and `site`
/// alone.
///
/// `items` is always kept in the overflow case, whether or not a gather ran:
/// once the per-item tags are dropped, the page's dependency on individual
/// items can no longer be named, so it falls back to depending on all of
/// them, the same fallback an actual gather-listed page already carries.
pub(crate) fn tags_header_value(collected: &BTreeSet<String>, tag_header: &str) -> String {
    let separator = tag_separator(tag_header);
    let mut tags = collected.clone();
    tags.insert(SITE.to_string());
    let joined = tags.iter().cloned().collect::<Vec<_>>().join(separator);
    if joined.len() <= MAX_TAG_HEADER_BYTES {
        return joined;
    }
    tags.insert(crate::edge_cache::tags::ITEMS.to_string());
    tags.iter()
        .filter(|t| !t.starts_with("item:"))
        .cloned()
        .collect::<Vec<_>>()
        .join(separator)
}

/// Whether a `Content-Type` value is exactly `text/html`, optionally with
/// parameters (`; charset=utf-8`), case-insensitively: a media type's type
/// and subtype are case-insensitive, and the subtype must match exactly, not
/// merely start with it (`text/html-example` is a different, made-up type).
fn is_html_content_type(ct: &str) -> bool {
    ct.split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"))
}

/// The middleware. See the module docs for where it goes in the stack.
pub async fn set_cache_headers(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let (method_is_get_or_head, has_session_cookie, has_authorization) = request_facts(&request);

    let collected: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(BTreeSet::new()));
    // Whether the page drew a map rides on the response as an extension
    // (`security_headers::MapPolicy`), made here, inside the page cache's
    // store below and the security headers outside.
    let mut response = crate::edge_cache::tags::scope(
        collected.clone(),
        scope_live_page(crate::middleware::security_headers::scope_map_page(
            next.run(request),
        )),
    )
    .await;

    let settings = &state.runtime().edge_cache;
    let facts = layer_facts(
        (method_is_get_or_head, has_session_cookie, has_authorization),
        &response,
        &LayerSettings {
            max_age: settings.max_age,
            s_maxage: settings.s_maxage,
            single_language_site: state.languages().known().len() <= 1,
        },
    );
    let input = prepare_headers(&facts, response.headers_mut());
    let mut decision = decide(&input);
    if decision == Decision::Public
        && response
            .extensions()
            .get::<crate::middleware::page_cache::FieldsWithheld>()
            .is_some()
    {
        decision = Decision::PrivateNoStore;
    }

    Box::pin(crate::middleware::page_cache::store_after_render(
        &state,
        &mut response,
        &input,
        &collected,
    ))
    .await;

    if write_decision(decision, &facts, response.headers_mut()) {
        let collected = collected.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let header_value = tags_header_value(&collected, &settings.tag_header);
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(settings.tag_header.as_bytes()),
            HeaderValue::from_str(&header_value),
        ) {
            response.headers_mut().insert(name, value);
        }
    }

    response
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn base() -> DecisionInput {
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
            live: false,
        }
    }

    /// B651: one fact, read by both caches' rule.
    #[test]
    fn a_page_with_a_live_block_is_kept_by_no_cache() {
        let mut input = base();
        assert!(input.page_cacheable());
        input.live = true;
        assert!(!input.could_be_shared() && !input.page_cacheable());
        assert_eq!(decide(&input), Decision::PrivateNoStore);
        // With the edge cache off too: a browser keeps it no more than a CDN.
        input.s_maxage = 0;
        assert_eq!(decide(&input), Decision::PrivateNoStore);
    }

    #[test]
    fn an_anonymous_html_200_get_is_public() {
        assert_eq!(decide(&base()), Decision::Public);
    }

    #[test]
    fn a_handler_set_cache_control_is_left_alone() {
        let mut input = base();
        input.handler_set_cache_control = true;
        assert_eq!(decide(&input), Decision::LeaveAlone);
        // Even when every other condition would have made it public: the
        // route's own decision always wins.
        input.has_session_cookie = true;
        assert_eq!(decide(&input), Decision::LeaveAlone);
    }

    #[test]
    fn the_page_cache_never_stores_a_response_whose_handler_set_cache_control() {
        let mut input = base();
        assert!(input.page_cacheable());
        input.handler_set_cache_control = true;
        assert!(input.could_be_shared());
        assert!(!input.page_cacheable());
    }

    #[test]
    fn the_one_rule_is_the_request_half_and_the_response_half() {
        let mut input = base();
        input.has_session_cookie = true;
        assert!(!input.request_part() && input.response_part());
        assert!(!input.could_be_shared());
        let mut input = base();
        input.sets_cookie = true;
        assert!(input.request_part() && !input.response_part());
        assert!(!input.could_be_shared());
    }

    #[test]
    fn s_maxage_zero_never_makes_anything_public() {
        let mut input = base();
        input.s_maxage = 0;
        assert_eq!(decide(&input), Decision::Nothing);
    }

    #[test]
    fn a_session_cookie_is_always_private_no_store() {
        let mut input = base();
        input.has_session_cookie = true;
        assert_eq!(decide(&input), Decision::PrivateNoStore);
        // Even with the public half off: the private half is always on.
        input.s_maxage = 0;
        assert_eq!(decide(&input), Decision::PrivateNoStore);
    }

    #[test]
    fn an_authorization_header_is_always_private_no_store() {
        let mut input = base();
        input.has_authorization = true;
        assert_eq!(decide(&input), Decision::PrivateNoStore);
    }

    #[test]
    fn a_post_is_always_private_no_store() {
        let mut input = base();
        input.method_is_get_or_head = false;
        assert_eq!(decide(&input), Decision::PrivateNoStore);
    }

    #[test]
    fn a_response_that_sets_a_cookie_is_always_private_no_store() {
        let mut input = base();
        input.sets_cookie = true;
        assert_eq!(decide(&input), Decision::PrivateNoStore);
    }

    #[test]
    fn an_anonymous_404_is_never_public_and_may_carry_nothing() {
        let mut input = base();
        input.status_is_200 = false;
        assert_eq!(decide(&input), Decision::Nothing);
    }

    #[test]
    fn a_non_html_response_is_never_public() {
        let mut input = base();
        input.is_html = false;
        assert_eq!(decide(&input), Decision::Nothing);
    }

    #[test]
    fn a_header_negotiated_language_is_never_public() {
        let mut input = base();
        input.language_publicly_cacheable = false;
        assert_eq!(decide(&input), Decision::Nothing);
    }

    #[test]
    fn header_token_validation() {
        assert!(is_valid_header_token("Surrogate-Key"));
        assert!(is_valid_header_token("Cache-Tag"));
        assert!(is_valid_header_token("Edge-Cache-Tag"));
        assert!(!is_valid_header_token(""));
        assert!(!is_valid_header_token("Not A Header"));
        assert!(!is_valid_header_token("X-Evil:\r\nFoo"));
        assert!(!is_valid_header_token("Tag/Header"));
    }

    #[test]
    fn config_defaults_to_off() {
        let settings: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
        let config =
            EdgeCacheConfig::from_lookup(&|name| settings.get(name).map(|v| (*v).to_string()))
                .expect("defaults parse");
        assert_eq!(config.max_age, 0);
        assert_eq!(config.s_maxage, 0);
        assert_eq!(config.tag_header, DEFAULT_TAG_HEADER);
    }

    #[test]
    fn config_reads_every_setting() {
        let settings: std::collections::HashMap<&str, &str> = [
            ("EDGE_CACHE_MAX_AGE", "60"),
            ("EDGE_CACHE_S_MAXAGE", "600"),
            ("EDGE_CACHE_TAG_HEADER", "Cache-Tag"),
        ]
        .into_iter()
        .collect();
        let config =
            EdgeCacheConfig::from_lookup(&|name| settings.get(name).map(|v| (*v).to_string()))
                .expect("valid settings parse");
        assert_eq!(config.max_age, 60);
        assert_eq!(config.s_maxage, 600);
        assert_eq!(config.tag_header, "Cache-Tag");
    }

    #[test]
    fn an_unparseable_max_age_refuses_to_start() {
        let settings: std::collections::HashMap<&str, &str> =
            [("EDGE_CACHE_MAX_AGE", "not-a-number")]
                .into_iter()
                .collect();
        let err =
            EdgeCacheConfig::from_lookup(&|name| settings.get(name).map(|v| (*v).to_string()))
                .expect_err("not a number must refuse to start");
        assert!(err.to_string().contains("EDGE_CACHE_MAX_AGE"));
    }

    #[test]
    fn an_invalid_tag_header_name_refuses_to_start() {
        let settings: std::collections::HashMap<&str, &str> =
            [("EDGE_CACHE_TAG_HEADER", "Not A Header")]
                .into_iter()
                .collect();
        let err =
            EdgeCacheConfig::from_lookup(&|name| settings.get(name).map(|v| (*v).to_string()))
                .expect_err("an invalid header name must refuse to start");
        assert!(err.to_string().contains("EDGE_CACHE_TAG_HEADER"));
    }

    #[test]
    fn a_whitespace_only_tag_header_refuses_to_start_rather_than_defaulting() {
        let settings: std::collections::HashMap<&str, &str> =
            [("EDGE_CACHE_TAG_HEADER", "   ")].into_iter().collect();
        let err =
            EdgeCacheConfig::from_lookup(&|name| settings.get(name).map(|v| (*v).to_string()))
                .expect_err("a blank, but present, setting must refuse to start");
        assert!(err.to_string().contains("EDGE_CACHE_TAG_HEADER"));
    }

    #[test]
    fn a_tag_header_that_would_overwrite_a_reserved_header_refuses_to_start() {
        for name in ["Vary", "Cache-Control", "content-length", "Content-Type"] {
            let settings: std::collections::HashMap<&str, &str> =
                [("EDGE_CACHE_TAG_HEADER", name)].into_iter().collect();
            let err = EdgeCacheConfig::from_lookup(&|n| settings.get(n).map(|v| (*v).to_string()))
                .expect_err(&format!("{name} must refuse to start"));
            assert!(err.to_string().contains("EDGE_CACHE_TAG_HEADER"));
        }
    }

    #[test]
    fn tags_header_includes_site_always() {
        let collected = BTreeSet::new();
        assert_eq!(tags_header_value(&collected, "Cache-Tag"), "site");
    }

    #[test]
    fn tags_header_joins_every_collected_tag() {
        let collected = BTreeSet::from(["items".to_string(), "item:abc".to_string()]);
        let value = tags_header_value(&collected, "Cache-Tag");
        assert!(value.contains("site"));
        assert!(value.contains("items"));
        assert!(value.contains("item:abc"));
    }

    #[test]
    fn the_default_surrogate_key_header_is_space_separated() {
        let collected = BTreeSet::from(["item:abc".to_string()]);
        let value = tags_header_value(&collected, DEFAULT_TAG_HEADER);
        // Fastly and Varnish split a `Surrogate-Key` value on whitespace, not
        // commas: joining with a comma would make every tag part of one
        // single, unpurgeable key.
        assert!(!value.contains(','), "{value:?} must not be comma joined");
        let parts: Vec<&str> = value.split(' ').collect();
        assert!(parts.contains(&"site"));
        assert!(parts.contains(&"item:abc"));
    }

    #[test]
    fn a_configured_cloudflare_style_header_is_comma_separated() {
        let collected = BTreeSet::from(["item:abc".to_string()]);
        let value = tags_header_value(&collected, "Cache-Tag");
        assert_eq!(value, "item:abc,site");
    }

    #[test]
    fn an_oversized_tag_header_drops_item_tags_but_keeps_items_and_site() {
        let mut collected = BTreeSet::new();
        for n in 0..2000 {
            collected.insert(format!("item:{n:032}"));
        }
        collected.insert("items".to_string());
        let value = tags_header_value(&collected, "Cache-Tag");
        assert!(
            value.len() <= MAX_TAG_HEADER_BYTES,
            "dropping item: tags must bring it under the cap"
        );
        assert!(value.contains("items"));
        assert!(value.contains("site"));
        assert!(!value.contains("item:"));
    }

    #[test]
    fn an_oversized_tag_header_keeps_items_even_when_no_gather_ran() {
        // A page that loaded enough individual items to overflow the cap, but
        // ran no gather query, still has nothing to name each item by once
        // the overflow fallback drops them: it must fall back to depending on
        // every item, the same as a gather-listed page, or an edit to any one
        // of those items would never purge it.
        let mut collected = BTreeSet::new();
        for n in 0..2000 {
            collected.insert(format!("item:{n:032}"));
        }
        let value = tags_header_value(&collected, "Cache-Tag");
        assert!(value.len() <= MAX_TAG_HEADER_BYTES);
        assert!(
            value.contains("items"),
            "items must be kept even without a prior gather: {value:?}"
        );
        assert!(!value.contains("item:"));
    }

    #[test]
    fn request_cookie_detection_matches_only_the_named_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("other=1; id=abc123; third=2"),
        );
        assert!(request_has_cookie(&headers, "id"));
        assert!(!request_has_cookie(&headers, "nonexistent"));
    }

    #[test]
    fn request_cookie_detection_checks_every_split_cookie_header() {
        // HTTP allows a request to repeat the `Cookie` field across more than
        // one header line; the session cookie landing in anything but the
        // first one must still be found.
        let mut headers = HeaderMap::new();
        headers.append(header::COOKIE, HeaderValue::from_static("other=1"));
        headers.append(header::COOKIE, HeaderValue::from_static("id=abc123"));
        assert!(request_has_cookie(&headers, "id"));
    }

    #[test]
    fn is_html_content_type_matches_only_the_exact_subtype_case_insensitively() {
        assert!(is_html_content_type("text/html"));
        assert!(is_html_content_type("Text/HTML; charset=utf-8"));
        assert!(is_html_content_type("  text/html ; charset=utf-8"));
        assert!(!is_html_content_type("text/html-example"));
        assert!(!is_html_content_type("application/json"));
        assert!(!is_html_content_type("text/plain"));
    }

    #[test]
    fn vary_cookie_is_added_once_and_merged_with_existing() {
        let mut headers = HeaderMap::new();
        merge_vary_cookie(&mut headers);
        assert_eq!(headers.get(header::VARY).unwrap(), "Cookie");

        let mut headers = HeaderMap::new();
        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        merge_vary_cookie(&mut headers);
        assert_eq!(
            headers.get(header::VARY).unwrap(),
            "Accept-Encoding, Cookie"
        );

        // Already present: unchanged, not duplicated.
        let mut headers = HeaderMap::new();
        headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
        merge_vary_cookie(&mut headers);
        assert_eq!(headers.get(header::VARY).unwrap(), "Cookie");
    }

    #[test]
    fn vary_cookie_keeps_every_dimension_from_separate_vary_header_lines() {
        // A handler may send `Vary` as more than one header field rather than
        // one comma-joined value; merging in Cookie must not drop the others.
        let mut headers = HeaderMap::new();
        headers.append(header::VARY, HeaderValue::from_static("Accept"));
        headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        merge_vary_cookie(&mut headers);
        let merged = headers.get(header::VARY).unwrap().to_str().unwrap();
        let parts: Vec<&str> = merged.split(',').map(str::trim).collect();
        assert!(parts.contains(&"Accept"), "{merged:?}");
        assert!(parts.contains(&"Accept-Encoding"), "{merged:?}");
        assert!(parts.contains(&"Cookie"), "{merged:?}");
        assert_eq!(headers.get_all(header::VARY).iter().count(), 1);
    }
}
