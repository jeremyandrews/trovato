#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Rust page cache against its Lean model (B400s).
//!
//! `verification/Trovato/PageCache.lean` models the anonymous page cache
//! (B313): the request gate and key, the lookup, the store gate, the store and
//! the invalidation, over any interleaving of the steps of many requests.
//! `verification/Trovato/PageCacheTheorems.lean` proves what it guarantees.
//! Those proofs carry over to the Rust only as far as the two agree, and this
//! test checks that: it generates runs of lookups, checks, stores, commits,
//! writes, purges, clears (each half its own step) and expiries, so other
//! requests' steps fall between a lookup and its check and between a store
//! and its `SET`, runs each against the Rust cache on a real Redis and
//! sends it to the model's oracle, `trovato_spec --page-cache`, as one JSON
//! line, and compares every answer.
//!
//! The generator builds requests as raw requests (method, `Cookie` lines with
//! the session cookie sometimes in a second line, `Authorization`, the host in
//! any case, the scheme, the tenant, paths and queries around their limits)
//! and responses as raw responses (status, content type, `Set-Cookie`, a
//! handler's or a plugin's `Cache-Control`, `Vary`, bodies around the size
//! cap, of known and unknown size). The model is given the facts the generator
//! knows it built, so the Rust's own reading of the raw headers is checked
//! too. Each lookup's key is checked as the SHA 256 of the model's pre hash
//! encoding.
//!
//! Beside the model, two properties are checked of the Rust alone: a hit
//! serves the status, content type, language, length and whole body the
//! store was given, records its tags, and leaves the same edge cache headers
//! as the miss that stored it (`hit_equals_miss`); and no hit serves a page
//! rendered before a write whose purge has since completed (`freshness` with
//! `no_race`).
//!
//! The test uses the page cache's keys (`page:v1:*`) of Redis database 12
//! (`cache_test` keeps only its generation keys there). Each case deletes the
//! entries it made, the version hash and the purge counter before it runs and
//! after; before the first case a `SCAN` deletes the entries a run stopped
//! before its cleanup may have left. A lock file in the temporary directory
//! keeps two copies of the test on one machine from sharing them.
//!
//! Skipped (each test returns at once, passing) unless `TROVATO_SPEC_BIN`
//! names the oracle. CI's Lean job always sets it, and starts Redis:
//!
//! ```sh
//! cd verification && lake build
//! TROVATO_SPEC_BIN=$PWD/.lake/build/bin/trovato_spec PROPTEST_CASES=20000 \
//!   cargo test -p trovato-kernel --test page_cache_lean_differential_test -- --nocapture
//! ```

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, Request, header};
use axum::response::Response;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use redis::aio::MultiplexedConnection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trovato_kernel::cache::page::{
    self, Lookup, LookupRead, MAX_BODY_BYTES, PageCache, PreparedStore, Read,
};
use trovato_kernel::edge_cache::PurgeScope;
use trovato_kernel::edge_cache::tags::{self, SITE};
use trovato_kernel::middleware::edge_cache::{
    CacheControlIfSetsCookie, LayerSettings, cache_layer_headers, page_cache_storable,
};
use trovato_kernel::middleware::page_cache::{hit_response, lookup_key, mark_response};
use trovato_kernel::middleware::{LanguageSource, PluginBody, ResolvedLanguageSource};
use trovato_kernel::models::tenant::{DEFAULT_TENANT_ID, TenantContext};
use trovato_kernel::session::SESSION_COOKIE_NAME;
use uuid::Uuid;

/// The Redis database whose `page:v1:*` keys this test owns.
const REDIS_DB: u32 = 12;

