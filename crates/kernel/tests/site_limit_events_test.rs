#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BG66c: tunable cache shares, and limit events counted and reported.
//!
//! - the share of the redirect and alias caches is an install wide setting
//!   (`trovato site limits --default-cache-share`) with a per site override
//!   (`trovato site limits <site> --cache-share`), the network host's set the
//!   same way, each live without a restart; the CLI refuses out of range
//!   values, and a site over a lowered share keeps what it holds and caches
//!   nothing new;
//! - every refusal of a site's request budget, its write budget and the per
//!   IP bucket on its host, and every cache insert skipped at its share, is
//!   counted per site in process and flushed to Redis as hourly buckets that
//!   add up across servers;
//! - a flood of refusals writes one warning per site and kind per window;
//! - the network administrator's report (`/admin/network/limits`) and
//!   `trovato site limits --report` list the sites that hit a limit, busiest
//!   in the last 24 hours first, mark one that keeps hitting it, and say the
//!   command that changes its limits;
//! - a single site counts nothing and keeps its whole cache.
//!
//! Every site, account, setting and Redis key a test makes is removed with
//! `common::defer_cleanup`. A test that changes the install wide or the
//! network's share holds [`SHARE_TURN`] across processes.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use redis::AsyncCommands;
use serde_json::json;
use trovato_kernel::cache::site_share::{
    self, DEFAULT_SHARE_PERCENT, SHARE_CONFIG_KEY, SharePolicy, ShareSettings, SiteShareCache,
};
use trovato_kernel::middleware::{EXACT_ALIAS_CAPACITY, SiteRateLimits, TenantResolution};
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::redis_conn::BoundedRedis;
use trovato_kernel::services::limit_events::{self, LimitEvents, LimitKind};
use trovato_kernel::services::redirect::{MAX_CACHE_ENTRIES, RedirectCache};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg66c-test.invalid";
const BASE_DOMAIN: &str = "bg66c-test.invalid";
const PASSWORD: &str = "bg66c-password-123";

/// Held by every test that changes the install wide share or the network's,
/// in every process on the database.
const SHARE_TURN: &str = "bg66c:cache-share";

static HOST_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static SINGLE_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

type BoxedApp = std::pin::Pin<Box<dyn std::future::Future<Output = TestApp> + Send>>;

fn init(cell: &'static std::sync::OnceLock<TestApp>, build: fn() -> BoxedApp) -> &'static TestApp {
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build()))
            .join()
            .expect("BG66c app init thread panicked")
    })
}

fn host_config(config: &mut trovato_kernel::config::Config) {
    config.runtime.tenant_resolution = TenantResolution::Host;
    config.runtime.network_host = Some(NETWORK_HOST.to_string());
    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
}

/// A `host` mode app with both rate limit layers where `main.rs` has them.
fn host_app() -> &'static TestApp {
    init(&HOST_APP, || {
        Box::pin(TestApp::with_rate_limits(host_config))
    })
}

/// A single site (`default` mode) with both rate limit layers.
fn single_app() -> &'static TestApp {
    init(&SINGLE_APP, || Box::pin(TestApp::with_rate_limits(|_| {})))
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Remove every hourly bucket field of `site` from Redis when the test ends:
/// the hours from nine days back to two ahead, each kind. The site's counts
/// not flushed yet are dropped first, so no later flush writes them back.
fn forget_events(app: &TestApp, site: Uuid) {
    let redis = app.state.redis().clone();
    defer_cleanup(move || async move {
        limit_events::installed().discard(site).await;
        let Ok(mut conn) = redis.bounded_connection().await else {
            return;
        };
        let hour = now_secs() / 3600;
        let fields: Vec<String> = LimitKind::ALL
            .iter()
            .map(|kind| limit_events::bucket_field(site, *kind))
            .collect();
        let mut pipe = redis::pipe();
        for h in (hour - 9 * 24)..=(hour + 2) {
            pipe.hdel(limit_events::bucket_key(h), fields.clone())
                .ignore();
        }
        let _: Result<(), _> = pipe.query_async(&mut conn).await;
    });
}

/// A client address of the test's own, whose rate limit counters in every
/// bucket are removed when the test ends.
fn client_ip(app: &TestApp, label: &str) -> String {
    let ip = common::test_ip_for(&format!("{label}-{}", suffix()));
    let limiter = app.state.rate_limiter().clone();
    let key = ip.clone();
    defer_cleanup(move || async move {
        for bucket in trovato_kernel::middleware::BUCKETS {
            let _ = limiter.reset(bucket, &key).await;
            let _ = limiter.reset(bucket, &format!("credential:{key}")).await;
        }
    });
    ip
}

/// An account, removed when the test ends: an administrator (every
/// permission) or a plain account.
async fn account(app: &TestApp, tag: &str, admin: bool) -> (Uuid, String) {
    let name = format!("bg66c_{tag}_{}", suffix());
    let mail = format!("{name}@bg66c-test.invalid");
    if admin {
        app.create_test_admin(&name, PASSWORD, &mail).await;
    } else {
        app.create_test_user(&name, PASSWORD, &mail).await;
    }
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .expect("the account's id");
    let db = app.db.clone();
    let cleanup_name = name.clone();
    let redis = app.state.redis().clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE LOWER(name) = LOWER($1)")
            .bind(cleanup_name)
            .execute(&db)
            .await;
        // The per user counters its signed in requests made, every bucket.
        if let Ok(mut conn) = redis.bounded_connection().await {
            let keys: Vec<String> = redis::cmd("KEYS")
                .arg(format!("rate:*:user:{id}"))
                .query_async(&mut conn)
                .await
                .unwrap_or_default();
            if !keys.is_empty() {
                let _: Result<(), _> = conn.del(&keys).await;
            }
        }
    });
    (id, name)
}

