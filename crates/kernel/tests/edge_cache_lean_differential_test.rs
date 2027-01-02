#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Rust edge cache headers against their Lean model (B400h).
//!
//! `verification/Trovato/EdgeCache.lean` models the header decision of the
//! edge cache middleware: the plugin `Cache-Control` merge, `decide`, and the
//! `Vary` merge. `verification/Trovato/EdgeCacheTheorems.lean` proves what it
//! guarantees. Those proofs carry over to the Rust only as far as the two give
//! the same headers, and this test checks that: it starts the model's oracle,
//! `trovato_spec --edge-cache`, streams generated requests and responses to it
//! one JSON line at a time, and compares each answer with what
//! [`cache_layer_headers`] leaves on the response.
//!
//! The generator builds the request (method, `Cookie` lines with the session
//! cookie sometimes in a second line, `Authorization`) and the response
//! (status, content type, `Set-Cookie`, language, a kernel handler's or a
//! plugin's `Cache-Control`, `Vary`) as raw headers. A plugin's headers go
//! through [`apply_plugin_headers`] as the map a plugin returns, names in
//! mixed case, values valid, contradicting, malformed or unknown. The model is
//! given the facts the generator knows it built (whether a session cookie is
//! present, whether the content type is HTML), so the Rust's own reading of
//! the raw headers is checked too.
//!
//! Skipped (each test returns at once, passing) unless `TROVATO_SPEC_BIN`
//! names the oracle. CI's Lean job always sets it:
//!
//! ```sh
//! cd verification && lake build
//! TROVATO_SPEC_BIN=$PWD/.lake/build/bin/trovato_spec PROPTEST_CASES=20000 \
//!   cargo test -p trovato-kernel --test edge_cache_lean_differential_test -- --nocapture
//! ```

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use axum::http::{HeaderMap, HeaderValue, Method, header};
use axum::response::IntoResponse;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use serde_json::json;
use trovato_kernel::middleware::edge_cache::{
    CacheControl, CacheControlIfSetsCookie, LayerSettings, cache_layer_headers,
    merge_plugin_cache_control, parse_directives, render_cache_control,
};
use trovato_kernel::middleware::page_cache::{PageCacheHit, mark_response};
use trovato_kernel::middleware::{LanguageSource, PluginBody, ResolvedLanguageSource};
use trovato_kernel::routes::plugin_api::apply_plugin_headers;
use trovato_kernel::session::SESSION_COOKIE_NAME;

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
            .arg("--edge-cache")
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

    /// The model's answer to one input.
    fn ask(&mut self, input: &serde_json::Value) -> serde_json::Value {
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

// ---------------------------------------------------------------------------
// The generator
// ---------------------------------------------------------------------------

const METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"];

/// Content types, and whether each is HTML.
const CONTENT_TYPES: [(Option<&str>, bool); 6] = [
    (Some("text/html; charset=utf-8"), true),
    (Some("TEXT/HTML"), true),
    (Some("text/html-example"), false),
    (Some("application/json"), false),
    (Some("text/plain"), false),
    (None, false),
];

const STATUSES: [u16; 5] = [200, 200, 404, 301, 500];

/// The `CacheControlIfSetsCookie` values a kernel handler may carry.
const IF_SETS_COOKIE: [&str; 2] = ["private, no-store", "public, max-age=60"];

/// Settings: `EDGE_CACHE_MAX_AGE` and `EDGE_CACHE_S_MAXAGE`.
const SETTINGS: [u64; 4] = [0, 1, 600, u64::MAX];

/// Whole lines whose directives contradict, for the merge to tighten.
const CONTRADICTING: [&str; 6] = [
    "public, private",
    "public, no-store",
    "s-maxage=60, no-store",
    "private, public, max-age=5",
    "no-store, private, public, s-maxage=1, max-age=9",
    "PUBLIC,PRIVATE,s-maxage=600",
];

/// How many of `MEMBERS`, from the first, are on the allowlist.
const VALID_MEMBERS: usize = 20;

/// `Cache-Control` members: valid, then malformed, unknown, out of range and
/// quoted values holding commas.
const MEMBERS: [&str; 44] = [
    "public",
    "private",
    "no-store",
    "no-cache",
    "max-age=0",
    "max-age=60",
    "max-age=600",
    "max-age=060",
    "s-maxage=30",
    "s-maxage=600",
    "must-revalidate",
    "proxy-revalidate",
    "no-transform",
    "immutable",
    "stale-while-revalidate=30",
    "stale-if-error=86400",
    "max-age=18446744073709551615",
    "private=\"set-cookie\"",
    "no-cache=\"x\"",
    "private=\"Content-Disposition, Set-Cookie\"",
    "max-age=18446744073709551616",
    "s-maxage=99999999999999999999",
    "max-age",
    "max-age=",
    "max-age=6x0",
    "s-maxage=6x0",
    "max-age = 60",
    "max-age=\"60\"",
    "s-maxage=-1",
    "max-age=+5",
    "public=1",
    "x=\"a, public, s-maxage=600, b\"",
    "x=\"esc\\\", public\"",
    "\"unterminated, public",
    "foo",
    "foo=bar",
    "privat",
    "pub lic",
    "no_store",
    "\u{e9}",
    "max-age=\u{661}",
    "",
    "stale-while-revalidate",
    "immutable=0",
];

/// `Vary` members, some not ASCII.
const VARY_MEMBERS: [&str; 10] = [
    "Accept-Language",
    "Accept",
    "Origin",
    "Cookie",
    "cookie",
    "COOKIE",
    "accept",
    "X-\u{e9}t\u{e9}",
    "\u{a0}Accept",
    "",
];

/// A member in a random ASCII case, with space or tab around it.
fn member_strategy(pool: &'static [&'static str]) -> impl Strategy<Value = String> {
    // The first VALID_MEMBERS of `MEMBERS` are on the allowlist; drawn three
    // times as often, so contradicting pairs are common.
    let member = if pool.len() == MEMBERS.len() {
        prop_oneof![
            3 => prop::sample::select(&pool[..VALID_MEMBERS]),
            1 => prop::sample::select(&pool[VALID_MEMBERS..]),
        ]
        .boxed()
    } else {
        prop::sample::select(pool).boxed()
    };
    (
        member,
        any::<u32>(),
        prop::sample::select(&["", "", " ", "\t", "  ", " \t"][..]),
        prop::sample::select(&["", "", " ", "\t"][..]),
    )
        .prop_map(|(member, case_bits, before, after)| {
            let cased: String = member
                .chars()
                .enumerate()
                .map(|(i, c)| {
                    if case_bits & (1 << (i % 32)) != 0 {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    }
                })
                .collect();
            format!("{before}{cased}{after}")
        })
}