/// The oracle, started once per test.
struct Oracle {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Oracle {
    /// `None` when `TROVATO_SPEC_BIN` is not set.
    fn start() -> Option<Self> {
        let Ok(bin) = std::env::var("TROVATO_SPEC_BIN") else {
            eprintln!("skipped: TROVATO_SPEC_BIN is not set (see verification/README.md)");
            return None;
        };
        let mut child = Command::new(&bin)
            .arg("--page-cache")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("start the Lean oracle {bin}: {e}"));
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Some(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// The model's answer to one run.
    fn ask(&mut self, input: &Value) -> Value {
        let line = input.to_string();
        writeln!(self.stdin, "{line}").expect("write to the oracle");
        self.stdin.flush().expect("flush to the oracle");
        let mut answer = String::new();
        self.stdout
            .read_line(&mut answer)
            .expect("read from the oracle");
        assert!(!answer.is_empty(), "the oracle closed its output on {line}");
        serde_json::from_str(&answer)
            .unwrap_or_else(|e| panic!("the oracle wrote {answer:?} for {line}: {e}"))
    }
}

impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `REDIS_URL` with the database replaced by [`REDIS_DB`].
fn redis_url() -> String {
    let base = trovato_test_utils::env::redis_url();
    let (base, query) = base
        .split_once('?')
        .map_or((base.as_str(), None), |(b, q)| (b, Some(q)));
    let after_scheme = base.find("://").map_or(0, |p| p + 3);
    let host_part = match base[after_scheme..].find('/') {
        Some(p) => &base[..after_scheme + p],
        None => base,
    };
    match query {
        Some(q) => format!("{host_part}/{REDIS_DB}?{q}"),
        None => format!("{host_part}/{REDIS_DB}"),
    }
}

/// The two sites a case's requests are of (`ReqSpec::tenant`).
const SITES: [Uuid; 2] = [
    DEFAULT_TENANT_ID,
    Uuid::from_u128(0xB400_5000_0000_0000_0000_0000_0000_0001),
];

/// Delete the keys a case may have made: the entries under `keys`, the
/// version hash and the purge counters. Nothing else in the database is
/// touched.
async fn reset(conn: &mut MultiplexedConnection, keys: &BTreeSet<String>) {
    let _: () = redis::cmd("DEL")
        .arg(page::TAGS_KEY)
        .arg(page::NETWORK_PURGES_KEY)
        .arg(SITES.map(page::site_purges_key).to_vec())
        .arg(keys.iter().collect::<Vec<_>>())
        .query_async(conn)
        .await
        .expect("delete the page cache keys of a case");
}

/// Before the first case: delete the entries a run of this test stopped
/// before cleaning up may have left (they live a minute), walking the page
/// cache's entries with `SCAN`, never `KEYS`.
async fn sweep(conn: &mut MultiplexedConnection) {
    let mut cursor: u64 = 0;
    loop {
        let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(format!("{}e:*", page::KEY_PREFIX))
            .arg("COUNT")
            .arg(1000)
            .query_async(conn)
            .await
            .expect("scan page cache entries");
        if !keys.is_empty() {
            let _: () = redis::cmd("DEL")
                .arg(&keys)
                .query_async(conn)
                .await
                .expect("delete page cache entries");
        }
        if next == 0 {
            break;
        }
        cursor = next;
    }
    reset(conn, &BTreeSet::new()).await;
}

// ---------------------------------------------------------------------------
// The generator
// ---------------------------------------------------------------------------

const HOSTS: [&str; 2] = ["a.test", "B.Test"];
const METHODS: [&str; 5] = ["GET", "HEAD", "POST", "PUT", "DELETE"];
const TAGS: [&str; 5] = ["item:1", "item:2", "items", "lens:page.full", "site"];

fn long_path(len: usize) -> String {
    format!("/{}", "p".repeat(len - 1))
}

/// Paths: a few short ones, so requests meet, and some around the limit.
fn path_of(i: usize) -> String {
    match i {
        0 => "/".into(),
        1 => "/a".into(),
        2 => "/a/b".into(),
        3 => long_path(page::MAX_PATH_BYTES - 2),
        4 => long_path(page::MAX_PATH_BYTES),
        _ => long_path(page::MAX_PATH_BYTES + 1),
    }
}

fn query_of(i: usize) -> String {
    match i {
        0 => String::new(),
        1 => "x=1".into(),
        2 => "x=1&y=%20".into(),
        3 => "q".repeat(page::MAX_QUERY_BYTES),
        _ => "q".repeat(page::MAX_QUERY_BYTES + 1),
    }
}

/// `Cookie` lines, and whether they carry the session cookie.
fn cookies_of(i: usize) -> (Vec<String>, bool) {
    let s = SESSION_COOKIE_NAME;
    match i {
        0 => (vec![], false),
        1 => (vec!["theme=dark".into()], false),
        2 => (vec![format!("{s}x=1")], false),
        3 => (vec![format!("{s}=abc")], true),
        4 => (vec!["theme=dark".into(), format!("{s}=abc")], true),
        5 => (vec![format!("a=1; {s}=2")], true),
        _ => (vec![format!(" {s} =v")], true),
    }
}

#[derive(Debug, Clone)]
struct ReqSpec {
    /// 0 and 1: [`HOSTS`]; 2: no `Host`; 3: an empty one.
    host: usize,
    /// 0: as written; 1: upper case; 2: lower case.
    host_case: usize,
    path: usize,
    query: usize,
    method: usize,
    cookies: usize,
    authorization: bool,
    https: bool,
    other_tenant: bool,
    tenant_header: bool,
    requested: bool,
}

fn req_spec() -> impl Strategy<Value = ReqSpec> {
    (
        prop_oneof![10 => Just(0usize), 2 => Just(1usize), 1 => 2..4usize],
        0..3usize,
        prop_oneof![10 => Just(0usize), 3 => 1..3usize, 1 => 3..6usize],
        prop_oneof![12 => Just(0usize), 2 => 1..3usize, 1 => 3..5usize],
        prop_oneof![10 => Just(0usize), 2 => Just(1usize), 1 => 2..5usize],
        prop_oneof![8 => 0..3usize, 2 => 3..7usize],
        prop::bool::weighted(0.1),
        prop::bool::weighted(0.2),
        prop::bool::weighted(0.1),
        prop::bool::weighted(0.2),
        prop::bool::weighted(0.1),
    )
        .prop_map(
            |(
                host,
                host_case,
                path,
                query,
                method,
                cookies,
                authorization,
                https,
                other_tenant,
                tenant_header,
                requested,
            )| ReqSpec {
                host,
                host_case,
                path,
                query,
                method,
                cookies,
                authorization,
                https,
                other_tenant,
                tenant_header,
                requested,
            },
        )
}

impl ReqSpec {
    fn host(&self) -> Option<String> {
        let h = match self.host {
            0 | 1 => HOSTS[self.host].to_string(),
            2 => return None,
            _ => return Some(String::new()),
        };
        Some(match self.host_case {
            0 => h,
            1 => h.to_ascii_uppercase(),
            _ => h.to_ascii_lowercase(),
        })
    }

    fn tenant(&self) -> Uuid {
        SITES[usize::from(self.other_tenant)]
    }

    fn method(&self) -> Method {
        Method::from_bytes(METHODS[self.method].as_bytes()).expect("method")
    }

    fn requested(&self) -> Option<&'static str> {
        self.requested.then_some("/")
    }