/// A site made through the production service, with its own domain under
/// [`BASE_DOMAIN`], routed by `app` before this returns. Every row, rate
/// limit counter and limit event field of it is removed when the test ends.
/// Its host, id and machine name.
async fn seed_site(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid, String) {
    let machine_name = format!("{label}-{}", suffix());
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine_name,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    let db = app.db.clone();
    let limiter = app.state.rate_limiter().clone();
    defer_cleanup(move || async move {
        let _ = limiter.reset("site", &tenant.to_string()).await;
        let _ = limiter.reset("site_writes", &tenant.to_string()).await;
        for sql in [
            "DELETE FROM plugin_tenant WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM tenant_domain WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    forget_events(app, tenant);
    let hostname = created.primary_domain.expect("a primary domain");
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&hostname).map(|t| t.id) != Some(tenant) {
        assert!(
            Instant::now() < deadline,
            "{hostname} never routed to {tenant}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (hostname, tenant, machine_name)
}

/// `method path` on `host` from `ip`: the status.
async fn send(app: &TestApp, method: &str, host: Option<&str>, path: &str, ip: &str) -> StatusCode {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("x-forwarded-for", ip);
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    app.request(request.body(Body::empty()).unwrap())
        .await
        .status()
}

/// Wait until `done` holds, at most ten seconds: how long that took.
async fn wait_until(what: &str, done: impl Fn() -> bool) -> Duration {
    let started = Instant::now();
    while !done() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "never happened: {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    started.elapsed()
}

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Run `trovato <args>` with a clean environment naming the suite's database
/// and Redis: the exit code and everything it printed.
async fn trovato(args: &[&str]) -> (Option<i32>, String) {
    let work = tempfile::tempdir().expect("a work directory");
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env(
            "DATABASE_URL",
            std::env::var("DATABASE_URL").expect("DATABASE_URL"),
        )
        .env("REDIS_URL", std::env::var("REDIS_URL").expect("REDIS_URL"))
        .env("DATABASE_MAX_CONNECTIONS", "2")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", repo_root().join("templates"))
        .env("STATIC_DIR", repo_root().join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("PLUGINS_DIR", work.path().join("plugins"))
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    (
        out.status.code(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// The network's own stored `rate_limit` object, put back when the test
/// ends.
async fn keep_network_limits(app: &TestApp) {
    let stored: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT data -> 'rate_limit' FROM tenant WHERE id = $1")
            .bind(DEFAULT_TENANT_ID)
            .fetch_one(&app.db)
            .await
            .expect("read the network's limits");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = match stored {
            Some(value) => {
                sqlx::query(
                    "UPDATE tenant SET data = jsonb_set(COALESCE(data, '{}'::jsonb), '{rate_limit}', $2) WHERE id = $1",
                )
                .bind(DEFAULT_TENANT_ID)
                .bind(value)
                .execute(&db)
                .await
            }
            None => {
                sqlx::query(
                    "UPDATE tenant SET data = COALESCE(data, '{}'::jsonb) - 'rate_limit' WHERE id = $1",
                )
                .bind(DEFAULT_TENANT_ID)
                .execute(&db)
                .await
            }
        };
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
}

/// The install wide share setting as stored, put back when the test ends.
async fn keep_install_share(app: &TestApp) {
    let stored = trovato_kernel::models::SiteConfig::get(&app.db, SHARE_CONFIG_KEY)
        .await
        .expect("read the install wide share");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        match stored {
            Some(value) => {
                let _ = trovato_kernel::models::SiteConfig::set(&db, SHARE_CONFIG_KEY, value).await;
            }
            None => {
                let _ = sqlx::query("DELETE FROM site_config WHERE key = $1 AND tenant_id = $2")
                    .bind(SHARE_CONFIG_KEY)
                    .bind(DEFAULT_TENANT_ID)
                    .execute(&db)
                    .await;
            }
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
}

/// Ask `cache` for `n` distinct missing paths on `site`, twice: how many the
/// second pass had to load again (the paths past the site's share).
async fn reloads_past_share(cache: &RedirectCache, site: Uuid, tag: &str, n: usize) -> usize {
    let loads = AtomicUsize::new(0);
    for pass in 0..2 {
        if pass == 1 {
            loads.store(0, Ordering::Relaxed);
        }
        for i in 0..n {
            let path = format!("/{tag}/{i}");
            tenant_scope::scope(scope_of(site), async {
                cache
                    .find_or_load(&path, "en", || async {
                        loads.fetch_add(1, Ordering::Relaxed);
                        Ok(None)
                    })
                    .await
                    .expect("a loader that never fails");
            })
            .await;
        }
    }
    loads.load(Ordering::Relaxed)
}

// =============================================================================
// (b) The share is configurable, live
// =============================================================================

/// The install wide share, set with `trovato site limits
/// --default-cache-share`, reaches a serving process without a restart, and
/// a cache on the installed settings holds a site at the new share. Out of
/// range values are refused and change nothing.
#[test]
fn an_install_wide_cache_share_takes_effect_without_a_restart() {
    run_test(async {
        let app = host_app();
        common::hold_across_processes(&app.db, SHARE_TURN).await;
        keep_install_share(app).await;
        let (owner, _) = account(app, "iw_owner", false).await;
        let (_, site, _) = seed_site(app, "bg66c-iw", owner).await;

        let (code, out) = trovato(&["site", "limits", "--default-cache-share", "10"]).await;
        assert_eq!(
            code,
            Some(0),
            "trovato site limits --default-cache-share: {out}"
        );
        let took = wait_until("the install wide share of 10% is live", || {
            site_share::installed().policy().default_percent() == 10
        })
        .await;
        assert!(took < Duration::from_secs(10), "took {took:?}");
        assert_eq!(site_share::installed().policy().percent_of(site), 10);
        assert_eq!(
            site_share::share_of(EXACT_ALIAS_CAPACITY, 10),
            EXACT_ALIAS_CAPACITY / 10
        );

        // A cache on the installed settings holds the site at 1,000 entries.
        let cache = RedirectCache::installed();
        let reloads = reloads_past_share(&cache, site, "iw", 1_100).await;
        assert_eq!(reloads, 100, "the site caches 1,000 of 1,100 paths");

        for bad in ["0", "101", "-3", "ten"] {
            let (code, out) = trovato(&["site", "limits", "--default-cache-share", bad]).await;
            assert_ne!(code, Some(0), "a share of {bad} is refused: {out}");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            site_share::installed().policy().default_percent(),
            10,
            "a refused value changes nothing"
        );
    });
}

/// The network's own share is set like a site's, on its machine name
/// (`default`), and is live without a restart; the network has no request
/// budget to set.
#[test]
fn the_network_share_is_set_from_the_cli_like_a_sites() {
    run_test(async {
        let app = host_app();
        common::hold_across_processes(&app.db, SHARE_TURN).await;
        keep_network_limits(app).await;

        let (code, out) = trovato(&["site", "limits", "default", "--cache-share", "5"]).await;
        assert_eq!(
            code,
            Some(0),
            "trovato site limits default --cache-share 5: {out}"
        );
        wait_until("the network's share of 5% is live", || {
            site_share::installed()
                .policy()
                .own_percent(DEFAULT_TENANT_ID)
                == Some(5)
        })
        .await;
        let cache = RedirectCache::installed();
        assert_eq!(
            cache.share_for(Some(DEFAULT_TENANT_ID)),
            MAX_CACHE_ENTRIES as u64 * 5 / 100
        );

        let (code, out) = trovato(&["site", "limits", "default", "--requests", "5"]).await;
        assert_ne!(code, Some(0), "the network has no request budget: {out}");

        let (code, out) = trovato(&["site", "limits", "default", "--clear"]).await;
        assert_eq!(code, Some(0), "trovato site limits default --clear: {out}");
        wait_until("the network's own share is cleared", || {
            site_share::installed()
                .policy()
                .own_percent(DEFAULT_TENANT_ID)
                .is_none()
        })
        .await;
    });
}

/// A site's own share, set with `trovato site limits <site> --cache-share`,
/// is live without a restart, shown, refused out of range and cleared.
#[test]
fn a_sites_cache_share_set_from_the_cli_takes_effect_without_a_restart() {
    run_test(async {
        let app = host_app();
        let (owner, _) = account(app, "cs_owner", false).await;
        let (_, site, name) = seed_site(app, "bg66c-cs", owner).await;

        let (code, out) = trovato(&["site", "limits", &name, "--cache-share", "5"]).await;
        assert_eq!(code, Some(0), "trovato site limits --cache-share 5: {out}");
        let took = wait_until("the site's share of 5% is live", || {
            site_share::installed().policy().own_percent(site) == Some(5)
        })
        .await;
        assert!(took < Duration::from_secs(10), "took {took:?}");
        assert_eq!(
            app.state.tenant_domains().rate_limits_of(site).cache_share,
            Some(5)
        );
        let cache = RedirectCache::installed();
        assert_eq!(cache.share_for(Some(site)), 500);
        let reloads = reloads_past_share(&cache, site, "cs", 520).await;
        assert_eq!(reloads, 20, "the site caches 500 of 520 paths");

        let (code, out) = trovato(&["site", "limits", &name]).await;
        assert_eq!(code, Some(0), "trovato site limits (show): {out}");
        assert!(
            out.contains("cache share 5%"),
            "the command reports the share it set: {out}"
        );

        for bad in ["0", "101"] {
            let (code, out) = trovato(&["site", "limits", &name, "--cache-share", bad]).await;
            assert_ne!(code, Some(0), "a share of {bad}% is refused: {out}");
        }
        let stored = trovato_kernel::services::site_roles::rate_limits(&app.db, &name)
            .await
            .expect("read the site's limits");
        assert_eq!(
            stored.cache_share,
            Some(5),
            "a refused value changes nothing"
        );

        let (code, out) = trovato(&["site", "limits", &name, "--clear"]).await;
        assert_eq!(code, Some(0), "trovato site limits --clear: {out}");
        wait_until("the site's own share is cleared", || {
            site_share::installed().policy().own_percent(site).is_none()
        })
        .await;
    });
}

/// A site already over a lowered share keeps every entry it holds (nothing
/// is evicted) and caches nothing new until its entries leave.
#[test]
fn a_site_over_a_lowered_share_keeps_its_entries_and_caches_nothing_new() {
    run_test(async {
        let site = Uuid::now_v7();
        let settings = Arc::new(ShareSettings::new(SharePolicy::new(
            DEFAULT_SHARE_PERCENT,
            Default::default(),
        )));
        let cache: SiteShareCache<u32, u32> =
            SiteShareCache::with_settings(100, Duration::from_secs(300), Arc::clone(&settings));
        for n in 0..20 {
            cache.insert((Some(site), n), n);
        }
        cache.run_pending_tasks();
        assert_eq!(cache.held(Some(site)), 20, "a fifth of 100");
        settings.publish(SharePolicy::new(
            DEFAULT_SHARE_PERCENT,
            [(site, 5u8)].into_iter().collect(),
        ));
        assert_eq!(cache.share_for(Some(site)), 5);
        cache.insert((Some(site), 99), 99);
        cache.run_pending_tasks();
        assert_eq!(cache.get(&(Some(site), 99)), None, "nothing new is cached");
        assert_eq!(cache.held(Some(site)), 20, "nothing is evicted");
        for n in 0..20 {
            assert_eq!(cache.get(&(Some(site), n)), Some(n), "entry {n} is kept");
        }
    });
}

// =============================================================================
// (c) Limit events are counted per site, and add up across servers
// =============================================================================

/// The counts of `site` in Redis over the last two hourly buckets, by kind.
async fn flushed(app: &TestApp, site: Uuid) -> std::collections::HashMap<LimitKind, u64> {
    limit_events::site_counts(app.state.redis(), site, now_secs(), 2)
        .await
        .expect("read the site's hourly buckets")
}

/// A refusal of a site's request budget, of its write budget and of the per
/// IP bucket on its host, and a redirect and an alias insert skipped at its
/// share, are each counted for that site; a flush puts them in Redis.
#[test]
fn refusals_and_skipped_cache_inserts_are_counted_per_site() {
    run_test(async {
        let app = host_app();
        let (owner, _) = account(app, "ev_owner", false).await;
        let (host_a, a, name_a) = seed_site(app, "bg66c-eva", owner).await;
        let (host_b, b, _) = seed_site(app, "bg66c-evb", owner).await;
        let limits = SiteRateLimits {
            requests: Some(4),
            writes: Some(1),
            cache_share: Some(1),
        };
        trovato_kernel::services::site_roles::set_rate_limits(&app.db, &name_a, limits)
            .await
            .expect("set site A's limits");
        wait_until("site A's limits are live", || {
            app.state.tenant_domains().rate_limits_of(a) == limits
                && site_share::installed().policy().own_percent(a) == Some(1)
        })
        .await;

        // Site A: one write over its write budget, then two requests over
        // its request budget (the writes counted in it too).
        let ip_a = client_ip(app, "bg66c-eva");
        let mut statuses = Vec::new();
        for method in ["POST", "POST", "GET", "GET", "GET", "GET"] {
            statuses.push(send(app, method, Some(&host_a), "/bg66c-nothing", &ip_a).await);
        }
        let refused: Vec<bool> = statuses
            .iter()
            .map(|s| *s == StatusCode::TOO_MANY_REQUESTS)
            .collect();
        assert_eq!(
            refused,
            [false, true, false, false, true, true],
            "{statuses:?}"
        );

        // Site B: past the per IP search bucket on its host.
        let ip_b = client_ip(app, "bg66c-evb");
        let (search, _) = app
            .state
            .rate_limiter()
            .config()
            .bucket("search")
            .expect("the search bucket");
        let mut over = 0;
        for _ in 0..(search + 3) {
            if send(app, "GET", Some(&host_b), "/searchbg66c", &ip_b).await
                == StatusCode::TOO_MANY_REQUESTS
            {
                over += 1;
            }
        }
        assert_eq!(over, 3, "three requests past the per IP bucket");

        // Site A at its share of 1%: 100 entries of each cache.
        let redirects = RedirectCache::installed();
        assert_eq!(redirects.share_for(Some(a)), 100);
        let reloads = reloads_past_share(&redirects, a, "ev", 103).await;
        assert_eq!(reloads, 3);
        let aliases: SiteShareCache<u32, u32> = SiteShareCache::installed(
            EXACT_ALIAS_CAPACITY,
            Duration::from_secs(300),
            LimitKind::AliasCache,
        );
        for n in 0..103 {
            aliases.insert((Some(a), n), n);
        }

        limit_events::installed()
            .flush(app.state.redis())
            .await
            .expect("flush the counts");
        let counts_a = flushed(app, a).await;
        let counts_b = flushed(app, b).await;
        let of = |counts: &std::collections::HashMap<LimitKind, u64>, kind| {
            counts.get(&kind).copied().unwrap_or(0)
        };
        assert_eq!(of(&counts_a, LimitKind::Requests), 2, "{counts_a:?}");
        assert_eq!(of(&counts_a, LimitKind::Writes), 1, "{counts_a:?}");
        assert_eq!(of(&counts_a, LimitKind::Ip), 0, "{counts_a:?}");
        // The second pass asked the 3 paths past the share again: 6 skips.
        assert_eq!(of(&counts_a, LimitKind::RedirectCache), 6, "{counts_a:?}");
        assert_eq!(of(&counts_a, LimitKind::AliasCache), 3, "{counts_a:?}");
        assert_eq!(of(&counts_b, LimitKind::Ip), 3, "{counts_b:?}");
        assert_eq!(of(&counts_b, LimitKind::Requests), 0, "{counts_b:?}");
    });
}

/// Two servers' counts for one site add up in the same hourly bucket, which
/// lives at least eight days; a flush empties the in-process counts and a
/// site with no events holds nothing.
#[test]
fn two_servers_counts_add_up_in_the_hourly_buckets() {
    run_test(async {
        let app = host_app();
        let site = Uuid::now_v7();
        forget_events(app, site);
        let (one, two) = (LimitEvents::new(), LimitEvents::new());
        let now = now_secs();
        for _ in 0..3 {
            one.record_at(site, LimitKind::Requests, 10, now);
        }
        for _ in 0..4 {
            two.record_at(site, LimitKind::Requests, 10, now);
        }
        two.record_at(site, LimitKind::Ip, 60, now);
        two.record_at(site, LimitKind::Ip, 60, now);
        assert_eq!(one.pending(site, LimitKind::Requests), 3);
        one.flush_at(app.state.redis(), now)
            .await
            .expect("flush one");
        two.flush_at(app.state.redis(), now)
            .await
            .expect("flush two");
        assert_eq!(one.pending(site, LimitKind::Requests), 0);
        assert_eq!(two.pending(site, LimitKind::Ip), 0);

        let mut conn = app.state.redis().bounded_connection().await.unwrap();
        let key = limit_events::bucket_key(now / 3600);
        let requests: Option<u64> = conn
            .hget(&key, limit_events::bucket_field(site, LimitKind::Requests))
            .await
            .unwrap();
        let ip: Option<u64> = conn
            .hget(&key, limit_events::bucket_field(site, LimitKind::Ip))
            .await
            .unwrap();
        assert_eq!(requests, Some(7), "three and four");
        assert_eq!(ip, Some(2));
        let ttl: i64 = conn.ttl(&key).await.unwrap();
        assert!(
            ttl >= 8 * 24 * 3600 - 60,
            "an hourly bucket lives at least eight days: {ttl}"
        );

        one.record_at(site, LimitKind::Requests, 10, now);
        one.flush_at(app.state.redis(), now)
            .await
            .expect("flush again");
        let requests: Option<u64> = conn
            .hget(&key, limit_events::bucket_field(site, LimitKind::Requests))
            .await
            .unwrap();
        assert_eq!(requests, Some(8), "a later flush adds to the bucket");

        // A flush past the warning window forgets a quiet site.
        let later = now + limit_events::WARN_WINDOW_SECS + 1;
        one.flush_at(app.state.redis(), later).await.expect("flush");
        assert_eq!(one.tracked(), 0, "a site with no events holds nothing");
    });
}

// =============================================================================
// (d) One warning per site and kind per window
// =============================================================================

/// A writer the capturing subscriber appends to.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 10,000 events of each kind for one site in one window write one warning
/// per kind, naming the site, the kind and its limit; the next window writes
/// one more of each.
#[test]
fn ten_thousand_refusals_write_one_warning_per_kind_per_window() {
    common::scoped_subscribers_see_every_callsite();
    let events = LimitEvents::new();
    let site = Uuid::now_v7();
    let window = limit_events::WARN_WINDOW_SECS;
    let start = (now_secs() / window) * window;
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let mut warned = 0;
    tracing::subscriber::with_default(subscriber, || {
        for kind in LimitKind::ALL {
            for n in 0..10_000i64 {
                if events.record_at(site, kind, 7, start + n % (window - 1)) {
                    warned += 1;
                }
            }
        }
        for kind in LimitKind::ALL {
            for _ in 0..100 {
                if events.record_at(site, kind, 7, start + window) {
                    warned += 1;
                }
            }
        }
    });
    let kinds = LimitKind::ALL.len();
    assert_eq!(warned, 2 * kinds, "one per kind in each of two windows");
    assert_eq!(events.warnings_written(), 2 * kinds as u64);
    assert_eq!(events.pending(site, LimitKind::Requests), 10_100);
    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<&str> = log
        .lines()
        .filter(|line| line.contains(&site.to_string()))
        .collect();
    assert_eq!(lines.len(), 2 * kinds, "{log}");
    for kind in LimitKind::ALL {
        let of_kind = lines
            .iter()
            .filter(|line| line.contains(&format!("kind={}", kind.as_str())))
            .count();
        assert_eq!(of_kind, 2, "the kind {} is named: {log}", kind.as_str());
    }
    assert!(
        lines
            .iter()
            .all(|line| line.contains("WARN") && line.contains("limit=7")),
        "each is a warning naming the limit: {log}"
    );
}

/// Requests refused by a site's budget through the middleware, with every
/// level down to DEBUG captured, write the one warning for the site and the
/// kind and no line of the kernel's per refusal.
#[test]
fn a_flood_of_budget_refusals_logs_no_line_per_refusal() {
    common::scoped_subscribers_see_every_callsite();
    run_test(async {
        use tracing::instrument::WithSubscriber;
        let app = host_app();
        let (owner, _) = account(app, "lg_owner", false).await;
        let (host, site, name) = seed_site(app, "bg66c-lg", owner).await;
        let limits = SiteRateLimits {
            requests: Some(2),
            writes: None,
            cache_share: None,
        };
        trovato_kernel::services::site_roles::set_rate_limits(&app.db, &name, limits)
            .await
            .expect("set the site's limits");
        wait_until("the site's limits are live", || {
            app.state.tenant_domains().rate_limits_of(site) == limits
        })
        .await;

        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let ip = client_ip(app, "bg66c-lg");
        let refused = async {
            let mut refused = 0;
            for _ in 0..40 {
                if send(app, "GET", Some(&host), "/bg66c-nothing", &ip).await
                    == StatusCode::TOO_MANY_REQUESTS
                {
                    refused += 1;
                }
            }
            refused
        }
        .with_subscriber(subscriber)
        .await;
        assert_eq!(refused, 38, "every request past the budget of 2 is refused");

        let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        let about_site: Vec<&str> = log
            .lines()
            .filter(|line| {
                line.contains("budget exceeded")
                    || (line.contains("trovato_kernel::") && line.contains(&site.to_string()))
            })
            .collect();
        assert_eq!(
            about_site.len(),
            1,
            "one line for 38 refusals: {about_site:?}"
        );
        assert!(
            about_site[0].contains("WARN") && about_site[0].contains("kind=requests"),
            "{about_site:?}"
        );
    });
}

// =============================================================================
// (e) and (f) The report, on the network host and from the CLI
// =============================================================================

/// The sites the report tests seed: their machine names, in the order the
/// report must list them.
struct Seeded {
    /// The hour (Unix seconds over 3,600) the events were seeded in, as the
    /// hour in progress.
    hour: i64,
    busy: String,
    always: String,
    quiet: String,
    old: String,
    site_host: String,
}

/// Seed four sites with different events, through a separate set of
/// counts flushed at past hours as servers would have flushed them:
///
/// - busy: 50 request refusals in the hour in progress, own limits set;
/// - always: one request refusal in each of the last 21 hours;
/// - quiet: two per IP refusals, two hours ago;
/// - old: nine alias skips three days ago, nothing since.
async fn seed_report(app: &TestApp, tag: &str) -> Seeded {
    let (owner, _) = account(app, &format!("{tag}_owner"), false).await;
    let (site_host, busy_id, busy) = seed_site(app, &format!("bg66c-{tag}-busy"), owner).await;
    let (_, always_id, always) = seed_site(app, &format!("bg66c-{tag}-always"), owner).await;
    let (_, quiet_id, quiet) = seed_site(app, &format!("bg66c-{tag}-quiet"), owner).await;
    let (_, old_id, old) = seed_site(app, &format!("bg66c-{tag}-old"), owner).await;
    let own = SiteRateLimits {
        requests: Some(60_000),
        writes: None,
        cache_share: Some(10),
    };
    trovato_kernel::services::site_roles::set_rate_limits(&app.db, &busy, own)
        .await
        .expect("set the busy site's limits");
    wait_until("the busy site's limits are live", || {
        app.state.tenant_domains().rate_limits_of(busy_id) == own
    })
    .await;

    let redis = app.state.redis();
    let events = LimitEvents::new();
    let now = now_secs();
    for _ in 0..50 {
        events.record_at(busy_id, LimitKind::Requests, 60_000, now);
    }
    events.flush_at(redis, now).await.expect("flush");
    for hour in 0..21 {
        let at = now - hour * 3600;
        events.record_at(always_id, LimitKind::Requests, 30_000, at);
        events.flush_at(redis, at).await.expect("flush");
    }
    let at = now - 2 * 3600;
    events.record_at(quiet_id, LimitKind::Ip, 20, at);
    events.record_at(quiet_id, LimitKind::Ip, 20, at);
    events.flush_at(redis, at).await.expect("flush");
    let at = now - 3 * 24 * 3600;
    for _ in 0..9 {
        events.record_at(old_id, LimitKind::AliasCache, 2_000, at);
    }
    events.flush_at(redis, at).await.expect("flush");
    Seeded {
        hour: now.div_euclid(3600),
        busy,
        always,
        quiet,
        old,
        site_host,
    }
}

/// `read`, run until one run starts and ends in the same hour: its output
/// and that hour (Unix seconds over 3,600), which the report it read was
/// built for.
async fn read_in_one_hour<T, F>(read: impl Fn() -> F) -> (T, i64)
where
    F: std::future::Future<Output = T>,
{
    loop {
        let hour = now_secs().div_euclid(3600);
        let out = read().await;
        if now_secs().div_euclid(3600) == hour {
            return (out, hour);
        }
    }
}

/// What the report shows for `seeded` read in `hour`: the counts in the
/// hour in progress are the seeded ones when the report was read in the
/// seeding hour, none when the hour turned in between; every other count is
/// the same either way.
fn in_progress(seeded: &Seeded, hour: i64, n: u64) -> u64 {
    assert!(
        hour == seeded.hour || hour == seeded.hour + 1,
        "read within an hour of seeding: {} then {hour}",
        seeded.hour
    );
    if hour == seeded.hour { n } else { 0 }
}

/// The session cookies of `name` signed in on `host`.
async fn login_as(app: &TestApp, host: &str, name: &str) -> String {
    app.put_account_on_host(name, host).await;
    app.state.lockout().clear_all(name).await.ok();
    let ip = client_ip(app, name);
    let response = app
        .request(
            Request::post("/user/login/json")
                .header(header::HOST, host)
                .header("content-type", "application/json")
                .header("x-forwarded-for", &ip)
                .body(Body::from(
                    json!({ "username": name, "password": PASSWORD }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "login on {host}");
    extract_cookies(&response)
}

/// GET `path` on `host` from `ip` (one of [`client_ip`]'s, whose counters
/// are removed) with `cookies`: status and body.
async fn get(
    app: &TestApp,
    host: &str,
    ip: &str,
    cookies: &str,
    path: &str,
) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header(header::HOST, host)
                .header("x-forwarded-for", ip)
                .header("accept", "text/html")
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The report page's row of `site`: the HTML from its `<tr>` to the next
/// `</tr>`.
fn row_of<'a>(html: &'a str, site: &str) -> &'a str {
    let start = html
        .find(&format!("data-site=\"{site}\""))
        .unwrap_or_else(|| panic!("no row for {site}"));
    let end = html[start..]
        .find("</tr>")
        .map_or(html.len(), |end| start + end);
    &html[start..end]
}

/// The report page lists the sites that hit a limit, busiest in the last 24
/// hours first, with each kind's counts over the hour, the day and the
/// week, marks a site that hit one in at least 20 of the last 24 hours,
/// marks own limits, and says the command that changes them. Only a network
/// administrator on the network host sees it.
#[test]
fn the_report_page_lists_triggering_sites_for_the_network_administrator() {
    run_test(async {
        let app = host_app();
        let seeded = seed_report(app, "pg").await;
        let (_, admin) = account(app, "net_admin", true).await;
        let cookies = login_as(app, NETWORK_HOST, &admin).await;
        let ip = client_ip(app, "bg66c-pg-read");
        let ((status, html), hour) =
            read_in_one_hour(|| get(app, NETWORK_HOST, &ip, &cookies, "/admin/network/limits"))
                .await;
        assert_eq!(status, StatusCode::OK, "{html}");

        let at = |site: &str| {
            html.find(&format!("data-site=\"{site}\""))
                .unwrap_or_else(|| panic!("no row for {site}"))
        };
        assert!(
            at(&seeded.busy) < at(&seeded.always)
                && at(&seeded.always) < at(&seeded.quiet)
                && at(&seeded.quiet) < at(&seeded.old),
            "sorted by events in the last 24 hours"
        );

        let busy = row_of(&html, &seeded.busy);
        assert!(
            busy.contains(&format!(
                "data-kind=\"requests\" data-counts=\"{}/50/50\"",
                in_progress(&seeded, hour, 50)
            )),
            "{busy}"
        );
        assert!(busy.contains("60000") && busy.contains("10%"), "{busy}");
        assert!(busy.contains("(own)"), "own limits are marked: {busy}");
        assert!(
            busy.contains(&format!("trovato site limits {}", seeded.busy)),
            "the row says the command: {busy}"
        );
        assert!(!busy.contains("Always triggering"), "{busy}");

        let always = row_of(&html, &seeded.always);
        assert!(
            always.contains(&format!(
                "data-kind=\"requests\" data-counts=\"{}/21/21\"",
                in_progress(&seeded, hour, 1)
            )),
            "{always}"
        );
        assert!(always.contains("Always triggering"), "{always}");
        assert!(!always.contains("(own)"), "{always}");

        let quiet = row_of(&html, &seeded.quiet);
        assert!(
            quiet.contains("data-kind=\"ip\" data-counts=\"0/2/2\""),
            "{quiet}"
        );
        assert!(!quiet.contains("Always triggering"), "{quiet}");

        let old = row_of(&html, &seeded.old);
        assert!(
            old.contains("data-kind=\"alias_cache\" data-counts=\"0/0/9\""),
            "{old}"
        );

        // A network account without `administer site` is refused.
        let (_, plain) = account(app, "net_plain", false).await;
        let plain_cookies = login_as(app, NETWORK_HOST, &plain).await;
        let (status, _) = get(
            app,
            NETWORK_HOST,
            &ip,
            &plain_cookies,
            "/admin/network/limits",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = get(app, NETWORK_HOST, &ip, "", "/admin/network/limits").await;
        assert!(
            matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
            "anonymous got {status}"
        );
        // A site's administrator, on the site's own host, finds no such page.
        let (_, site_admin) = account(app, "site_admin", true).await;
        let site_cookies = login_as(app, &seeded.site_host, &site_admin).await;
        let (status, html) = get(
            app,
            &seeded.site_host,
            &ip,
            &site_cookies,
            "/admin/network/limits",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{html}");
    });
}

/// `trovato site limits --report` prints the same rows as the page, in the
/// same order, with the same counts and marks.
#[test]
fn the_report_from_the_cli_prints_the_same_rows() {
    run_test(async {
        let app = host_app();
        let seeded = seed_report(app, "cli").await;
        let ((code, out), hour) =
            read_in_one_hour(|| trovato(&["site", "limits", "--report"])).await;
        assert_eq!(code, Some(0), "trovato site limits --report: {out}");
        let line_of = |site: &str| -> (usize, &str) {
            out.lines()
                .enumerate()
                .find(|(_, line)| line.split('\t').next() == Some(site))
                .unwrap_or_else(|| panic!("no line for {site}: {out}"))
        };
        let (busy_at, busy) = line_of(&seeded.busy);
        let (always_at, always) = line_of(&seeded.always);
        let (quiet_at, quiet) = line_of(&seeded.quiet);
        let (old_at, old) = line_of(&seeded.old);
        assert!(
            busy_at < always_at && always_at < quiet_at && quiet_at < old_at,
            "sorted by events in the last 24 hours: {out}"
        );
        assert!(
            busy.contains(&format!(
                "requests {}/50/50",
                in_progress(&seeded, hour, 50)
            )),
            "{busy}"
        );
        assert!(
            busy.contains("60000 (own)") && busy.contains("10% (own)"),
            "{busy}"
        );
        assert!(
            busy.contains(&format!("trovato site limits {}", seeded.busy)),
            "{busy}"
        );
        assert!(
            always.contains(&format!("requests {}/21/21", in_progress(&seeded, hour, 1))),
            "{always}"
        );
        assert!(always.contains("always triggering"), "{always}");
        assert!(!busy.contains("always triggering"), "{busy}");
        assert!(quiet.contains("ip 0/2/2"), "{quiet}");
        assert!(old.contains("alias_cache 0/0/9"), "{old}");

        // The page lists the same sites in the same order.
        let (_, admin) = account(app, "cli_admin", true).await;
        let cookies = login_as(app, NETWORK_HOST, &admin).await;
        let ip = client_ip(app, "bg66c-cli-read");
        let (status, html) = get(app, NETWORK_HOST, &ip, &cookies, "/admin/network/limits").await;
        assert_eq!(status, StatusCode::OK);
        let on_page: Vec<usize> = [&seeded.busy, &seeded.always, &seeded.quiet, &seeded.old]
            .iter()
            .map(|site| html.find(&format!("data-site=\"{site}\"")).expect("a row"))
            .collect();
        assert!(
            on_page.windows(2).all(|w| w[0] < w[1]),
            "same order on the page"
        );
    });
}

// =============================================================================
// (g) A single site is unchanged
// =============================================================================

/// A single site keeps the whole redirect and alias caches on the installed
/// settings, counts no limit event, and its per IP refusals are as before.
#[test]
fn a_single_site_counts_nothing_and_keeps_its_whole_cache() {
    run_test(async {
        let app = single_app();
        let cache = RedirectCache::installed();
        let loads = AtomicUsize::new(0);
        for pass in 0..2 {
            if pass == 1 {
                loads.store(0, Ordering::Relaxed);
            }
            for n in 0..MAX_CACHE_ENTRIES {
                let path = format!("/single-bg66c/{n}");
                cache
                    .find_or_load(&path, "en", || async {
                        loads.fetch_add(1, Ordering::Relaxed);
                        Ok(None)
                    })
                    .await
                    .unwrap();
            }
        }
        assert_eq!(
            loads.load(Ordering::Relaxed),
            0,
            "every one of {MAX_CACHE_ENTRIES} paths stays cached for a single site"
        );
        assert_eq!(cache.share_for(None), MAX_CACHE_ENTRIES as u64);

        let aliases: SiteShareCache<u32, u32> = SiteShareCache::installed(
            EXACT_ALIAS_CAPACITY,
            Duration::from_secs(300),
            LimitKind::AliasCache,
        );
        for n in 0..u32::try_from(EXACT_ALIAS_CAPACITY).unwrap() {
            aliases.insert((None, n), n);
        }
        aliases.run_pending_tasks();
        assert_eq!(aliases.entry_count(), EXACT_ALIAS_CAPACITY);

        // Per IP refusals on a single site: refused as before, counted for no
        // site.
        let ip = client_ip(app, "bg66c-single");
        let (search, _) = app
            .state
            .rate_limiter()
            .config()
            .bucket("search")
            .expect("the search bucket");
        let mut over = 0;
        for _ in 0..(search + 2) {
            if send(app, "GET", None, "/searchbg66c", &ip).await == StatusCode::TOO_MANY_REQUESTS {
                over += 1;
            }
        }
        assert_eq!(over, 2, "past the per IP bucket, as before");
        assert_eq!(
            trovato_kernel::middleware::limit_event_site(TenantResolution::Default, None),
            None,
            "a single site's events belong to no site"
        );
        assert_eq!(
            trovato_kernel::middleware::limit_event_site(
                TenantResolution::Host,
                Some(scope_of(DEFAULT_TENANT_ID))
            ),
            Some(DEFAULT_TENANT_ID),
            "the network host's are the network's"
        );
    });
}