/// One header line: members joined with commas.
fn line_strategy(pool: &'static [&'static str]) -> impl Strategy<Value = String> {
    prop::collection::vec(member_strategy(pool), 0..5).prop_map(|members| members.join(","))
}

/// A `Cookie` pair, and whether it names the session cookie.
fn cookie_pair() -> impl Strategy<Value = (String, bool)> {
    let s = SESSION_COOKIE_NAME;
    prop::sample::select(vec![
        (format!("{s}=abc"), true),
        (format!(" {s} =abc"), true),
        (format!("{s}="), true),
        (format!("{}=abc", s.to_ascii_uppercase()), false),
        (format!("x{s}=abc"), false),
        (format!("{s}x=abc"), false),
        (s.to_string(), false),
        ("theme=dark".to_string(), false),
        ("other=1".to_string(), false),
        ("a=1".to_string(), false),
        ("b=2".to_string(), false),
        ("lang=it".to_string(), false),
        ("consent=yes".to_string(), false),
        ("c".to_string(), false),
    ])
}

/// What one generated case holds.
#[derive(Debug, Clone)]
struct Case {
    method: &'static str,
    /// Each `Cookie` line's pairs.
    cookie_lines: Vec<Vec<(String, bool)>>,
    authorization: bool,
    status: u16,
    content_type: (Option<&'static str>, bool),
    sets_cookie: bool,
    /// The `ResolvedLanguageSource` extension, if any.
    language: Option<LanguageSource>,
    single_language_site: bool,
    page_cache_hit: bool,
    max_age: u64,
    s_maxage: u64,
    plugin_body: bool,
    /// The plugin's header map entries (name casing index, value), or the
    /// kernel handler's `Cache-Control` lines.
    cache_control: Vec<(usize, String)>,
    if_sets_cookie: Option<&'static str>,
    vary: Vec<String>,
    /// The page holds a live page builder block (B651).
    live: bool,
}

const CACHE_CONTROL_NAMES: [&str; 3] = ["Cache-Control", "cache-control", "CACHE-CONTROL"];

fn case() -> impl Strategy<Value = Case> {
    let request = (
        // Weighted toward the anonymous GET, where a plugin's header is
        // merged rather than replaced.
        prop_oneof![
            4 => Just("GET"),
            1 => Just("HEAD"),
            2 => prop::sample::select(&METHODS[2..]),
        ],
        prop::collection::vec(prop::collection::vec(cookie_pair(), 0..3), 0..3),
        prop::bool::weighted(0.2),
    );
    let response = (
        prop::sample::select(&STATUSES[..]),
        prop::sample::select(&CONTENT_TYPES[..]),
        prop::bool::weighted(0.2),
        (
            prop::sample::select(vec![
                Some(LanguageSource::UrlPrefix),
                Some(LanguageSource::Default),
                Some(LanguageSource::Session),
                Some(LanguageSource::Header),
                None,
            ]),
            any::<bool>(),
            prop::bool::weighted(0.1),
        ),
        prop::sample::select(&SETTINGS[..]),
        prop::sample::select(&SETTINGS[..]),
    );
    let headers = (
        any::<bool>(),
        prop::collection::vec(
            (
                0..3usize,
                prop_oneof![
                    3 => line_strategy(&MEMBERS).boxed(),
                    1 => prop::sample::select(&CONTRADICTING[..])
                        .prop_map(str::to_string)
                        .boxed(),
                ],
            ),
            0..4,
        ),
        prop::option::weighted(0.2, prop::sample::select(&IF_SETS_COOKIE[..])),
        prop::collection::vec(line_strategy(&VARY_MEMBERS), 0..3),
        prop::bool::weighted(0.1),
    );
    (request, response, headers).prop_map(
        |(
            (method, cookie_lines, authorization),
            (status, content_type, sets_cookie, language, max_age, s_maxage),
            (plugin_body, cache_control, if_sets_cookie, vary, live),
        )| Case {
            method,
            cookie_lines,
            authorization,
            status,
            content_type,
            sets_cookie,
            language: language.0,
            single_language_site: language.1,
            page_cache_hit: language.2,
            max_age,
            s_maxage,
            plugin_body,
            cache_control,
            if_sets_cookie,
            vary,
            live,
        },
    )
}

/// The response's `Cache-Control` lines as the cache layer will see them,
/// which the model reads: a kernel handler's as set, a plugin's as
/// `apply_plugin_headers` documents it (one map entry a name, so the last
/// value given a name wins; values holding a control character dropped;
/// sorted by name then value).
fn expected_lines(case: &Case) -> Vec<String> {
    let valid = |v: &str| HeaderValue::from_str(v).is_ok();
    if !case.plugin_body {
        return case
            .cache_control
            .iter()
            .filter(|(_, v)| valid(v))
            .map(|(_, v)| v.clone())
            .collect();
    }
    let map = plugin_map(case);
    let mut entries: Vec<(&String, &String)> = map
        .iter()
        .filter(|(_, v)| valid(v) && !v.chars().any(char::is_control))
        .collect();
    entries.sort();
    entries.into_iter().map(|(_, v)| v.clone()).collect()
}

/// The plugin's header map.
fn plugin_map(case: &Case) -> HashMap<String, String> {
    case.cache_control
        .iter()
        .map(|(name, value)| (CACHE_CONTROL_NAMES[*name].to_string(), value.clone()))
        .collect()
}

/// Whether the language is the same for every visitor of the URL, from what
/// the generator chose: a page cache hit, a URL prefix, or the default
/// language on a single language site.
fn language_publicly_cacheable(case: &Case) -> bool {
    case.page_cache_hit
        || case.language == Some(LanguageSource::UrlPrefix)
        || (case.language == Some(LanguageSource::Default) && case.single_language_site)
}

/// What the generator knows about the request, as the model reads it.
fn model_input(case: &Case) -> serde_json::Value {
    let has_session_cookie = case
        .cookie_lines
        .iter()
        .flatten()
        .any(|(_, session)| *session);
    json!({
        "max_age": case.max_age,
        "s_maxage": case.s_maxage,
        "method_is_get_or_head": matches!(case.method, "GET" | "HEAD"),
        "has_session_cookie": has_session_cookie,
        "has_authorization": case.authorization,
        "status_is_200": case.status == 200,
        "is_html": case.content_type.1,
        "sets_cookie": case.sets_cookie,
        "language_publicly_cacheable": language_publicly_cacheable(case),
        "plugin_body": case.plugin_body,
        "cache_control": expected_lines(case),
        "cache_control_if_sets_cookie": case.if_sets_cookie,
        "vary": case.vary,
        "live": case.live,
    })
}

/// What the Rust leaves on the response, in the model's shape.
fn rust_output(case: &Case) -> serde_json::Value {
    let method = Method::from_bytes(case.method.as_bytes()).unwrap();
    let mut request = HeaderMap::new();
    for line in &case.cookie_lines {
        let joined = line
            .iter()
            .map(|(pair, _)| pair.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        request.append(header::COOKIE, HeaderValue::from_str(&joined).unwrap());
    }
    if case.authorization {
        request.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer t"));
    }

    let mut response = (
        axum::http::StatusCode::from_u16(case.status).unwrap(),
        "body",
    )
        .into_response();
    response.headers_mut().remove(header::CONTENT_TYPE);
    if case.plugin_body {
        response.extensions_mut().insert(PluginBody);
        apply_plugin_headers("p", &plugin_map(case), false, &mut response);
    } else {
        for (_, line) in &case.cache_control {
            if let Ok(value) = HeaderValue::from_str(line) {
                response.headers_mut().append(header::CACHE_CONTROL, value);
            }
        }
    }
    let headers = response.headers_mut();
    if let Some(ct) = case.content_type.0 {
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    }
    if case.sets_cookie {
        headers.insert(header::SET_COOKIE, HeaderValue::from_static("a=1"));
    }
    for line in &case.vary {
        headers.append(header::VARY, HeaderValue::from_str(line).unwrap());
    }
    let extensions = response.extensions_mut();
    if let Some(value) = case.if_sets_cookie {
        extensions.insert(CacheControlIfSetsCookie(value));
    }
    if let Some(source) = case.language {
        extensions.insert(ResolvedLanguageSource(source));
    }
    if case.page_cache_hit {
        extensions.insert(PageCacheHit);
    }
    mark_response(&mut response, false, false, case.live);

    cache_layer_headers(
        &method,
        &request,
        &LayerSettings {
            max_age: case.max_age,
            s_maxage: case.s_maxage,
            single_language_site: case.single_language_site,
        },
        &mut response,
    );
    let headers = response.headers();
    let values = |name| {
        headers
            .get_all(name)
            .iter()
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
            .collect::<Vec<_>>()
    };
    json!({
        "cache_control": values(header::CACHE_CONTROL),
        "vary": values(header::VARY),
    })
}

/// How often the generator reached each kind of case.
#[derive(Default)]
struct Counts {
    cases: u64,
    plugin_private: u64,
    plugin_tightened: u64,
    plugin_kept: u64,
    plugin_dropped_all: u64,
    kernel_public: u64,
    private_no_store: u64,
    kernel_handler: u64,
}

impl Counts {
    fn add(&mut self, case: &Case, input: &serde_json::Value, out: &serde_json::Value) {
        self.cases += 1;
        let lines = input["cache_control"].as_array().unwrap();
        let out_cc: Vec<&str> = out["cache_control"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let private_out = out_cc == ["private, no-store"];
        if case.plugin_body && !lines.is_empty() {
            let joined: Vec<&str> = lines.iter().map(|v| v.as_str().unwrap()).collect();
            if private_out {
                self.plugin_private += 1;
            } else if merge_plugin_cache_control(joined.iter().copied()).is_empty() {
                self.plugin_dropped_all += 1;
            } else if out_cc
                == [render_cache_control(
                    &parse_directives(joined)
                        .into_iter()
                        .fold(CacheControl::default(), CacheControl::with),
                )]
            {
                self.plugin_kept += 1;
            } else {
                self.plugin_tightened += 1;
            }
        } else if !case.plugin_body && !lines.is_empty() {
            self.kernel_handler += 1;
        } else if private_out {
            self.private_no_store += 1;
        } else if !out_cc.is_empty() {
            self.kernel_public += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

#[test]
fn the_rust_cache_layer_and_the_lean_model_agree_on_generated_cases() {
    let Some(oracle) = Oracle::start() else {
        return;
    };
    let oracle = RefCell::new(oracle);
    let counts = RefCell::new(Counts::default());
    // PROPTEST_CASES sets the number of cases (256 when unset).
    let config = Config {
        failure_persistence: None,
        ..Config::default()
    };
    let cases = config.cases;
    let started = std::time::Instant::now();
    let result = TestRunner::new(config).run(&case(), |case| {
        let input = model_input(&case);
        let lean = oracle.borrow_mut().ask(&input);
        let rust = rust_output(&case);
        counts.borrow_mut().add(&case, &input, &rust);
        if lean == rust {
            Ok(())
        } else {
            Err(TestCaseError::fail(format!(
                "the Rust cache layer and the Lean model disagree\n  Rust: {rust}\n  Lean: {lean}\n  input: {input}\n  case: {case:?}"
            )))
        }
    });
    if let Err(e) = result {
        panic!("{e}");
    }

    let counts = counts.into_inner();
    let pct = |n: u64| 100.0 * n as f64 / counts.cases as f64;
    println!(
        "{} generated cases ({cases} asked for) in {:?}, each answered alike by Rust and Lean",
        counts.cases,
        started.elapsed()
    );
    let rows = [
        (
            "a plugin header made private, no-store",
            counts.plugin_private,
            5.0,
        ),
        ("a plugin header tightened", counts.plugin_tightened, 1.5),
        ("a plugin header kept (normalized)", counts.plugin_kept, 0.5),
        (
            "a plugin header with nothing that parses",
            counts.plugin_dropped_all,
            0.5,
        ),
        ("a kernel handler's header", counts.kernel_handler, 10.0),
        (
            "the kernel's private, no-store",
            counts.private_no_store,
            7.0,
        ),
        ("the kernel's public header", counts.kernel_public, 0.3),
    ];
    for (what, n, _) in rows {
        println!("  {what:<42} {n:>9}  {:>5.1}%", pct(n));
    }
    // Each floor is about a third of what the generator gives: below it in
    // ten thousand cases is not chance but a generator that stopped making it.
    for (what, n, floor) in rows {
        assert!(
            counts.cases < 10_000 || pct(n) >= floor,
            "the generator should give {what} in {floor}% of cases, not {:.1}%",
            pct(n)
        );
    }
}

/// The counterexamples to B489's merge (B400h round 1), by hand.
#[test]
fn the_lean_model_and_the_rust_agree_on_the_b489_counterexamples() {
    let Some(mut oracle) = Oracle::start() else {
        return;
    };
    let base = Case {
        method: "GET",
        cookie_lines: Vec::new(),
        authorization: false,
        status: 200,
        content_type: (Some("text/html"), true),
        sets_cookie: false,
        language: Some(LanguageSource::UrlPrefix),
        single_language_site: false,
        page_cache_hit: false,
        max_age: 0,
        s_maxage: 600,
        plugin_body: true,
        cache_control: Vec::new(),
        if_sets_cookie: None,
        vary: Vec::new(),
        live: false,
    };
    for (method, line, expected) in [
        ("POST", "public, s-maxage=600", "private, no-store"),
        ("GET", "public, private", "private"),
        ("GET", "public, no-store, s-maxage=600", "no-store"),
        ("GET", "public, s-maxage=6x0, foo=bar", "public"),
    ] {
        let case = Case {
            method,
            cache_control: vec![(0, line.to_string())],
            ..base.clone()
        };
        let lean = oracle.ask(&model_input(&case));
        let rust = rust_output(&case);
        assert_eq!(lean, rust, "{method} {line}");
        assert_eq!(lean["cache_control"], json!([expected]), "{method} {line}");
    }
    // A session cookie in a second `Cookie` line with a plugin's public header.
    let case = Case {
        cookie_lines: vec![
            vec![("theme=dark".to_string(), false)],
            vec![(format!("{SESSION_COOKIE_NAME}=abc"), true)],
        ],
        cache_control: vec![(0, "public, s-maxage=600".to_string())],
        ..base
    };
    let lean = oracle.ask(&model_input(&case));
    assert_eq!(lean, rust_output(&case));
    assert_eq!(lean["cache_control"], json!(["private, no-store"]));
}