    /// The request as the lookup middleware sees it.
    fn build(&self) -> Request<Body> {
        let query = query_of(self.query);
        let uri = if query.is_empty() {
            path_of(self.path)
        } else {
            format!("{}?{query}", path_of(self.path))
        };
        let mut request = Request::builder()
            .method(self.method())
            .uri(uri)
            .body(Body::empty())
            .expect("request");
        let headers = request.headers_mut();
        if let Some(host) = self.host() {
            headers.insert(header::HOST, HeaderValue::from_str(&host).expect("host"));
        }
        for line in cookies_of(self.cookies).0 {
            headers.append(
                header::COOKIE,
                HeaderValue::from_str(&line).expect("cookie"),
            );
        }
        if self.authorization {
            headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer t"));
        }
        if self.tenant_header {
            headers.insert("x-tenant-id", HeaderValue::from_static("other"));
        }
        let mut tenant = TenantContext::default_tenant();
        tenant.id = self.tenant();
        request.extensions_mut().insert(tenant);
        if let Some(asked) = self.requested() {
            request
                .extensions_mut()
                .insert(trovato_kernel::middleware::RequestedPath(asked.to_string()));
        }
        request
    }

    /// The facts the model is given.
    fn model(&self) -> Value {
        let method = METHODS[self.method];
        json!({
            "get_or_head": method == "GET" || method == "HEAD",
            "head": method == "HEAD",
            "has_session_cookie": cookies_of(self.cookies).1,
            "has_authorization": self.authorization,
            "host": self.host(),
            "tenant": self.tenant().to_string(),
            "tenant_from_header": self.other_tenant && self.tenant_header,
            "https": self.https,
            "requested": self.requested(),
            "path": path_of(self.path),
            "query": query_of(self.query),
        })
    }

    /// The same URL as a plain anonymous `GET`, for an expiry.
    fn plain(&self) -> Self {
        Self {
            method: 0,
            cookies: 0,
            authorization: false,
            tenant_header: false,
            ..self.clone()
        }
    }
}

/// Content types, and whether each is HTML.
const CONTENT_TYPES: [Option<&str>; 6] = [
    Some("text/html; charset=utf-8"),
    Some("TEXT/HTML"),
    Some("text/html ; charset=x"),
    Some("text/html-example"),
    Some("application/json"),
    None,
];
const STATUSES: [u16; 4] = [200, 404, 500, 301];
const CACHE_CONTROL: [&[&str]; 4] = [&[], &["public, max-age=60"], &["foo"], &["no-store"]];
/// Body sizes in bytes: small, or just under, at and over the cap.
const SIZES: [usize; 4] = [0, MAX_BODY_BYTES - 1, MAX_BODY_BYTES, MAX_BODY_BYTES + 1];

#[derive(Debug, Clone)]
struct RespSpec {
    status: usize,
    content_type: usize,
    content_language: usize,
    sets_cookie: bool,
    language_public: bool,
    plugin_body: bool,
    cache_control: usize,
    if_sets_cookie: bool,
    vary: bool,
    sandboxed: bool,
    size_known: bool,
    size: usize,
    wide_pad: bool,
    utf8: bool,
    /// A bit for each of [`TAGS`].
    tags: u8,
    many_tags: bool,
    map: bool,
}

fn resp_spec() -> impl Strategy<Value = RespSpec> {
    (
        (
            prop_oneof![8 => Just(0usize), 1 => 1..4usize],
            prop_oneof![8 => 0..3usize, 1 => 3..6usize],
            0..3usize,
            prop::bool::weighted(0.1),
            prop::bool::weighted(0.9),
            prop::bool::weighted(0.2),
            prop_oneof![8 => Just(0usize), 1 => 1..4usize],
            prop::bool::weighted(0.3),
            prop::bool::weighted(0.1),
        ),
        (
            prop::bool::weighted(0.05),
            prop::bool::weighted(0.9),
            prop_oneof![60 => Just(0usize), 1 => 1..4usize],
            any::<bool>(),
            prop::bool::weighted(0.95),
            any::<u8>(),
            prop::bool::weighted(0.01),
            prop::bool::weighted(0.1),
        ),
    )
        .prop_map(
            |(
                (
                    status,
                    content_type,
                    content_language,
                    sets_cookie,
                    language_public,
                    plugin_body,
                    cache_control,
                    if_sets_cookie,
                    vary,
                ),
                (sandboxed, size_known, size, wide_pad, utf8, tags, many_tags, map),
            )| RespSpec {
                status,
                content_type,
                content_language,
                sets_cookie,
                language_public,
                plugin_body,
                cache_control,
                if_sets_cookie,
                vary,
                sandboxed,
                size_known,
                size,
                wide_pad,
                utf8,
                tags,
                many_tags,
                map,
            },
        )
}

impl RespSpec {
    fn tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = TAGS
            .iter()
            .enumerate()
            .filter(|(i, _)| self.tags & (1 << i) != 0)
            .map(|(_, t)| (*t).to_string())
            .collect();
        if self.many_tags {
            tags.extend((0..300).map(|i| format!("t:{i}")));
        }
        tags.sort();
        tags
    }

