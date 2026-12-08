// A command-line tool run by hand: a failure (no server, an unreadable
// baseline) is reported by `expect` and ends the run, which is all it can do.
#![allow(clippy::expect_used)]
//! Timing benchmark: median and p99 latency of a few pages, several runs.
//!
//! Each run makes `--warmup` untimed requests to a page, then `--requests`
//! timed ones from `--concurrency` workers, and computes the median and the
//! 99th percentile of the timed ones. The pages are measured one after the
//! other, never together, so one page's work does not slow another's. The
//! report is the median over the runs of each figure, with every run's
//! numbers beside it, as JSON (`--out`) and as a table on stdout.
//!
//! With `--baseline <file>` the table also shows the change against a report
//! saved earlier (for example `benchmarks/baseline.json`).
//!
//! ```sh
//! cargo run --release -p trovato-loadtest --bin bench -- \
//!   --base-url http://127.0.0.1:3000 \
//!   --page item=/item/<id> --page front=/ --page feed=/blog/feed.xml \
//!   --runs 3 --out /tmp/bench.json
//! ```
//!
//! ## Cold mode
//!
//! `--cold` measures the first request after every cache is emptied, instead
//! of steady state: no warmup, one request at a time (concurrency forced to
//! 1, so a clear is never raced by another timed request), and `--requests`
//! defaults to 200 rather than 2000, since each one now costs a clear and a
//! settle wait too.
//!
//! ```sh
//! cargo run --release -p trovato-loadtest --bin bench -- \
//!   --base-url http://127.0.0.1:3000 --page item=/item/<id> --cold
//! ```
//!
//! ## Signed-in pages
//!
//! `--login NAME:PASSWORD` signs in once, through the real login form, before
//! measuring, and sends the session's cookie with every request after
//! (`--cold` keeps the session across clears: sessions are never cleared).
//!
//! ```sh
//! cargo run --release -p trovato-loadtest --bin bench -- \
//!   --base-url http://127.0.0.1:3000 --page admin=/admin/content \
//!   --login gen_admin:bench-password-1
//! ```
//!
//! Timings depend on the machine, so this is run by hand or on a schedule,
//! never on a pull request. `scripts/bench.sh` wraps it.

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use clap::Parser;
use reqwest::cookie::{CookieStore, Jar};
use serde::{Deserialize, Serialize};
use trovato_loadtest::{field, form_block, is_signed_in_page, resp, scrape_form_fields, set_field};

/// The settle wait after a cache clear: four polls of
/// `crates/kernel/src/cache/generation.rs`'s `POLL_INTERVAL` (250 ms), the
/// same `SETTLE` the kernel's own `cache::clear_everywhere` already waits
/// before `trovato cache clear` returns. Waited again here so a
/// `--clear-command` that does not itself wait cannot race the next timed
/// request; re-verified against the kernel source while writing this tool.
const SETTLE: Duration = Duration::from_millis(1000);

/// Requests per page per run with `--cold`: lower than the steady-state
/// default because each one now costs a clear and a settle wait too.
const COLD_REQUESTS: usize = 200;

/// Requests per page per run without `--cold`.
const WARM_REQUESTS: usize = 2000;

#[derive(Parser, Debug)]
#[command(about = "Median and p99 latency of a few pages over several runs")]
struct Args {
    /// Base URL of a running Trovato server.
    #[arg(long, default_value = "http://127.0.0.1:3000")]
    base_url: String,

    /// A page to measure, `name=path`. Repeat for more pages.
    #[arg(long = "page", required = true)]
    pages: Vec<String>,

    /// Timed requests per page per run. Defaults to 2000, or 200 with
    /// `--cold`.
    #[arg(long)]
    requests: Option<usize>,

    /// Untimed requests per page before each run's timed ones. Unused with
    /// `--cold`, which has no warmup.
    #[arg(long, default_value_t = 200)]
    warmup: usize,

    /// Requests in flight at once. Forced to 1 with `--cold`.
    #[arg(long, default_value_t = 8)]
    concurrency: usize,

