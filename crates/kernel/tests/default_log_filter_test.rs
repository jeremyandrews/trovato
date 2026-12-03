#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The log a kernel writes with no `RUST_LOG` (B428).
//!
//! The server's own subscriber (`telemetry::subscriber`, as `main` builds it)
//! writes its `fmt` log into memory here, under either the default filter
//! (`telemetry::DEFAULT_LOG_FILTER`, what `main` uses when `RUST_LOG` is not
//! set) or the filter an operator sets in `RUST_LOG`, and requests go through
//! the kernel's router (`TraceLayer` and all). Each test scopes its
//! subscriber to its own futures (`with_subscriber`), so the three can run at
//! once.
//!
//! - Under the default, a request writes no line at DEBUG or below (the
//!   `tower_http` request lines were two per request), while the INFO lines a
//!   kernel writes as it starts are still written.
//! - Under `RUST_LOG=info,tower_http=debug`, the request lines are written as
//!   before: `RUST_LOG` still wins.
//! - The request profile counts the same statements under the default as
//!   under the old default, `info,tower_http=debug,sqlx=warn`.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::Request;
use common::{TestApp, run_test, scoped_subscribers_see_every_callsite, shared_app};
use tracing::instrument::WithSubscriber as _;
use tracing_subscriber::EnvFilter;
use trovato_kernel::system_log::SystemLogLayer;
use trovato_kernel::telemetry::{DEFAULT_LOG_FILTER, RequestProfileSnapshot, subscriber};

/// The default before B428, which logged every request at DEBUG.
const OLD_DEFAULT: &str = "info,tower_http=debug,sqlx=warn";

/// What the `fmt` layer wrote, as text.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    /// Everything written so far, one entry per line, colour codes removed.
    fn lines(&self) -> Vec<String> {
        let raw = String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned();
        strip_ansi(&raw).lines().map(str::to_string).collect()
    }
    /// Forget what was written so far.
    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `text` without its terminal colour sequences (`ESC [ ... letter`).
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The level a `fmt` line was written at: its second word, after the
/// timestamp.
fn level(line: &str) -> Option<&str> {
    line.split_whitespace().nth(1)
}

/// Whether `line` was written at DEBUG or TRACE.
fn below_info(line: &str) -> bool {
    matches!(level(line), Some("DEBUG" | "TRACE"))
}

/// Whether `line` is an event of a `tower_http` target (`fmt` writes the
/// target, then a colon).
fn from_tower_http(line: &str) -> bool {
    line.contains(" tower_http::")
}

/// The production subscriber under `filter`, writing into a capture.
fn server_subscriber(filter: &str) -> (tracing::Dispatch, Captured) {
    scoped_subscribers_see_every_callsite();
    let captured = Captured::default();
    let writer = captured.clone();
    let (log, _log_rows) = SystemLogLayer::new();
    let dispatch = subscriber(move || writer.clone(), EnvFilter::new(filter), log, None);
    (dispatch, captured)
}

/// Send a GET for `path` through `app`'s router under `dispatch`, and return
/// the status and the request's profile.
async fn get(
    app: &TestApp,
    dispatch: &tracing::Dispatch,
    path: &str,
) -> (u16, RequestProfileSnapshot) {
    let response = app
        .request(Request::get(path).body(Body::empty()).unwrap())
        .with_subscriber(dispatch.clone())
        .await;
    let status = response.status().as_u16();
    let snapshot = response
        .extensions()
        .get::<RequestProfileSnapshot>()
        .cloned()
        .expect("the timing layer leaves a profile in every response");
    (status, snapshot)
}

#[test]
fn the_default_filter_logs_no_request_at_debug_and_keeps_startup_info() {
    run_test(async {
        let (dispatch, captured) = server_subscriber(DEFAULT_LOG_FILTER);

        // A kernel starting: the app is built, plugins and themes loaded,
        // under the default filter.
        let app = TestApp::new().with_subscriber(dispatch.clone()).await;
        let startup = captured.lines();
        for message in ["loaded enabled plugins", "discovered themes"] {
            assert!(
                startup
                    .iter()
                    .any(|l| level(l) == Some("INFO") && l.contains(message)),
                "no INFO line {message:?} at startup under the default filter:\n{}",
                startup.join("\n")
            );
        }

        captured.clear();
        for path in ["/", "/health"] {
            get(&app, &dispatch, path).await;
        }
        let lines = captured.lines();
        let tower_http_debug: Vec<&String> = lines
            .iter()
            .filter(|l| below_info(l) && from_tower_http(l))
            .collect();
        assert!(
            tower_http_debug.is_empty(),
            "requests under the default filter logged tower_http at DEBUG:\n{}",
            tower_http_debug
                .iter()
                .map(|l| l.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
        let debug: Vec<&String> = lines.iter().filter(|l| below_info(l)).collect();
        assert!(
            debug.is_empty(),
            "requests under the default filter logged at DEBUG or below:\n{}",
            debug
                .iter()
                .map(|l| l.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
    });
}

#[test]
fn rust_log_with_tower_http_debug_still_logs_each_request() {
    run_test(async {
        let app = shared_app().await;
        let (dispatch, captured) = server_subscriber("info,tower_http=debug");
        get(app, &dispatch, "/").await;
        let lines = captured.lines();
        for message in ["started processing request", "finished processing request"] {
            assert!(
                lines.iter().any(|l| level(l) == Some("DEBUG")
                    && from_tower_http(l)
                    && l.contains(message)),
                "no tower_http DEBUG line {message:?} under RUST_LOG=info,tower_http=debug:\n{}",
                lines.join("\n")
            );
        }
        // The request span is printed on those lines, with its route.
        assert!(
            lines
                .iter()
                .any(|l| l.contains("request{method=GET") && l.contains("route=\"/\"")),
            "the request span is not on the request lines:\n{}",
            lines.join("\n")
        );
    });
}

#[test]
fn the_request_profile_counts_the_same_statements_under_the_default_filter() {
    run_test(async {
        let app = shared_app().await;
        let (default, _) = server_subscriber(DEFAULT_LOG_FILTER);
        let (old, _) = server_subscriber(OLD_DEFAULT);

        // `/health` from loopback runs its Postgres check every time, and its
        // cached dependency check once its one second is up: wait that out
        // before each request, so each one runs the same statements.
        let health = |dispatch: tracing::Dispatch| async move {
            tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
            let (status, profile) = get(app, &dispatch, "/health").await;
            assert_eq!(status, 200, "/health is not healthy");
            profile
        };
        // Warm the in-process caches the middleware reads.
        health(default.clone()).await;

        let under_default = health(default.clone()).await;
        let under_old = health(old.clone()).await;
        let again_default = health(default).await;
        assert!(
            under_old.queries > 0,
            "the old default counted no statement: {under_old:?}"
        );
        assert_eq!(
            under_default.queries, under_old.queries,
            "default {under_default:?}\nold default {under_old:?}"
        );
        assert_eq!(
            again_default.queries, under_old.queries,
            "default {again_default:?}\nold default {under_old:?}"
        );
    });
}