    fn content_language(&self) -> Option<&'static str> {
        [None, Some("it"), Some("en")][self.content_language]
    }

    /// Two bytes a character when `wide_pad`, so a body at the cap in bytes
    /// is half of it in characters, and a byte limit read as a character
    /// limit would show.
    fn pad_char(&self) -> char {
        if self.wide_pad { 'é' } else { 'x' }
    }

    /// The body: `prefix` padded to at least the size class in bytes (or
    /// four characters), and how many pad characters. With a two byte pad a
    /// body lands on its size class or one byte past it.
    fn body(&self, prefix: &str) -> (String, usize) {
        let target = SIZES[self.size].max(prefix.len() + 8);
        let pad_len = self.pad_char().len_utf8();
        let pad = if self.size == 0 {
            4
        } else {
            (target - prefix.len()).div_ceil(pad_len)
        };
        let mut body = prefix.to_string();
        body.extend(std::iter::repeat_n(self.pad_char(), pad));
        (body, pad)
    }

    /// The finished response, as the edge cache layer sees it.
    fn build(&self, body: &str) -> Response {
        let mut bytes = body.as_bytes().to_vec();
        if !self.utf8 {
            bytes.push(0xff);
        }
        let body = if self.size_known {
            Body::from(bytes)
        } else {
            Body::from_stream(tokio_stream::once(Ok::<_, std::io::Error>(Bytes::from(
                bytes,
            ))))
        };
        let mut response = Response::new(body);
        *response.status_mut() =
            axum::http::StatusCode::from_u16(STATUSES[self.status]).expect("status");
        let headers = response.headers_mut();
        if let Some(ct) = CONTENT_TYPES[self.content_type] {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
        }
        if let Some(lang) = self.content_language() {
            headers.insert(header::CONTENT_LANGUAGE, HeaderValue::from_static(lang));
        }
        if self.sets_cookie {
            headers.insert(header::SET_COOKIE, HeaderValue::from_static("s=1"));
        }
        for line in CACHE_CONTROL[self.cache_control] {
            headers.append(header::CACHE_CONTROL, HeaderValue::from_static(line));
        }
        if self.vary {
            headers.insert(header::VARY, HeaderValue::from_static("Accept-Language"));
        }
        let ext = response.extensions_mut();
        ext.insert(ResolvedLanguageSource(if self.language_public {
            LanguageSource::UrlPrefix
        } else {
            LanguageSource::Default
        }));
        if self.plugin_body {
            ext.insert(PluginBody);
        }
        if self.if_sets_cookie {
            ext.insert(CacheControlIfSetsCookie("private, no-store"));
        }
        mark_response(&mut response, self.sandboxed, self.map);
        response
    }

    fn model(&self, body: &str, pad: usize) -> Value {
        let prefix_len = body.len() - pad * self.pad_char().len_utf8();
        json!({
            "status": STATUSES[self.status],
            "content_type": CONTENT_TYPES[self.content_type],
            "content_language": self.content_language(),
            "sets_cookie": self.sets_cookie,
            "language_publicly_cacheable": self.language_public,
            "plugin_body": self.plugin_body,
            "cache_control": CACHE_CONTROL[self.cache_control],
            "cache_control_if_sets_cookie": self.if_sets_cookie.then_some("private, no-store"),
            "vary": if self.vary { vec!["Accept-Language"] } else { vec![] },
            "sandboxed": self.sandboxed,
            "size_known": self.size_known,
            "body": &body[..prefix_len],
            "pad": pad,
            "pad_char": self.pad_char().to_string(),
            "body_utf8": self.utf8,
            "tags": self.tags(),
            "map": self.map,
        })
    }
}

#[derive(Debug, Clone)]
enum Step {
    /// A request arrives and reads the entry and the purge counter; with no
    /// entry its render begins.
    Lookup(ReqSpec),
    /// An entry found by an earlier lookup (picked by index) has its versions
    /// read: a hit, or its render begins (and a stale entry is deleted).
    Check(usize),
    /// The render begun by an earlier lookup (picked by index) finishes and
    /// reads the versions and purge counter to store.
    Store(usize, RespSpec),
    /// A store decided earlier (picked by index) writes its entry.
    Commit(usize),
    /// A write changes the data behind a tag, on one site (`Some`, an index
    /// of [`SITES`]) or on every site (`None`).
    Write(Option<usize>, usize),
    /// The drain applies every tag written since the last drain, each in its
    /// write's scope.
    Drain,
    /// An explicit purge of some tags in a scope, or of everything.
    Purge(Option<usize>, u8, bool),
    /// `clear_everywhere` begins: its first increment of `site`.
    Clear,
    /// A `clear_everywhere` begun earlier ends: its second increment.
    ClearEnd,
    /// An entry's time to live ends.
    Expire(ReqSpec),
}

/// A write's scope: one of the two sites, or every site.
fn scope() -> impl Strategy<Value = Option<usize>> {
    prop_oneof![Just(None), Just(Some(0)), Just(Some(1))]
}

/// What a write in `scope` of `tag` changes, as the data and the field it is
/// purged by are named: the tag's site form for a site, the tag for every
/// site.
fn data_key(scope: Option<usize>, tag: &str) -> String {
    match scope {
        Some(site) => tags::site_form(SITES[site], tag),
        None => tag.to_string(),
    }
}

/// `scope` as the drain names it, and as the oracle reads it.
fn purge_scope(scope: Option<usize>) -> (PurgeScope, Value) {
    match scope {
        Some(site) => (
            PurgeScope::Site(SITES[site]),
            json!(SITES[site].to_string()),
        ),
        None => (PurgeScope::Network, Value::Null),
    }
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        8 => req_spec().prop_map(Step::Lookup),
        8 => any::<usize>().prop_map(Step::Check),
        5 => (any::<usize>(), resp_spec()).prop_map(|(i, r)| Step::Store(i, r)),
        8 => any::<usize>().prop_map(Step::Commit),
        2 => (scope(), 0..4usize).prop_map(|(s, t)| Step::Write(s, t)),
        2 => Just(Step::Drain),
        1 => (scope(), any::<u8>(), prop::bool::weighted(0.2))
            .prop_map(|(s, t, a)| Step::Purge(s, t, a)),
        1 => Just(Step::Clear),
        1 => Just(Step::ClearEnd),
        1 => req_spec().prop_map(Step::Expire),
    ]
}

