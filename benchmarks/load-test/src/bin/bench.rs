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
    cold: bool,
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

/// The value of the first `name="<marker>" value="` attribute in `html`: how
/// the forms pipeline's hidden fields (`templates/form/form.html`,
/// `templates/admin/form/form.html`) are scraped, the same way a browser
/// would read them before posting the form back.
fn scrape_value<'a>(html: &'a str, marker: &str) -> Option<&'a str> {
    let needle = format!("name=\"{marker}\" value=\"");
    let start = html.find(&needle)? + needle.len();
    let end = html[start..].find('"')?;
    Some(&html[start..start + end])
}

/// Sign in through the real login form (GET it, read `_form_build_id` and
/// the CSRF `_token`, POST username and password), confirm the response is a
/// signed-in page, and return the session cookie's value so a cold clear can
/// keep it. Fails loudly (`expect`/`assert`) rather than silently measuring
/// as an anonymous visitor.
async fn login(client: &reqwest::Client, jar: &Jar, base_url: &str, login: &str) -> String {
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
    let form_build_id = scrape_value(&form_html, "_form_build_id")
        .expect("no _form_build_id on the login form")
        .to_string();
    let token = scrape_value(&form_html, "_token")
        .expect("no _token on the login form")
        .to_string();

    let params = [
        ("username", name),
        ("password", password),
        ("_token", token.as_str()),
        ("_form_build_id", form_build_id.as_str()),
        ("op", "Sign in"),
    ];
    let response = client
        .post(&form_url)
        .form(&params)
        .send()
        .await
        .expect("POST the login form");
    let status = response.status();
    let body = response.text().await.expect("read the signed-in page");
    assert!(
        status.is_success() && body.contains("site_logout_form"),
        "signing in as {name:?} did not reach a signed-in page (status {status}); \
         the response did not carry the logged-in navigation's logout form:\n{body}"
    );

    let url = reqwest::Url::parse(base_url).expect("--base-url is not a URL");
    let cookie_header = jar
        .cookies(&url)
        .expect("no cookie was set by signing in")
        .to_str()
        .expect("the session cookie is not valid text")
        .to_string();
    cookie_header
        .split(';')
        .find_map(|kv| kv.trim().strip_prefix("id="))
        .unwrap_or_else(|| {
            panic!("no `id` session cookie after signing in (got {cookie_header:?})")
        })
        .to_string()
}