    /// Runs; the report is the median over them.
    #[arg(long, default_value_t = 3)]
    runs: usize,

    /// A label for the report (a branch, a commit, "tracing on").
    #[arg(long, default_value = "")]
    label: String,

    /// Write the report here as JSON. Repeat to write more than one copy
    /// (for example a run's own file and `benchmarks/baseline.json`).
    #[arg(long = "out")]
    out: Vec<std::path::PathBuf>,

    /// Compare with a report written earlier.
    #[arg(long)]
    baseline: Option<std::path::PathBuf>,

    /// Measure a cold request: every timed request is preceded by a full
    /// cache clear and a settle wait, one request at a time, no warmup.
    #[arg(long)]
    cold: bool,

    /// The command `--cold` runs before every timed request, with this
    /// process's own environment (so `DATABASE_URL`/`REDIS_URL` reach it the
    /// way they reach the server it clears). Split on whitespace.
    #[arg(long, default_value = "target/release/trovato cache clear")]
    clear_command: String,

    /// The Redis `--cold` also empties directly, queued background jobs
    /// included: point this only at a generated benchmark site's Redis,
    /// never a live site's. Defaults to `REDIS_URL`, then the kernel's own
    /// default.
    #[arg(long)]
    redis_url: Option<String>,

    /// Sign in once, through the real login form, before measuring, and send
    /// the session's cookie with every request after.
    #[arg(long, value_name = "NAME:PASSWORD")]
    login: Option<String>,
}

/// One page's figures for one run, in milliseconds.
#[derive(Debug, Serialize, Deserialize)]
struct Run {
    median_ms: f64,
    p99_ms: f64,
    errors: usize,
}