fn run_strategy() -> impl Strategy<Value = (u64, Vec<Step>)> {
    (
        prop::sample::select(vec![0u64, 600]),
        prop::collection::vec(step(), 1..64),
    )
}

// ---------------------------------------------------------------------------
// Running a case
// ---------------------------------------------------------------------------

const SETTINGS_MAX_AGE: u64 = 60;

fn settings(s_maxage: u64) -> LayerSettings {
    LayerSettings {
        max_age: SETTINGS_MAX_AGE,
        s_maxage,
        single_language_site: false,
    }
}

/// A render in flight on the Rust side.
struct Render<'k> {
    rid: usize,
    spec: ReqSpec,
    key: &'k str,
    purges: page::Purges,
    /// The data version of each tag when the render began.
    snapshot: BTreeMap<String, u64>,
}

/// An entry a lookup found, waiting for its check.
struct Found<'k> {
    rid: usize,
    spec: ReqSpec,
    key: &'k str,
    read: LookupRead<'k>,
    /// The page this case stored under the key, as it was when the entry was
    /// read.
    page: Option<Rc<StoredPage>>,
}

/// A store decided, waiting for its `SET`.
struct Writing<'k> {
    rid: usize,
    key: &'k str,
    prepared: PreparedStore<'k>,
    page: Rc<StoredPage>,
}

/// What a store gave the cache and what the miss that stored it left, to
/// compare with every hit that serves it.
struct StoredPage {
    status: u16,
    content_type: String,
    content_language: Option<String>,
    body: String,
    /// The tags the store was given (those the render recorded, and `site`).
    tags: BTreeSet<String>,
    /// The tags the render recorded.
    recorded: BTreeSet<String>,
    /// The miss's `Cache-Control` and `Vary`.
    edge: EdgeHeaders,
}

/// A response's `Cache-Control` and `Vary` lines.
type EdgeHeaders = (Vec<String>, Vec<String>);

/// The edge headers a response left: `Cache-Control` and `Vary`.
fn edge_headers(headers: &HeaderMap) -> EdgeHeaders {
    let read = |name| {
        headers
            .get_all(name)
            .iter()
            .map(|v| v.to_str().unwrap_or("?").to_string())
            .collect()
    };
    (read(header::CACHE_CONTROL), read(header::VARY))
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .map(|v| v.to_str().unwrap_or("?").to_string())
}

/// The tag header's tags: those recorded, and `site`.
fn header_tags(recorded: &BTreeSet<String>) -> BTreeSet<String> {
    let mut tags = recorded.clone();
    tags.insert(SITE.to_string());
    tags
}

fn sorted_pairs(tags: &[String], versions: &[u64]) -> Vec<(String, u64)> {
    let mut pairs: Vec<(String, u64)> =
        tags.iter().cloned().zip(versions.iter().copied()).collect();
    pairs.sort();
    pairs
}

/// What one case checks, beside the model, when it ends.
#[derive(Default)]
struct Counts {
    hits: u64,
    stored: u64,
    refused: u64,
    lookups: u64,
}

/// The key each lookup and expiry of a case uses, by step.
fn case_keys(steps: &[Step]) -> Vec<Option<String>> {
    steps
        .iter()
        .map(|step| match step {
            Step::Lookup(spec) => lookup_key(&spec.build(), || spec.https),
            Step::Expire(spec) => {
                let plain = spec.plain();
                lookup_key(&plain.build(), || plain.https)
            }
            _ => None,
        })
        .collect()
}

/// A hit, checked of the Rust alone: it serves the page the case stored,
/// whole, records its tags, and leaves the edge headers of the miss that
/// stored it (`hit_equals_miss`); and it serves no data a completed purge
/// has since replaced (`freshness` with `no_race`).
async fn check_hit(
    spec: &ReqSpec,
    page: Option<&StoredPage>,
    entry: &page::Entry,
    data: &BTreeMap<String, u64>,
    unpurged: &BTreeSet<String>,
    settings: &LayerSettings,
) -> Result<(), String> {
    let Some(page) = page else {
        return Err("a hit served an entry this case never stored".into());
    };
    for (tag, version) in parse_snapshot(&entry.body) {
        if !unpurged.contains(&tag) && data.get(&tag).copied().unwrap_or(0) != version {
            return Err(format!(
                "a hit served {tag} at version {version} after the purge of its write to {}",
                data.get(&tag).copied().unwrap_or(0)
            ));
        }
    }
    let head = spec.method() == Method::HEAD;
    let recorded = Arc::new(Mutex::new(BTreeSet::new()));
    let mut hit = tags::scope(recorded.clone(), async {
        hit_response(entry.clone(), head)
    })
    .await;
    let recorded = recorded.lock().expect("tags").clone();
    let request = spec.build();
    cache_layer_headers(&spec.method(), request.headers(), settings, &mut hit);
    let served = (
        hit.status().as_u16(),
        header_str(hit.headers(), header::CONTENT_TYPE),
        header_str(hit.headers(), header::CONTENT_LANGUAGE),
        header_str(hit.headers(), header::CONTENT_LENGTH),
    );
    let stored = (
        page.status,
        Some(page.content_type.clone()),
        page.content_language.clone(),
        Some(page.body.len().to_string()),
    );
    if served != stored {
        return Err(format!(
            "a hit served {served:?}, the store was given {stored:?}"
        ));
    }
    let body = axum::body::to_bytes(std::mem::take(hit.body_mut()), usize::MAX)
        .await
        .map_err(|e| e.to_string())?;
    let expected: &[u8] = if head { b"" } else { page.body.as_bytes() };
    if body != expected {
        return Err(format!(
            "a hit served a body of {} bytes ({:x}), the store was given {} bytes ({:x})",
            body.len(),
            Sha256::digest(&body),
            expected.len(),
            Sha256::digest(expected)
        ));
    }
    if recorded != page.tags {
        return Err(format!(
            "a hit recorded {recorded:?}, the store was given {:?}",
            page.tags
        ));
    }
    if header_tags(&recorded) != header_tags(&page.recorded) {
        return Err(format!(
            "a hit's tag header names {:?}, the miss's {:?}",
            header_tags(&recorded),
            header_tags(&page.recorded)
        ));
    }
    let edge = edge_headers(hit.headers());
    if edge != page.edge {
        return Err(format!(
            "a hit left {edge:?}, the miss that stored it {:?}",
            page.edge
        ));
    }
    Ok(())
}