/// Every Redis key `--cold` lists, one per line, from `redis-cli --scan`.
fn redis_keys(redis_url: &str) -> Vec<String> {
    let output = Command::new("redis-cli")
        .args(["-u", redis_url, "--scan"])
        .output()
        .unwrap_or_else(|e| panic!("list Redis keys at {redis_url}: {e}"));
    assert!(
        output.status.success(),
        "redis-cli --scan against {redis_url} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

/// A full cache clear, cold and settled: run `--clear-command`, then empty
/// every Redis key but the generation counters, the session index and
/// `keep_session` (the caller's own session, if signed in), then wait
/// `SETTLE` so every server has read the new generation counters.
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
/// this tool calls cold. `crates/kernel/tests/common/perf.rs`'s `make_cold`
/// faces the same gap and closes it the same way: delete every Redis key
/// except `cache:gen`, `user_sessions:*` and the session itself. This
/// function does exactly that, so a `--cold` run here is cold the same way
/// the performance tests' cold visits are.
///
/// This also empties whatever else is in that Redis, queued background jobs
/// included (`crate::cron::queue`'s own keys are not on the keep list): fine
/// against a generated benchmark site with nothing queued, but `--cold`
/// should never run against a live site's Redis.
///
/// `redis_url` is `None` only in this tool's own test of the clear-command
/// invocation and timing behavior, which has no real Redis to wipe; the CLI
/// always resolves one (`--redis-url`, `REDIS_URL`, or the kernel's own
/// default) and passes it.
async fn clear_cold(clear_command: &str, redis_url: Option<&str>, keep_session: Option<&str>) {
    let mut parts = clear_command.split_whitespace();
    let program = parts
        .next()
        .unwrap_or_else(|| panic!("--clear-command is empty"));
    let status = Command::new(program)
        .args(parts)
        .status()
        .unwrap_or_else(|e| panic!("run `{clear_command}`: {e}"));
    assert!(
        status.success(),
        "`{clear_command}` failed with {status}; a cold request cannot be trusted"
    );

    if let Some(redis_url) = redis_url {
        for key in redis_keys(redis_url) {
            if key == "cache:gen"
                || key.starts_with("user_sessions:")
                || Some(key.as_str()) == keep_session
            {
                continue;
            }
            let output = Command::new("redis-cli")
                .args(["-u", redis_url, "DEL", &key])
                .output()
                .unwrap_or_else(|e| panic!("delete Redis key {key} at {redis_url}: {e}"));
            assert!(
                output.status.success(),
                "redis-cli DEL {key} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    // However the command cleared (and whether or not it waits itself),
    // give every server the same settle `cache::clear_everywhere` already
    // waits inside `trovato cache clear`, so a custom `--clear-command`
    // cannot race the next timed request.
    tokio::time::sleep(SETTLE).await;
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
                let started = Instant::now();
                let ok = match client.get(&url).send().await {
                    Ok(response) => {
                        let ok = response.status().is_success();
                        // The body is part of the page.
                        ok && response.bytes().await.is_ok()
                    }
                    Err(_) => false,
                };
                if ok {
                    times.push(started.elapsed().as_secs_f64() * 1000.0);
                } else {
                    errors += 1;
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

/// One cold request to `url`: clear, settle, then time only the request
/// itself, never the clear or the wait. `client`'s cookie jar sends the
/// signed-in session's cookie (if any) automatically; `keep_session` is the
/// same session's raw value, kept out of the Redis wipe.
async fn hammer_cold(
    client: &reqwest::Client,
    url: &str,
    keep_session: Option<&str>,
    count: usize,
    clear_command: &str,
    redis_url: Option<&str>,
) -> (Vec<f64>, usize) {
    let (mut times, mut errors) = (Vec::with_capacity(count), 0);
    for _ in 0..count {
        clear_cold(clear_command, redis_url, keep_session).await;
        let started = Instant::now();
        let ok = match client.get(url).send().await {
            Ok(response) => {
                let ok = response.status().is_success();
                ok && response.bytes().await.is_ok()
            }
            Err(_) => false,
        };
        if ok {
            times.push(started.elapsed().as_secs_f64() * 1000.0);
        } else {
            errors += 1;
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
    let client = reqwest::Client::builder()
        .cookie_provider(jar.clone())
        .pool_max_idle_per_host(concurrency.max(1))
        .timeout(Duration::from_secs(60))
        .build()
        .expect("HTTP client");

    let session_cookie = if let Some(login_arg) = &args.login {
        Some(login(&client, &jar, &args.base_url, login_arg).await)
    } else {
        None
    };

    let pages: Vec<(String, String)> = args
        .pages
        .iter()
        .map(|p| {
            let (name, path) = p
                .split_once('=')
                .unwrap_or_else(|| panic!("--page wants name=path, got {p:?}"));
            if name == "admin" && session_cookie.is_none() {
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
        pages: BTreeMap::new(),
    };
    for (name, path) in &pages {
        let url = format!("{}{}", args.base_url.trim_end_matches('/'), path);
        let mut runs = Vec::new();
        for run in 1..=args.runs {
            let (times, errors) = if args.cold {
                hammer_cold(
                    &client,
                    &url,
                    session_cookie.as_deref(),
                    requests,
                    &args.clear_command,
                    Some(&redis_url),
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
    if !args.out.is_empty() {
        let json = serde_json::to_string_pretty(&report).expect("serialize");
        for out in &args.out {
            std::fs::write(out, &json).unwrap_or_else(|e| panic!("write {}: {e}", out.display()));
        }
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

    #[test]
    fn scrapes_hidden_form_fields() {
        let html = r#"<input type="hidden" name="_token" value="abc123">
            <input type="hidden" name="_form_build_id" value="form-xyz">"#;
        assert_eq!(scrape_value(html, "_token"), Some("abc123"));
        assert_eq!(scrape_value(html, "_form_build_id"), Some("form-xyz"));
        assert_eq!(scrape_value(html, "_missing"), None);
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

    /// TP6 step 5: `--cold` runs the clear command exactly once per timed
    /// request, and times only the request, never the clear or the settle
    /// wait. A clear command that appends one line per run proves the
    /// count; the fake server answers instantly, so a recorded time at or
    /// above `SETTLE` (1 second) would mean the clear or the wait leaked
    /// into the clock.
    #[tokio::test]
    async fn cold_mode_clears_once_per_request_and_never_times_the_clear() {
        let addr = spawn_test_server();
        let url = format!("http://{addr}/");

        let dir = std::env::temp_dir().join(format!("tp6-cold-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("make a scratch dir");
        let counter = dir.join("clear-calls");
        let script = dir.join("clear.sh");
        std::fs::write(&script, "#!/bin/sh\necho x >> \"$1\"\n")
            .expect("write the fake clear script");
        let clear_command = format!("sh {} {}", script.display(), counter.display());

        let client = reqwest::Client::new();
        let (times, errors) = hammer_cold(&client, &url, None, 3, &clear_command, None).await;

        let calls = std::fs::read_to_string(&counter).unwrap_or_default();
        assert_eq!(
            calls.lines().count(),
            3,
            "the clear command must run exactly once per timed request"
        );
        assert_eq!(errors, 0);
        assert_eq!(times.len(), 3);
        for ms in times {
            assert!(
                ms < SETTLE.as_millis() as f64,
                "a timed request of {ms} ms is as long as the settle wait alone \
                 ({} ms): the clear or the wait was counted in it",
                SETTLE.as_millis()
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