/// One page over all runs.
#[derive(Debug, Serialize, Deserialize)]
struct Page {
    path: String,
    median_ms: f64,
    p99_ms: f64,
    runs: Vec<Run>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Report {
    label: String,
    requests: usize,
    concurrency: usize,
    /// Whether every timed request was a cold one. Defaults to `false` when
    /// reading a report written before cold mode existed (the checked in
    /// `benchmarks/baseline.json` is one), which were all warm.
    #[serde(default)]
    cold: bool,
    /// Whether every request carried a signed in session (`--login`).
    /// Defaults to `false` for the same reports, which were all anonymous.
    #[serde(default)]
    signed_in: bool,
    pages: BTreeMap<String, Page>,
}

/// The `q` quantile (0..=1) of sorted `values`, nearest rank.
fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let rank = (q * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn median(values: &[f64]) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n == 0 {
        f64::NAN
    } else if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// Sign in through the real login form (GET it, read its fields, the
/// `_form_build_id` and the single use `_token` among them, POST them back
/// with username and password, follow the redirect) and
/// confirm the response is a signed in page carrying a session cookie.
/// `client` follows redirects and shares its cookie jar `jar` with the
/// client that measures, so every timed request after carries the session.
/// Fails loudly (`expect`/`assert`) rather than silently measuring as an
/// anonymous visitor.
async fn login(client: &reqwest::Client, jar: &Jar, base_url: &str, login: &str) {
    let (name, password) = login
        .split_once(':')
        .unwrap_or_else(|| panic!("--login wants NAME:PASSWORD, got {login:?}"));
    let form_url = format!("{}/user/login", base_url.trim_end_matches('/'));
    let form_html = client
        .get(&form_url)
        .send()
        .await
        .expect("GET the login form")
        .text()
        .await
        .expect("read the login form");
    let mut fields = scrape_form_fields(
        form_block(&form_html, "/user/login").expect("no form posts to /user/login"),
    );
    assert!(
        field(&fields, "_form_build_id").is_some() && field(&fields, "_token").is_some(),
        "the login form carries no _form_build_id or _token"
    );
    set_field(&mut fields, "username", name.to_string());
    set_field(&mut fields, "password", password.to_string());

    let response = client
        .post(&form_url)
        .form(&fields)
        .send()
        .await
        .expect("POST the login form");
    let status = response.status();
    let body = response.text().await.expect("read the signed in page");
    assert!(
        status.is_success() && is_signed_in_page(&body),
        "signing in as {name:?} did not reach a signed in page (status {status}); \
         the response did not carry the signed in navigation's logout form:\n{body}"
    );

    let url = reqwest::Url::parse(base_url).expect("--base-url is not a URL");
    let cookie_header = jar
        .cookies(&url)
        .expect("no cookie was set by signing in")
        .to_str()
        .expect("the session cookie is not valid text")
        .to_string();
    assert!(
        cookie_header
            .split(';')
            .any(|kv| kv.trim().starts_with("id=")),
        "no `id` session cookie after signing in (got {cookie_header:?})"
    );
}

/// Whether `--cold`'s Redis wipe keeps `key`: the cache generation counters
/// (`cache:gen`, which the clear itself just bumped), every user's session
/// index (`user_sessions:<id>`) and every session record. A tower-sessions
/// record is keyed by its bare session id, which is 16 bytes in URL-safe
/// base64 without padding, so 22 characters of `A-Za-z0-9-_` and nothing
/// else; the kernel's own Redis keys all carry a `prefix:`. Keeping every
/// session, not just this tool's own, means a cold run never signs out
/// anyone else using the same Redis.
fn keep_redis_key(key: &str) -> bool {
    key == "cache:gen"
        || key.starts_with("user_sessions:")
        || (key.len() == 22
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

/// Keys deleted per `DEL` command.
const DEL_BATCH: usize = 500;

/// A full cache clear, cold and settled: run `--clear-command`, then empty
/// every Redis key [`keep_redis_key`] does not keep, then wait `SETTLE` so
/// every server has read the new generation counters.
///
/// # Why a direct Redis wipe
///
/// `trovato cache clear` (`crate::cache::clear_everywhere`) bumps each
/// `CacheKind`'s generation counter, which clears every server's in-process
/// caches, and deletes the one Redis-tier value tied to `SiteConfig` (the
/// search settings cache). It does not reach the Redis-tier `CacheLayer`
/// values addressed by their own keys rather than a generation (the stage
/// cache, the AI assistant cache, a plugin tap's request-scoped state), so
/// after `cache clear` alone those can still answer from Redis on a request
/// this tool calls cold. `crates/kernel-test-common/src/perf.rs`'s
/// `make_cold` faces the same gap and closes it the same way: delete every
/// Redis key except `cache:gen`, `user_sessions:*` and the sessions. This
/// function does exactly that, so a `--cold` run here is cold the same way
/// the performance tests' cold visits are.
///
/// This also empties whatever else is in that Redis, queued background jobs
/// and rate limit counters included: fine against a generated benchmark
/// site with nothing queued, but `--cold` should never run against a live
/// site's Redis.
///
/// `redis_url` is both what the clear command is pointed at (as its
/// `REDIS_URL`) and what is wiped, so the generation bump and the wipe can
/// never land in two different Redis databases. `wipe` is false only in
/// this tool's own test of the clear command's invocation and timing,
/// which has no real Redis.
///
/// `own_session` is this run's session id when it is signed in. That exact
/// record must be in the Redis being wiped: if it is not, the Redis is not
/// the server's, and clearing it would make nothing cold.
async fn clear_cold(clear_command: &str, redis_url: &str, wipe: bool, own_session: Option<&str>) {
    let shown = resp::redact(redis_url);
    let mut parts = clear_command.split_whitespace();
    let program = parts
        .next()
        .unwrap_or_else(|| panic!("--clear-command is empty"));
    // Its stdout (one "Cleared: ..." line per clear) would bury the
    // results; its stderr still shows, so a failing clear explains itself.
    let status = Command::new(program)
        .args(parts)
        .env("REDIS_URL", redis_url)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap_or_else(|e| panic!("run `{clear_command}`: {e}"));
    assert!(
        status.success(),
        "`{clear_command}` failed with {status}; a cold request cannot be trusted"
    );

    if wipe {
        let mut redis = resp::Conn::connect(redis_url)
            .unwrap_or_else(|e| panic!("connect to Redis at {shown}: {e}"));
        let (kept, doomed): (Vec<String>, Vec<String>) = redis
            .keys()
            .unwrap_or_else(|e| panic!("list Redis keys at {shown}: {e}"))
            .into_iter()
            .partition(|key| keep_redis_key(key));
        if let Some(session) = own_session {
            assert!(
                holds_session(&kept, session),
                "this run's session is not in the Redis at {shown}: is it the server's Redis? \
                 Set REDIS_URL (or --redis-url) to the one the server uses"
            );
        }
        for batch in doomed.chunks(DEL_BATCH) {
            let mut del = vec!["DEL"];
            del.extend(batch.iter().map(String::as_str));
            redis
                .command(&del)
                .unwrap_or_else(|e| panic!("delete Redis keys at {shown}: {e}"));
        }
    }

    // However the command cleared (and whether or not it waits itself),
    // give every server the same settle `cache::clear_everywhere` already
    // waits inside `trovato cache clear`, so a custom `--clear-command`
    // cannot race the next timed request.
    tokio::time::sleep(SETTLE).await;
}

/// Whether the keys a cold wipe keeps include this run's own session
/// record, keyed by its bare session id.
fn holds_session(kept: &[String], session_id: &str) -> bool {
    kept.iter().any(|key| key == session_id)
}

/// The value of the `id` session cookie `jar` sends to `base_url`, if any.
fn session_id(jar: &Jar, base_url: &reqwest::Url) -> Option<String> {
    let header = jar.cookies(base_url)?;
    header
        .to_str()
        .ok()?
        .split(';')
        .find_map(|kv| kv.trim().strip_prefix("id="))
        .map(str::to_string)
}

/// One timed GET: the latency in milliseconds when the page answered `2xx`
/// and its whole body was read, `None` otherwise. The client follows no
/// redirect, so a signed in page whose session was lost (answered with a
/// redirect to the login form) is an error, never a fast success.
async fn timed_get(client: &reqwest::Client, url: &str) -> Option<f64> {
    let started = Instant::now();
    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    // The body is part of the page.
    response.bytes().await.ok()?;
    Some(started.elapsed().as_secs_f64() * 1000.0)
}

/// `count` requests to `url` from `concurrency` workers, the signed-in
/// session's cookie (if any) sent automatically by `client`'s cookie jar;
/// the latencies of the successful ones, and how many failed.
async fn hammer(
    client: &reqwest::Client,
    url: &str,
    count: usize,
    concurrency: usize,
) -> (Vec<f64>, usize) {
    let next = Arc::new(AtomicUsize::new(0));
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..concurrency.max(1) {
        let (client, url, next) = (client.clone(), url.to_string(), next.clone());
        workers.spawn(async move {
            let (mut times, mut errors) = (Vec::new(), 0usize);
            while next.fetch_add(1, Ordering::Relaxed) < count {
                match timed_get(&client, &url).await {
                    Some(ms) => times.push(ms),
                    None => errors += 1,
                }
            }
            (times, errors)
        });
    }
    let (mut times, mut errors) = (Vec::with_capacity(count), 0);
    while let Some(done) = workers.join_next().await {
        let (t, e) = done.expect("bench worker");
        times.extend(t);
        errors += e;
    }
    times.sort_by(f64::total_cmp);
    (times, errors)
}

/// `count` cold requests to `url`, one at a time: before each, clear and
/// settle, then time only the request itself, never the clear or the wait.
/// `client`'s cookie jar sends the signed in session's cookie (if any),
/// which the clear keeps.
async fn hammer_cold(
    client: &reqwest::Client,
    url: &str,
    count: usize,
    clear_command: &str,
    redis_url: &str,
    wipe: bool,
    session: Option<(&Jar, &reqwest::Url)>,
) -> (Vec<f64>, usize) {
    let (mut times, mut errors) = (Vec::with_capacity(count), 0);
    for _ in 0..count {
        // Read afresh each time, in case the server issued a new id.
        let own_session = session.and_then(|(jar, url)| session_id(jar, url));
        if session.is_some() {
            assert!(
                own_session.is_some(),
                "the signed in session cookie is gone"
            );
        }
        clear_cold(clear_command, redis_url, wipe, own_session.as_deref()).await;
        match timed_get(client, url).await {
            Some(ms) => times.push(ms),
            None => errors += 1,
        }
    }
    times.sort_by(f64::total_cmp);
    (times, errors)
}

fn change(now: f64, before: f64) -> String {
    if before > 0.0 {
        format!("{:+.1}%", (now - before) / before * 100.0)
    } else {
        "-".to_string()
    }
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    // Read before measuring: a bad path should not cost a whole run.
    let baseline: Option<Report> = args.baseline.as_ref().map(|p| {
        let text = std::fs::read_to_string(p).expect("read the baseline");
        serde_json::from_str(&text).expect("parse the baseline")
    });

    let requests = args.requests.unwrap_or(if args.cold {
        COLD_REQUESTS
    } else {
        WARM_REQUESTS
    });
    let concurrency = if args.cold { 1 } else { args.concurrency };
    assert!(
        args.runs >= 1 && requests >= 1,
        "--runs and --requests must be at least 1"
    );
    let signed_in = args.login.is_some();
    if let Some(b) = &baseline {
        let kind = |cold: bool, signed_in: bool| {
            format!(
                "{} {}",
                if cold { "cold" } else { "warm" },
                if signed_in { "signed in" } else { "anonymous" }
            )
        };
        if (b.cold, b.signed_in) != (args.cold, signed_in) {
            eprintln!(
                "warning: the baseline is a {} run and this one is {}; \
                 the comparison is not like for like",
                kind(b.cold, b.signed_in),
                kind(args.cold, signed_in)
            );
        }
    }
    if args.cold {
        eprintln!(
            "--cold: concurrency forced to 1, no warmup, {requests} requests per page per run"
        );
        if args.concurrency != 1 {
            eprintln!(
                "(--concurrency {} ignored: a cold request is never raced by another)",
                args.concurrency
            );
        }
    }
    let redis_url = args
        .redis_url
        .clone()
        .or_else(|| std::env::var("REDIS_URL").ok())
        .unwrap_or_else(|| "redis://127.0.0.1:6379".to_string());

    let jar = Arc::new(Jar::default());
    // Timed requests follow no redirect: see `timed_get`.
    let client = reqwest::Client::builder()
        .cookie_provider(jar.clone())
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(concurrency.max(1))
        .timeout(Duration::from_secs(60))
        .build()
        .expect("HTTP client");

    if let Some(login_arg) = &args.login {
        // Signing in is a form post answered by a redirect, so it has its
        // own client that follows one, sharing the measuring client's jar.
        let login_client = reqwest::Client::builder()
            .cookie_provider(jar.clone())
            .timeout(Duration::from_secs(60))
            .build()
            .expect("HTTP client");
        login(&login_client, &jar, &args.base_url, login_arg).await;
    }

    let pages: Vec<(String, String)> = args
        .pages
        .iter()
        .map(|p| {
            let (name, path) = p
                .split_once('=')
                .unwrap_or_else(|| panic!("--page wants name=path, got {p:?}"));
            if name == "admin" && args.login.is_none() {
                panic!("--page admin=... needs --login NAME:PASSWORD: it is a signed-in page");
            }
            (name.to_string(), path.to_string())
        })
        .collect();

    let mut report = Report {
        label: args.label.clone(),
        requests,
        concurrency,
        cold: args.cold,
        signed_in,
        pages: BTreeMap::new(),
    };
    let base = reqwest::Url::parse(&args.base_url).expect("--base-url is not a URL");
    for (name, path) in &pages {
        let url = format!("{}{}", args.base_url.trim_end_matches('/'), path);
        let mut runs = Vec::new();
        for run in 1..=args.runs {
            let (times, errors) = if args.cold {
                hammer_cold(
                    &client,
                    &url,
                    requests,
                    &args.clear_command,
                    &redis_url,
                    true,
                    args.login.as_ref().map(|_| (jar.as_ref(), &base)),
                )
                .await
            } else {
                hammer(&client, &url, args.warmup, concurrency).await;
                hammer(&client, &url, requests, concurrency).await
            };
            let r = Run {
                median_ms: quantile(&times, 0.5),
                p99_ms: quantile(&times, 0.99),
                errors,
            };
            eprintln!(
                "{name} run {run}: median {:.2} ms, p99 {:.2} ms, {} errors",
                r.median_ms, r.p99_ms, r.errors
            );
            runs.push(r);
        }
        let medians: Vec<f64> = runs.iter().map(|r| r.median_ms).collect();
        let p99s: Vec<f64> = runs.iter().map(|r| r.p99_ms).collect();
        report.pages.insert(
            name.clone(),
            Page {
                path: path.clone(),
                median_ms: median(&medians),
                p99_ms: median(&p99s),
                runs,
            },
        );
    }

    println!(
        "| page | median ms | p99 ms | runs (median / p99) | errors |{}",
        if baseline.is_some() {
            " vs baseline (median / p99) |"
        } else {
            ""
        }
    );
    println!(
        "|---|---|---|---|---|{}",
        if baseline.is_some() { "---|" } else { "" }
    );
    for (name, page) in &report.pages {
        let runs = page
            .runs
            .iter()
            .map(|r| format!("{:.2} / {:.2}", r.median_ms, r.p99_ms))
            .collect::<Vec<_>>()
            .join(", ");
        let errors: usize = page.runs.iter().map(|r| r.errors).sum();
        let vs = baseline
            .as_ref()
            .and_then(|b| b.pages.get(name))
            .map(|b| {
                format!(
                    " {} / {} |",
                    change(page.median_ms, b.median_ms),
                    change(page.p99_ms, b.p99_ms)
                )
            })
            .unwrap_or_else(|| {
                if baseline.is_some() {
                    " - |".to_string()
                } else {
                    String::new()
                }
            });
        println!(
            "| {name} | {:.2} | {:.2} | {runs} | {errors} |{vs}",
            page.median_ms, page.p99_ms
        );
    }
    // A run with no successful request has no figures (its median is NaN,
    // which JSON writes as null and cannot read back), so such a report is
    // never written: a baseline it replaced would break every later
    // `--compare`.
    let empty: Vec<&str> = report
        .pages
        .iter()
        .filter(|(_, page)| page.runs.iter().any(|r| r.median_ms.is_nan()))
        .map(|(name, _)| name.as_str())
        .collect();
    if !empty.is_empty() {
        eprintln!(
            "no request succeeded in a run of {}: no report written",
            empty.join(", ")
        );
        std::process::exit(1);
    }
    if !args.out.is_empty() {
        let json = serde_json::to_string_pretty(&report).expect("serialize");
        for out in &args.out {
            std::fs::write(out, &json).unwrap_or_else(|e| panic!("write {}: {e}", out.display()));
        }
    }
    // The report keeps the error counts, but a run with errors is not one
    // to trust as it stands: say so in the exit status too.
    let errors: usize = report
        .pages
        .values()
        .flat_map(|page| &page.runs)
        .map(|r| r.errors)
        .sum();
    if errors > 0 {
        eprintln!("{errors} requests failed; the timings above leave them out");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_are_nearest_rank() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(quantile(&v, 0.5), 50.0);
        assert_eq!(quantile(&v, 0.99), 99.0);
        assert_eq!(quantile(&[3.0], 0.99), 3.0);
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
    }

    /// The cold wipe keeps the generation counters, every user's session
    /// index and every session record (a tower-sessions id: 22 characters
    /// of URL-safe base64), so no one using the same Redis is signed out,
    /// and deletes every cache key.
    #[test]
    fn the_cold_wipe_keeps_every_session_and_nothing_cached() {
        for kept in [
            "cache:gen",
            "user_sessions:0194f3a1-7c2e-7d4b-9a1e-3f6c2b8d9e10",
            "bHvPEdFRovNvFT7KhI4bqQ",
            "A-_0aZ9zA-_0aZ9zA-_0aZ",
        ] {
            assert!(keep_redis_key(kept), "{kept} must survive a cold clear");
        }
        for wiped in [
            "stage:live:item:a591c6c4-50e5-480f-1005-e982d8a76703",
            "search:settings",
            "rate_limit:page:127.0.0.1",
            "bHvPEdFRovNvFT7KhI4bq",
            "bHvPEdFRovNvFT7KhI4bqQQ",
            "bHvPEdFRovNvFT7K:I4bqQ",
        ] {
            assert!(!keep_redis_key(wiped), "{wiped} must be wiped");
        }
    }

    /// A signed in cold run checks for its own session record, not just
    /// any session: a Redis that holds someone else's session but not this
    /// run's is not the server's Redis.
    #[test]
    fn the_wipe_target_must_hold_this_runs_own_session() {
        let kept: Vec<String> = ["cache:gen", "otherUsersSession00001"]
            .map(String::from)
            .to_vec();
        assert!(!holds_session(&kept, "bHvPEdFRovNvFT7KhI4bqQ"));
        let mut with_own = kept.clone();
        with_own.push("bHvPEdFRovNvFT7KhI4bqQ".to_string());
        assert!(holds_session(&with_own, "bHvPEdFRovNvFT7KhI4bqQ"));
    }

    /// A report written before cold mode existed (the checked in
    /// `benchmarks/baseline.json` is one) still reads, as a warm run, so
    /// `scripts/bench.sh --compare` works against it.
    #[test]
    fn a_report_from_before_cold_mode_reads_as_warm() {
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../baseline.json"),
        );
        assert!(text.is_ok(), "read benchmarks/baseline.json");
        let report: Result<Report, _> = serde_json::from_str(&text.unwrap_or_default());
        assert!(report.is_ok(), "parse benchmarks/baseline.json: {report:?}");
        assert!(report.is_ok_and(|r| !r.cold && !r.signed_in && !r.pages.is_empty()));
    }

    /// A minimal HTTP/1.1 server answering every request `200 OK` with an
    /// empty body, closing the connection each time (no keep-alive to get
    /// right): enough for `hammer_cold` to time a request against, with no
    /// kernel and no Redis.
    fn spawn_test_server() -> std::net::SocketAddr {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a test port");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        addr
    }

    /// `--cold` runs the clear command exactly once per timed request,
    /// points it at the Redis it then wipes, and times only the request.
    /// The fake clear command takes 500 ms and records its `REDIS_URL`; the
    /// fake server answers at once, so a timed request of 250 ms or more
    /// means the command (or the settle wait after it) leaked into the
    /// clock.
    #[tokio::test]
    async fn cold_mode_clears_once_per_request_and_never_times_the_clear() {
        let addr = spawn_test_server();
        let url = format!("http://{addr}/");

        let dir = std::env::temp_dir().join(format!("tp6-cold-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("make a scratch dir");
        let counter = dir.join("clear-calls");
        let script = dir.join("clear.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nsleep 0.5\necho \"$REDIS_URL\" >> \"$1\"\n",
        )
        .expect("write the fake clear script");
        let clear_command = format!("sh {} {}", script.display(), counter.display());
        let redis_url = "redis://bench-redis:6390/3";

        let client = reqwest::Client::new();
        let (times, errors) =
            hammer_cold(&client, &url, 3, &clear_command, redis_url, false, None).await;

        let calls = std::fs::read_to_string(&counter).unwrap_or_default();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            vec![redis_url; 3],
            "the clear command must run exactly once per timed request, against the wiped Redis"
        );
        assert_eq!(errors, 0);
        assert_eq!(times.len(), 3);
        for ms in times {
            assert!(
                ms < 250.0,
                "a timed request of {ms} ms: the 500 ms clear command was counted in it"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