/// Run a case on the Rust side; return its answers in the oracle's shape and
/// the events to send the oracle. The cache under test connects by itself
/// through `redis`; `conn` is the test's own connection, for the expiries.
#[allow(clippy::too_many_lines)] // one flat interpreter of the generated steps
async fn run_case(
    redis: &redis::Client,
    conn: &mut MultiplexedConnection,
    s_maxage: u64,
    steps: &[Step],
    keys: &[Option<String>],
    counts: &mut Counts,
) -> Result<(Vec<Value>, Vec<Value>), String> {
    let cache = PageCache::new(
        redis.clone(),
        Arc::new(trovato_kernel::metrics::Metrics::new()),
        60,
    );
    let mut events: Vec<Value> = Vec::new();
    let mut answers: Vec<Value> = Vec::new();
    let mut data: BTreeMap<String, u64> = BTreeMap::new();
    // Tags written whose purge has not completed.
    let mut unpurged: BTreeSet<(Option<usize>, String)> = BTreeSet::new();
    let mut found: Vec<Found<'_>> = Vec::new();
    let mut renders: Vec<Render<'_>> = Vec::new();
    let mut writing: Vec<Writing<'_>> = Vec::new();
    // The page each key holds, as the case stored it.
    let mut pages: BTreeMap<&str, Rc<StoredPage>> = BTreeMap::new();
    let mut open_clears = 0usize;
    let mut next_rid = 0usize;
    let settings = settings(s_maxage);

    for (step, key) in steps.iter().zip(keys) {
        match step {
            Step::Lookup(spec) => {
                counts.lookups += 1;
                let rid = next_rid;
                next_rid += 1;
                events.push(json!({"op": "lookup", "rid": rid, "request": spec.model()}));
                let Some(key) = key.as_deref() else {
                    answers.push(json!({"kind": "bypass", "key": Value::Null}));
                    continue;
                };
                match cache.read(key, spec.tenant()).await {
                    Read::Found(read) => {
                        found.push(Found {
                            rid,
                            spec: spec.clone(),
                            key,
                            read,
                            page: pages.get(key).cloned(),
                        });
                        answers.push(json!({"kind": "found", "key": key}));
                    }
                    Read::Miss { purges } => {
                        let purges = purges.ok_or("Redis could not be read")?;
                        renders.push(Render {
                            rid,
                            spec: spec.clone(),
                            key,
                            purges,
                            snapshot: data.clone(),
                        });
                        answers.push(json!({"kind": "miss", "key": key}));
                    }
                }
            }
            Step::Check(pick) => {
                if found.is_empty() {
                    continue;
                }
                let Found {
                    rid,
                    spec,
                    key,
                    read,
                    page,
                } = found.remove(pick % found.len());
                // The check and the delete of a stale entry are one call.
                events.push(json!({"op": "check", "rid": rid}));
                events.push(json!({"op": "evict", "rid": rid}));
                match read.check().await {
                    Lookup::Hit(entry) => {
                        counts.hits += 1;
                        let unpurged: BTreeSet<String> = unpurged
                            .iter()
                            .map(|(scope, tag)| data_key(*scope, tag))
                            .collect();
                        check_hit(&spec, page.as_deref(), &entry, &data, &unpurged, &settings)
                            .await?;
                        answers.push(json!({
                            "kind": "hit",
                            "entry": {
                                "status": entry.status,
                                "content_type": entry.content_type,
                                "content_language": entry.content_language,
                                "body_len": entry.body.len(),
                                "body_head": entry.body.chars().take(64).collect::<String>(),
                                "pairs": sorted_pairs(&entry.fields, &entry.versions),
                                "recorded": entry.tags,
                                "site": spec.tenant().to_string(),
                                "map": entry.map,
                            }
                        }));
                    }
                    Lookup::Miss { purges } => {
                        let purges = purges.ok_or("Redis could not be read")?;
                        renders.push(Render {
                            rid,
                            spec,
                            key,
                            purges,
                            snapshot: data.clone(),
                        });
                        answers.push(json!({"kind": "miss", "key": Value::Null}));
                    }
                }
                answers.push(json!({"kind": "done"}));
            }
            Step::Store(pick, resp) => {
                // A render that is not pending (none began, or it already
                // stored) is a store the model refuses too.
                if renders.is_empty() {
                    continue;
                }
                let render = renders.remove(pick % renders.len());
                let tags = resp.tags();
                let prefix =
                    snapshot_body(render.rid, render.spec.tenant(), &tags, &render.snapshot);
                let (body, pad) = resp.body(&prefix);
                events.push(json!({
                    "op": "store", "rid": render.rid, "response": resp.model(&body, pad),
                    "epoch": "e",
                }));
                let request = render.spec.build();
                let collected: BTreeSet<String> = tags.iter().cloned().collect();
                let mut response = resp.build(&body);
                let page = page_cache_storable(
                    &render.spec.method(),
                    request.headers(),
                    &settings,
                    &mut response,
                    &collected,
                )
                .await;
                let prepared = match page {
                    None => None,
                    Some(page) => {
                        let mut miss = resp.build(&body);
                        cache_layer_headers(
                            &render.spec.method(),
                            request.headers(),
                            &settings,
                            &mut miss,
                        );
                        let stored = Rc::new(StoredPage {
                            status: page.status,
                            content_type: page.content_type.clone(),
                            content_language: page.content_language.clone(),
                            body: page.body.clone(),
                            tags: page.tags.iter().cloned().collect(),
                            recorded: collected,
                            edge: edge_headers(miss.headers()),
                        });
                        cache
                            .prepare_store(
                                render.key,
                                render.spec.tenant(),
                                render.purges,
                                page.status,
                                &page.content_type,
                                page.content_language.as_deref(),
                                page.body,
                                page.tags,
                                page.map,
                            )
                            .await
                            .map(|prepared| (prepared, stored))
                    }
                };
                match prepared {
                    Some((prepared, page)) => {
                        counts.stored += 1;
                        writing.push(Writing {
                            rid: render.rid,
                            key: render.key,
                            prepared,
                            page,
                        });
                        answers.push(json!({"kind": "stored", "stored": true}));
                    }
                    None => {
                        counts.refused += 1;
                        answers.push(json!({"kind": "stored", "stored": false}));
                    }
                }
            }
            Step::Commit(pick) => {
                if writing.is_empty() {
                    continue;
                }
                let w = writing.remove(pick % writing.len());
                events.push(json!({"op": "commit", "rid": w.rid}));
                if !w.prepared.commit().await {
                    return Err("Redis refused the SET".into());
                }
                pages.insert(w.key, w.page);
                answers.push(json!({"kind": "done"}));
            }
            Step::Write(scope, tag) => {
                let tag = TAGS[*tag].to_string();
                *data.entry(data_key(*scope, &tag)).or_default() += 1;
                unpurged.insert((*scope, tag));
            }
            Step::Drain => {
                if unpurged.is_empty() {
                    continue;
                }
                let written = std::mem::take(&mut unpurged);
                let mut batch: Vec<(Option<usize>, Vec<String>)> = Vec::new();
                for (scope, tag) in written {
                    match batch.iter_mut().find(|(s, _)| *s == scope) {
                        Some((_, tags)) => tags.push(tag),
                        None => batch.push((scope, vec![tag])),
                    }
                }
                invalidate_batch(redis, &mut events, &batch, false).await?;
                answers.push(json!({"kind": "done"}));
            }
            Step::Purge(scope, bits, all) => {
                let tags: Vec<String> = TAGS
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| bits & (1 << i) != 0)
                    .map(|(_, t)| (*t).to_string())
                    .collect();
                if *all {
                    unpurged.clear();
                } else {
                    // What this purge completes: each write of a named tag
                    // in its scope, and for every site's purge every site's.
                    unpurged.retain(|(written, tag)| {
                        !(tags.contains(tag) && (scope.is_none() || written == scope))
                    });
                }
                invalidate_batch(redis, &mut events, &[(*scope, tags)], *all).await?;
                answers.push(json!({"kind": "done"}));
            }
            Step::Clear | Step::ClearEnd => {
                if matches!(step, Step::ClearEnd) {
                    if open_clears == 0 {
                        continue;
                    }
                    open_clears -= 1;
                } else {
                    open_clears += 1;
                }
                unpurged.clear();
                events.push(json!({"op": "invalidate", "batch": [], "all": true}));
                page::invalidate(redis, &page::Purge::everything())
                    .await
                    .map_err(|e| e.to_string())?;
                answers.push(json!({"kind": "done"}));
            }
            Step::Expire(spec) => {
                let plain = spec.plain();
                events.push(json!({"op": "expire", "request": plain.model()}));
                if let Some(key) = key.as_deref() {
                    let _: i64 = redis::cmd("DEL")
                        .arg(key)
                        .query_async(conn)
                        .await
                        .map_err(|e| e.to_string())?;
                    pages.remove(key);
                }
                answers.push(json!({"kind": "done"}));
            }
        }
    }
    Ok((events, answers))
}

/// Apply `batch` (tags in a scope) and, with `all`, everything, as the drain
/// does (`edge_cache::page_purge_of`, then `cache::page::invalidate`), and
/// tell the oracle the same.
async fn invalidate_batch(
    redis: &redis::Client,
    events: &mut Vec<Value>,
    batch: &[(Option<usize>, Vec<String>)],
    all: bool,
) -> Result<(), String> {
    let scoped: Vec<(PurgeScope, Vec<String>)> = batch
        .iter()
        .map(|(scope, tags)| (purge_scope(*scope).0, tags.clone()))
        .collect();
    let model: Vec<Value> = batch
        .iter()
        .map(|(scope, tags)| json!({"site": purge_scope(*scope).1, "tags": tags}))
        .collect();
    events.push(json!({"op": "invalidate", "batch": model, "all": all}));
    let purge = trovato_kernel::edge_cache::page_purge_of(&scoped, all);
    page::invalidate(redis, &purge)
        .await
        .map_err(|e| e.to_string())
}

/// The body's start: which render, and the data version of each tag it
/// recorded as the render of a page of `site` read them: the tag's data on
/// its site and on every site.
fn snapshot_body(
    rid: usize,
    site: Uuid,
    tags: &[String],
    snapshot: &BTreeMap<String, u64>,
) -> String {
    let versions: Vec<String> = tags
        .iter()
        .filter(|t| TAGS.contains(&t.as_str()))
        .flat_map(|t| [tags::site_form(site, t), t.clone()])
        .map(|k| format!("{k}={}", snapshot.get(&k).copied().unwrap_or(0)))
        .collect();
    format!("<p>r{rid} {}</p>", versions.join(" "))
}

fn parse_snapshot(body: &str) -> Vec<(String, u64)> {
    let inner = body
        .strip_prefix("<p>")
        .and_then(|b| b.split_once("</p>"))
        .map_or("", |(b, _)| b);
    inner
        .split(' ')
        .skip(1)
        .filter_map(|kv| kv.rsplit_once('='))
        .filter_map(|(k, v)| Some((k.to_string(), v.parse().ok()?)))
        .collect()
}

/// The oracle's answers in the Rust's shape: a key as the Rust writes it, an
/// entry's tags and versions as sorted pairs.
fn normalize(lean: &Value) -> Result<Vec<Value>, String> {
    let outputs = lean
        .get("outputs")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("the oracle answered {lean}"))?;
    Ok(outputs
        .iter()
        .map(|o| {
            let mut o = o.clone();
            if let Some(pre) = o.get("key").and_then(Value::as_str) {
                let bytes = hex::decode(pre).expect("hex preimage");
                o["key"] = json!(format!(
                    "{}e:{}",
                    page::KEY_PREFIX,
                    hex::encode(Sha256::digest(bytes))
                ));
            }
            if let Some(entry) = o.get_mut("entry") {
                let tags: Vec<String> = serde_json::from_value(entry["tags"].clone()).unwrap();
                let versions: Vec<u64> = serde_json::from_value(entry["versions"].clone()).unwrap();
                let obj = entry.as_object_mut().unwrap();
                obj.remove("tags");
                obj.remove("versions");
                obj.insert("pairs".into(), json!(sorted_pairs(&tags, &versions)));
                // The recorded tags, in the Rust's order (a set's).
                let mut recorded: Vec<String> =
                    serde_json::from_value(entry["recorded"].clone()).unwrap_or_default();
                recorded.sort();
                recorded.dedup();
                entry["recorded"] = json!(recorded);
            }
            o
        })
        .collect())
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

#[test]
fn the_rust_page_cache_agrees_with_the_lean_model() {
    let Some(oracle) = Oracle::start() else {
        return;
    };
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(std::env::temp_dir().join("trovato-page-cache-lean-differential.lock"))
        .expect("open the lock file");
    lock.lock().expect("hold the lock file");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let redis = redis::Client::open(redis_url()).expect("REDIS_URL is a Redis URL");
    let oracle = RefCell::new(oracle);
    let counts = RefCell::new(Counts::default());
    let config = Config {
        failure_persistence: None,
        ..Config::default()
    };
    let cases = config.cases;
    let started = std::time::Instant::now();
    // One connection for every key this test deletes itself. With one per
    // deletion, 20,000 cases opened tens of thousands, and a closed connection
    // keeps its local port for a minute: a fast machine can run out of ports.
    let conn = runtime
        .block_on(redis.get_multiplexed_async_connection())
        .expect("Redis is required for the page cache differential test (REDIS_URL)");
    runtime.block_on(sweep(&mut conn.clone()));
    let result = TestRunner::new(config).run(&run_strategy(), |(s_maxage, steps)| {
        let keys = case_keys(&steps);
        let made: BTreeSet<String> = keys.iter().flatten().cloned().collect();
        // A clone is another handle on the same connection.
        let mut conn = conn.clone();
        runtime.block_on(reset(&mut conn, &made));
        let outcome = runtime.block_on(run_case(
            &redis,
            &mut conn,
            s_maxage,
            &steps,
            &keys,
            &mut counts.borrow_mut(),
        ));
        runtime.block_on(reset(&mut conn, &made));
        let (events, rust) = outcome
            .map_err(|e| TestCaseError::fail(format!("{e}\n  steps: {steps:?}")))?;
        let input = json!({
            "config": {"max_age": SETTINGS_MAX_AGE, "s_maxage": s_maxage},
            "events": events,
        });
        let lean = normalize(&oracle.borrow_mut().ask(&input)).map_err(TestCaseError::fail)?;
        if lean == rust {
            Ok(())
        } else {
            let at = lean.iter().zip(&rust).position(|(l, r)| l != r);
            Err(TestCaseError::fail(format!(
                "the Rust page cache and the Lean model disagree at answer {at:?}\n  Rust: {}\n  Lean: {}\n  steps: {steps:?}",
                json!(rust),
                json!(lean)
            )))
        }
    });
    let counts = counts.into_inner();
    eprintln!(
        "{cases} runs in {:.1?}: {} lookups, {} hits, {} stores, {} refused by the store",
        started.elapsed(),
        counts.lookups,
        counts.hits,
        counts.stored,
        counts.refused
    );
    if let Err(e) = result {
        panic!("{e}");
    }
    // A generator that never hit, stored or refused would check nothing; a
    // thousand runs make each of them all but certain.
    if cases >= 1000 {
        assert!(
            counts.hits > 0 && counts.stored > 0 && counts.refused > 0,
            "the generator must reach hits, stores and refused stores"
        );
    }
}
