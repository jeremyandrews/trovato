#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BG66a: one site cannot starve another on the request path.
//!
//! In `host` mode every shared resource on the request path either gets a
//! budget per site or a share per site (`docs/design/hosted-tenancy.md`,
//! "Noisy neighbours"):
//!
//! - a site over its own request or write budget gets `429` with
//!   `Retry-After` on its own host, and every other site is served;
//! - the operator sets a site's budget with `trovato site limits`, live on
//!   every server within the cache generation poll;
//! - one site requesting many distinct paths fills only its own share of the
//!   redirect cache and the exact alias cache, never another site's;
//! - a gather save on one site rebuilds that site's router only;
//! - the two site flood measurement: a quiet site beside a flooding one keeps
//!   its cache hit rate and its latency within a stated bound of its figures
//!   alone;
//! - a single site (`default` mode) keeps its rate limits, its whole cache and
//!   its router rebuild exactly as before.
//!
//! Every site, gather, account and Redis key a test makes is removed with
//! `common::defer_cleanup`.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::json;
use trovato_kernel::cache::site_share::{DEFAULT_SHARE_PERCENT, SiteShareCache, share_of};
use trovato_kernel::gather::GatherQuery;
use trovato_kernel::middleware::{SiteRateLimits, TenantResolution};
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::services::redirect::{MAX_CACHE_ENTRIES, Redirect, RedirectCache};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg66a-test.invalid";
const BASE_DOMAIN: &str = "bg66a-test.invalid";

static LIMITED_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static ROUTED_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static SINGLE_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// A client address of the test's own, labelled `label`, whose rate limit
/// counters in every bucket (and the credential buckets keyed by it) are
/// removed when the test ends.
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

/// Build an app on the shared runtime from a thread of its own, as the other
/// `host` mode targets do.
fn init(cell: &'static std::sync::OnceLock<TestApp>, build: fn() -> BoxedApp) -> &'static TestApp {
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build()))
            .join()
            .expect("BG66a app init thread panicked")
    })
}

type BoxedApp = std::pin::Pin<Box<dyn std::future::Future<Output = TestApp> + Send>>;

fn host_config(config: &mut trovato_kernel::config::Config) {
    config.runtime.tenant_resolution = TenantResolution::Host;
    config.runtime.network_host = Some(NETWORK_HOST.to_string());
    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
}

/// A `host` mode app with both rate limit layers where `main.rs` has them.
fn limited_app() -> &'static TestApp {
    init(&LIMITED_APP, || {
        Box::pin(TestApp::with_rate_limits(host_config))
    })
}

/// A `host` mode app serving the gathers' own routes, as `main.rs` does.
fn routed_app() -> &'static TestApp {
    init(&ROUTED_APP, || Box::pin(TestApp::for_site(host_config)))
}

/// A single site (`default` mode) with both rate limit layers and the
/// gathers' own routes.
fn single_app() -> &'static TestApp {
    init(&SINGLE_APP, || {
        Box::pin(async {
            // `for_site` serves the gathers' routes; the limits are not
            // needed for the router test, and the rate limit test below
            // reads the limiter directly.
            TestApp::for_site(|_| {}).await
        })
    })
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: false,
    }
}

/// An account to own the test's sites, removed afterwards.
async fn owner(app: &TestApp) -> Uuid {
    let name = format!("bg66a_owner_{}", suffix());
    app.create_test_user(&name, "bg66a-password-123", &format!("{name}@example.com"))
        .await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .expect("owner id");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// A site made through the production service, with its own domain under
/// [`BASE_DOMAIN`], routed by `app` before this returns. Every row and Redis
/// budget key of it is removed when the test ends. Its host, id and machine
/// name.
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
    let gather = app.state.gather().clone();
    defer_cleanup(move || async move {
        let _ = limiter.reset("site", &tenant.to_string()).await;
        let _ = limiter.reset("site_writes", &tenant.to_string()).await;
        let owned: Vec<String> =
            sqlx::query_scalar("SELECT query_id FROM site_gather_query WHERE tenant_id = $1")
                .bind(tenant)
                .fetch_all(&db)
                .await
                .unwrap_or_default();
        for query_id in owned {
            let _ = tenant_scope::scope(scope_of(tenant), gather.delete_query(&query_id)).await;
        }
        for sql in [
            "DELETE FROM config_stage_association WHERE target_revision_id IN \
             (SELECT id FROM config_revision WHERE tenant_id = $1)",
            "DELETE FROM config_revision WHERE tenant_id = $1",
            "DELETE FROM site_gather_query WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM item_embed_status WHERE item_id IN (SELECT id FROM item WHERE tenant_id = $1)",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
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

/// `method path` on `host` from `ip`: the status and the `Retry-After`
/// header, if any.
async fn send(
    app: &TestApp,
    method: &str,
    host: &str,
    path: &str,
    ip: &str,
) -> (StatusCode, Option<String>) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .header("x-forwarded-for", ip)
        .body(Body::empty())
        .unwrap();
    let response = app.request(request).await;
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (response.status(), retry_after)
}

/// Wait until `app`'s tenant directory holds `expected` as `tenant`'s budget:
/// how long that took.
async fn wait_for_limits(app: &TestApp, tenant: Uuid, expected: SiteRateLimits) -> Duration {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(10);
    while app.state.tenant_domains().rate_limits_of(tenant) != expected {
        assert!(
            Instant::now() < deadline,
            "the directory never held {expected:?} for {tenant}: {:?}",
            app.state.tenant_domains().rate_limits_of(tenant)
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    started.elapsed()
}

// =============================================================================
// (a) A budget per site
// =============================================================================

/// Site A over its request budget gets `429` with `Retry-After` on its own
/// host, while site B's requests in the same second are all served.
#[test]
fn a_site_over_its_request_budget_is_refused_and_another_site_is_served() {
    run_test(async {
        let app = limited_app();
        let owner = owner(app).await;
        let (host_a, a, name_a) = seed_site(app, "bg66a-ra", owner).await;
        let (host_b, _b, _) = seed_site(app, "bg66a-rb", owner).await;
        let limits = SiteRateLimits {
            requests: Some(5),
            writes: None,
            cache_share: None,
        };
        trovato_kernel::services::site_roles::set_rate_limits(&app.db, &name_a, limits)
            .await
            .expect("set site A's budget");
        wait_for_limits(app, a, limits).await;

        // One address each, so no per IP bucket is anywhere near its limit.
        let ip_a = client_ip(app, "bg66a-ra");
        let ip_b = client_ip(app, "bg66a-rb");
        let mut on_a = Vec::new();
        let mut on_b = Vec::new();
        for _ in 0..8 {
            on_a.push(send(app, "GET", &host_a, "/user/login", &ip_a).await);
            on_b.push(send(app, "GET", &host_b, "/user/login", &ip_b).await);
        }
        for (n, (status, _)) in on_a.iter().take(5).enumerate() {
            assert_ne!(
                *status,
                StatusCode::TOO_MANY_REQUESTS,
                "site A's request {n} is within its budget of 5: {on_a:?}"
            );
        }
        for (n, (status, retry_after)) in on_a.iter().skip(5).enumerate() {
            assert_eq!(
                *status,
                StatusCode::TOO_MANY_REQUESTS,
                "site A's request {} is over its budget of 5: {on_a:?}",
                n + 5
            );
            assert!(
                retry_after
                    .as_deref()
                    .is_some_and(|s| s.parse::<u64>().is_ok_and(|s| s > 0)),
                "a refusal carries Retry-After: {on_a:?}"
            );
        }
        assert!(
            on_b.iter()
                .all(|(status, _)| *status != StatusCode::TOO_MANY_REQUESTS),
            "site B is untouched by site A's budget: {on_b:?}"
        );
    });
}

/// Site A over its stricter write budget gets `429` for its writes, while
/// its reads and site B's writes are served.
#[test]
fn a_site_over_its_write_budget_is_refused_writes_and_another_site_is_not() {
    run_test(async {
        let app = limited_app();
        let owner = owner(app).await;
        let (host_a, a, name_a) = seed_site(app, "bg66a-wa", owner).await;
        let (host_b, _b, _) = seed_site(app, "bg66a-wb", owner).await;
        let limits = SiteRateLimits {
            requests: None,
            writes: Some(2),
            cache_share: None,
        };
        trovato_kernel::services::site_roles::set_rate_limits(&app.db, &name_a, limits)
            .await
            .expect("set site A's write budget");
        wait_for_limits(app, a, limits).await;

        let ip_a = client_ip(app, "bg66a-wa");
        let ip_b = client_ip(app, "bg66a-wb");
        let mut writes_a = Vec::new();
        let mut writes_b = Vec::new();
        for _ in 0..4 {
            writes_a.push(send(app, "POST", &host_a, "/bg66a-no-such-form", &ip_a).await);
            writes_b.push(send(app, "POST", &host_b, "/bg66a-no-such-form", &ip_b).await);
        }
        assert!(
            writes_a[..2]
                .iter()
                .all(|(s, _)| *s != StatusCode::TOO_MANY_REQUESTS),
            "site A's first two writes are within its budget: {writes_a:?}"
        );
        assert!(
            writes_a[2..]
                .iter()
                .all(|(s, r)| *s == StatusCode::TOO_MANY_REQUESTS && r.is_some()),
            "site A's later writes are over its budget: {writes_a:?}"
        );
        assert!(
            writes_b
                .iter()
                .all(|(s, _)| *s != StatusCode::TOO_MANY_REQUESTS),
            "site B's writes are untouched: {writes_b:?}"
        );
        let (read, _) = send(app, "GET", &host_a, "/user/login", &ip_a).await;
        assert_ne!(
            read,
            StatusCode::TOO_MANY_REQUESTS,
            "a read on site A still has its request budget"
        );
    });
}

/// Neither the network host nor a request with no site counts in a site
/// budget, and the budget key is the site's own.
#[test]
fn the_network_host_has_no_site_budget() {
    run_test(async {
        let app = limited_app();
        let ip = client_ip(app, "bg66a-net");
        for _ in 0..3 {
            let (status, _) = send(app, "GET", NETWORK_HOST, "/user/login", &ip).await;
            assert_ne!(status, StatusCode::TOO_MANY_REQUESTS);
        }
        assert_eq!(
            app.state
                .rate_limiter()
                .get_count("site", &DEFAULT_TENANT_ID.to_string())
                .await
                .expect("read the network's site budget"),
            0,
            "the network host has no site budget"
        );
    });
}

// =============================================================================
// (b) The operator's override, from the CLI
// =============================================================================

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

/// `trovato site limits` sets a site's budget, reports it, and clears it; a
/// serving process takes each change within the documented delay (the cache
/// generation poll, well under a second; the test allows ten).
#[test]
fn the_operator_sets_a_site_budget_from_the_cli() {
    run_test(async {
        let app = limited_app();
        let owner = owner(app).await;
        let (host_a, a, name_a) = seed_site(app, "bg66a-cli", owner).await;

        let (code, out) = trovato(&[
            "site",
            "limits",
            &name_a,
            "--requests",
            "3",
            "--writes",
            "2",
        ])
        .await;
        assert_eq!(code, Some(0), "trovato site limits: {out}");
        let limits = SiteRateLimits {
            requests: Some(3),
            writes: Some(2),
            cache_share: None,
        };
        let took = wait_for_limits(app, a, limits).await;
        assert!(took < Duration::from_secs(10), "took {took:?}");

        let (code, out) = trovato(&["site", "limits", &name_a]).await;
        assert_eq!(code, Some(0), "trovato site limits (show): {out}");
        assert!(
            out.contains("3 requests") && out.contains("2 writes"),
            "the command reports the budget it set: {out}"
        );

        let ip = client_ip(app, "bg66a-cli");
        let mut statuses = Vec::new();
        for _ in 0..4 {
            statuses.push(send(app, "GET", &host_a, "/user/login", &ip).await.0);
        }
        assert!(
            statuses[..3]
                .iter()
                .all(|s| *s != StatusCode::TOO_MANY_REQUESTS)
                && statuses[3] == StatusCode::TOO_MANY_REQUESTS,
            "the budget of 3 holds on the site's host: {statuses:?}"
        );

        let (code, out) = trovato(&["site", "limits", &name_a, "--clear"]).await;
        assert_eq!(code, Some(0), "trovato site limits --clear: {out}");
        wait_for_limits(app, a, SiteRateLimits::default()).await;
        app.state
            .rate_limiter()
            .reset("site", &a.to_string())
            .await
            .expect("reset the budget counter");
        let (status, _) = send(app, "GET", &host_a, "/user/login", &ip).await;
        assert_ne!(
            status,
            StatusCode::TOO_MANY_REQUESTS,
            "a cleared site has the install wide default again"
        );

        let (code, out) = trovato(&["site", "limits", &name_a, "--requests", "0"]).await;
        assert_ne!(code, Some(0), "a budget of 0 is refused: {out}");
    });
}

/// Two operators changing different budgets of one site at once both keep
/// their change: each change is merged into what is stored in one
/// statement, never read, merged and written back whole.
#[test]
fn concurrent_changes_to_different_budgets_both_hold() {
    run_test(async {
        let app = limited_app();
        let owner = owner(app).await;
        let (_, _, name) = seed_site(app, "bg66a-merge", owner).await;
        for round in 1..=20u32 {
            let requests = SiteRateLimits {
                requests: Some(1_000 + round),
                writes: None,
                cache_share: None,
            };
            let writes = SiteRateLimits {
                requests: None,
                writes: Some(100 + round),
                cache_share: None,
            };
            let (a, b) = tokio::join!(
                trovato_kernel::services::site_roles::update_rate_limits(&app.db, &name, requests),
                trovato_kernel::services::site_roles::update_rate_limits(&app.db, &name, writes),
            );
            a.expect("change the request budget");
            b.expect("change the write budget");
            let stored = trovato_kernel::services::site_roles::rate_limits(&app.db, &name)
                .await
                .expect("read the budgets");
            assert_eq!(
                stored,
                SiteRateLimits {
                    requests: Some(1_000 + round),
                    writes: Some(100 + round),
                    cache_share: None,
                },
                "round {round}: both changes hold"
            );
        }
    });
}

// =============================================================================
// (c) A share of each cache per site
// =============================================================================

/// A redirect, for a cache entry.
fn redirect_to(destination: &str) -> Redirect {
    Redirect {
        id: Uuid::nil(),
        source: "/from".to_string(),
        destination: destination.to_string(),
        status_code: 301,
        language: "en".to_string(),
        created: 0,
        ..Default::default()
    }
}

/// Look `path` up in `cache` for `site`, counting a load in `loads` when the
/// cache misses.
async fn redirect_lookup(cache: &RedirectCache, site: Uuid, path: &str, loads: &AtomicUsize) {
    tenant_scope::scope(scope_of(site), async {
        cache
            .find_or_load(path, "en", || async {
                loads.fetch_add(1, Ordering::Relaxed);
                Ok(if path.ends_with("-r") {
                    Some(redirect_to("/to"))
                } else {
                    None
                })
            })
            .await
            .expect("a lookup with a loader that never fails");
    })
    .await;
}

/// Site A requesting 20,000 distinct missing paths leaves site B's warm
/// redirect entries cached, and B can still cache paths it has not asked for
/// yet.
#[test]
fn a_flood_of_distinct_paths_leaves_another_sites_redirect_entries() {
    run_test(async {
        let cache = RedirectCache::new();
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let loads = AtomicUsize::new(0);
        for n in 0..50 {
            redirect_lookup(&cache, b, &format!("/b/warm-{n}-r"), &loads).await;
        }
        let flood = AtomicUsize::new(0);
        for n in 0..20_000 {
            redirect_lookup(&cache, a, &format!("/a/flood-{n}"), &flood).await;
        }
        assert_eq!(flood.load(Ordering::Relaxed), 20_000);

        loads.store(0, Ordering::Relaxed);
        for n in 0..50 {
            redirect_lookup(&cache, b, &format!("/b/warm-{n}-r"), &loads).await;
        }
        assert_eq!(
            loads.load(Ordering::Relaxed),
            0,
            "site B's warm entries are still cached after site A's flood"
        );
        for round in 0..2 {
            loads.store(0, Ordering::Relaxed);
            for n in 0..50 {
                redirect_lookup(&cache, b, &format!("/b/new-{n}"), &loads).await;
            }
            assert_eq!(
                loads.load(Ordering::Relaxed),
                if round == 0 { 50 } else { 0 },
                "site B caches new paths beside site A's flood (round {round})"
            );
        }
    });
}

/// The same for the exact alias cache's shape: capacity 10,000 with a share
/// per site. Site A's 20,000 distinct paths never push out site B's warm
/// entries, and B's new entries are admitted.
#[test]
fn a_flood_of_distinct_paths_leaves_another_sites_alias_entries() {
    run_test(async {
        let cache: SiteShareCache<String, u32> = SiteShareCache::new(
            trovato_kernel::middleware::EXACT_ALIAS_CAPACITY,
            Duration::from_secs(300),
        );
        let (a, b) = (Some(Uuid::now_v7()), Some(Uuid::now_v7()));
        for n in 0..50 {
            cache.insert((b, format!("/b/warm-{n}")), n);
        }
        // B's warm entries are read as a busy page reads them.
        for _ in 0..3 {
            for n in 0..50 {
                assert_eq!(cache.get(&(b, format!("/b/warm-{n}"))), Some(n));
            }
        }
        for n in 0..20_000u32 {
            let key = (a, format!("/a/flood-{n}"));
            if cache.get(&key).is_none() {
                cache.insert(key, n);
            }
        }
        cache.run_pending_tasks();
        let kept = (0..50)
            .filter(|n| cache.get(&(b, format!("/b/warm-{n}"))) == Some(*n))
            .count();
        assert_eq!(
            kept, 50,
            "every warm entry of site B survives site A's flood"
        );
        for n in 0..50 {
            cache.insert((b, format!("/b/new-{n}")), n);
        }
        cache.run_pending_tasks();
        let admitted = (0..50)
            .filter(|n| cache.get(&(b, format!("/b/new-{n}"))) == Some(*n))
            .count();
        assert_eq!(
            admitted, 50,
            "site B caches new paths beside site A's flood"
        );
        assert!(
            cache.held(a)
                <= share_of(
                    trovato_kernel::middleware::EXACT_ALIAS_CAPACITY,
                    DEFAULT_SHARE_PERCENT
                ),
            "site A holds at most its share: {}",
            cache.held(a)
        );
    });
}

/// Look `path` up in `cache` on the network host (BG66c), counting a load in
/// `loads` when the cache misses.
async fn network_redirect_lookup(cache: &RedirectCache, path: &str, loads: &AtomicUsize) {
    let network = Scope {
        tenant: DEFAULT_TENANT_ID,
        network_host: true,
    };
    tenant_scope::scope(network, async {
        cache
            .find_or_load(path, "en", || async {
                loads.fetch_add(1, Ordering::Relaxed);
                Ok(None)
            })
            .await
            .expect("a lookup with a loader that never fails");
    })
    .await;
}

/// BG66c: the network host requesting 20,000 distinct missing paths stops at
/// its share of the redirect cache, a fifth of it by default, like any site:
/// the paths past its share are asked of the database again, and a site's
/// warm entries stay cached and the site still caches paths it has not asked
/// for yet.
#[test]
fn the_network_host_flooding_distinct_paths_stops_at_its_redirect_share() {
    run_test(async {
        let cache = RedirectCache::new();
        let site = Uuid::now_v7();
        let loads = AtomicUsize::new(0);
        for n in 0..50 {
            redirect_lookup(&cache, site, &format!("/s/warm-{n}-r"), &loads).await;
        }
        let flood = AtomicUsize::new(0);
        for n in 0..20_000 {
            network_redirect_lookup(&cache, &format!("/net/flood-{n}"), &flood).await;
        }
        assert_eq!(flood.load(Ordering::Relaxed), 20_000);
        // The default share: a fifth of the cap.
        let share = MAX_CACHE_ENTRIES / 5;
        flood.store(0, Ordering::Relaxed);
        for n in 0..20_000 {
            network_redirect_lookup(&cache, &format!("/net/flood-{n}"), &flood).await;
        }
        assert_eq!(
            flood.load(Ordering::Relaxed),
            20_000 - share,
            "the network host caches its share of {share} paths and no more"
        );

        loads.store(0, Ordering::Relaxed);
        for n in 0..50 {
            redirect_lookup(&cache, site, &format!("/s/warm-{n}-r"), &loads).await;
        }
        assert_eq!(
            loads.load(Ordering::Relaxed),
            0,
            "the site's warm entries are still cached after the network's flood"
        );
        for round in 0..2 {
            loads.store(0, Ordering::Relaxed);
            for n in 0..50 {
                redirect_lookup(&cache, site, &format!("/s/new-{n}"), &loads).await;
            }
            assert_eq!(
                loads.load(Ordering::Relaxed),
                if round == 0 { 50 } else { 0 },
                "the site caches new paths beside the network's flood (round {round})"
            );
        }
    });
}

/// BG66c: the same for the exact alias cache's shape. The network host's
/// 20,000 distinct paths stop at its share, never push out a site's warm
/// entries, and the site's new entries are admitted.
#[test]
fn the_network_host_flooding_distinct_paths_stops_at_its_alias_share() {
    run_test(async {
        let capacity = trovato_kernel::middleware::EXACT_ALIAS_CAPACITY;
        let cache: SiteShareCache<String, u32> =
            SiteShareCache::new(capacity, Duration::from_secs(300));
        let (site, network) = (Some(Uuid::now_v7()), Some(DEFAULT_TENANT_ID));
        for n in 0..50 {
            cache.insert((site, format!("/s/warm-{n}")), n);
        }
        for _ in 0..3 {
            for n in 0..50 {
                assert_eq!(cache.get(&(site, format!("/s/warm-{n}"))), Some(n));
            }
        }
        for n in 0..20_000u32 {
            let key = (network, format!("/net/flood-{n}"));
            if cache.get(&key).is_none() {
                cache.insert(key, n);
            }
        }
        cache.run_pending_tasks();
        // The default share: a fifth of the cap.
        let share = capacity / 5;
        assert_eq!(
            cache.held(network),
            share,
            "the network host holds exactly its share"
        );
        assert!(
            cache.entry_count() <= share + 50,
            "the cache holds the network's share and the site's entries: {}",
            cache.entry_count()
        );
        let kept = (0..50)
            .filter(|n| cache.get(&(site, format!("/s/warm-{n}"))) == Some(*n))
            .count();
        assert_eq!(kept, 50, "every warm entry of the site survives the flood");
        for n in 0..50 {
            cache.insert((site, format!("/s/new-{n}")), n);
        }
        cache.run_pending_tasks();
        let admitted = (0..50)
            .filter(|n| cache.get(&(site, format!("/s/new-{n}"))) == Some(*n))
            .count();
        assert_eq!(
            admitted, 50,
            "the site caches new paths beside the network's flood"
        );
    });
}

// =============================================================================
// (d) A gather save rebuilds its own site's router
// =============================================================================

/// A gather owned by whoever registers it, with a parameterised route.
fn routed_gather(query_id: &str, path: &str, label: &str) -> GatherQuery {
    serde_json::from_value(json!({
        "query_id": query_id,
        "label": label,
        "description": null,
        "definition": {
            "base_table": "item",
            "sorts": [{ "field": "created", "direction": "desc" }],
        },
        "display": {
            "items_per_page": 10,
            "routes": [{ "path": path, "params": [] }],
        },
        "plugin": "core",
    }))
    .expect("gather definition")
}

/// A gather save on site A rebuilds site A's router and no other: site B's
/// router is built only by a rebuild of every router (a shared gather or a
/// plugin changed, from this test or any other), and site A's more often than
/// that, once for each save.
#[test]
fn a_gather_save_rebuilds_only_its_own_sites_router() {
    run_test(async {
        let app = routed_app();
        let owner = owner(app).await;
        let (_, a, _) = seed_site(app, "bg66a-ga", owner).await;
        let (_, b, _) = seed_site(app, "bg66a-gb", owner).await;
        let s = suffix();
        let gather_a = routed_gather(&format!("bg66a_a_{s}"), &format!("/bg66a-a-{s}"), "A");
        let gather_b = routed_gather(&format!("bg66a_b_{s}"), &format!("/bg66a-b-{s}"), "B");
        tenant_scope::scope(
            scope_of(a),
            app.state.gather().register_query(gather_a.clone()),
        )
        .await
        .expect("site A's gather");
        tenant_scope::scope(
            scope_of(b),
            app.state.gather().register_query(gather_b.clone()),
        )
        .await
        .expect("site B's gather");

        let builds = app.state.live_route_builds();
        let before = builds.snapshot();
        let (full0, a0, b0) = (before.full, before.site(a), before.site(b));
        assert!(a0 >= 1 && b0 >= 1, "both sites own a router: {a0} {b0}");
        const SAVES: u64 = 3;
        for n in 0..SAVES {
            let mut saved = gather_a.clone();
            saved.label = format!("A, save {n}");
            tenant_scope::scope(scope_of(a), app.state.gather().register_query(saved))
                .await
                .expect("save site A's gather");
        }
        let after = builds.snapshot();
        let (full1, a1, b1) = (after.full, after.site(a), after.site(b));
        let every = full1 - full0;
        assert_eq!(
            b1 - b0,
            every,
            "site B's router is built only when every router is ({every} full rebuilds)"
        );
        assert!(
            a1 - a0 >= SAVES + every,
            "site A's router is rebuilt for each of its {SAVES} saves: {} builds, {every} full",
            a1 - a0
        );
    });
}

// =============================================================================
// (e) The two site flood measurement
// =============================================================================

/// The 90th percentile of `samples`.
fn p90(samples: &mut [Duration]) -> Duration {
    samples.sort();
    samples[samples.len() * 9 / 10]
}

/// The median of `samples`.
fn median(samples: &mut [Duration]) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

/// Site B's ordinary load against a redirect cache: a sliding working set of
/// 40 paths, 8 replaced each round, every path read 5 times while it is in
/// the set. Its hit rate over `rounds` rounds. With `flood`, site A asks
/// for 1,000 distinct paths of its own before each of B's rounds, 20,000 over
/// the 20 rounds: the flood and B's load interleaved, the same on every run.
async fn quiet_load(
    cache: &RedirectCache,
    b: Uuid,
    rounds: usize,
    start: usize,
    flood: Option<Uuid>,
) -> f64 {
    let loads = AtomicUsize::new(0);
    let flood_loads = AtomicUsize::new(0);
    let mut lookups = 0usize;
    for round in 0..rounds {
        if let Some(a) = flood {
            for n in round * 1_000..(round + 1) * 1_000 {
                redirect_lookup(cache, a, &format!("/a/flood-{n}"), &flood_loads).await;
            }
        }
        let first = (start + round) * 8;
        for path in first..first + 40 {
            redirect_lookup(cache, b, &format!("/b/page-{path}"), &loads).await;
            lookups += 1;
        }
        tokio::task::yield_now().await;
    }
    1.0 - loads.load(Ordering::Relaxed) as f64 / lookups as f64
}

/// Two sites, one flooding (20,000 distinct paths through the redirect
/// cache, four loops of requests for distinct paths on its host, one of them
/// writes, and a gather save every 20 ms) and one at ordinary load: the quiet
/// site's cache hit rate stays within 2 points of its rate alone, and the
/// median latency of its pages within ten times its median alone plus 100 ms.
/// The latency bound is generous on purpose: the flood runs on the same
/// cores, in the same process, which is the shared hardware's own cost, and a
/// CI runner shares them with a second copy of this test (the flake gate)
/// besides; it catches a quiet site that is starved or refused, not one that
/// is slowed by the CPU the flood takes. The flood is checked to have run
/// (its requests answered, its saves made), and the quiet site to answer
/// every page beside it exactly as it does alone.
#[test]
fn a_quiet_site_beside_a_flood_keeps_its_hit_rate_and_latency() {
    run_test(async {
        let app = routed_app();
        let owner = owner(app).await;
        let (host_a, a, _) = seed_site(app, "bg66a-fa", owner).await;
        let (host_b, b, _) = seed_site(app, "bg66a-fb", owner).await;
        let s = suffix();
        let gather_a = routed_gather(&format!("bg66a_fa_{s}"), &format!("/bg66a-fa-{s}"), "A");
        tenant_scope::scope(
            scope_of(a),
            app.state.gather().register_query(gather_a.clone()),
        )
        .await
        .expect("site A's gather");
        let ip_b = client_ip(app, "bg66a-fb");
        let ip_a = client_ip(app, "bg66a-fa");

        // B's page latency, alone: the median of 3 runs of 20 requests.
        let pages = ["/", "/user/login", "/bg66a-quiet-missing"];
        let mut alone_latency = Vec::new();
        let mut alone_statuses = Vec::new();
        for _ in 0..3 {
            for n in 0..20 {
                let started = Instant::now();
                let (status, _) = send(app, "GET", &host_b, pages[n % pages.len()], &ip_b).await;
                alone_latency.push(started.elapsed());
                alone_statuses.push(status);
            }
        }
        let alone_p90 = p90(&mut alone_latency);
        let alone_latency = median(&mut alone_latency);

        // B's cache hit rate, alone.
        let cache = RedirectCache::new();
        quiet_load(&cache, b, 5, 0, None).await;
        let alone_hits = quiet_load(&cache, b, 20, 5, None).await;

        // The flood on site A, beside B's load.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let requests_done = Arc::new(AtomicU64::new(0));
        let server_errors = Arc::new(AtomicU64::new(0));
        let mut requesters = Vec::new();
        for lane in 0..4 {
            let stop = Arc::clone(&stop);
            let done = Arc::clone(&requests_done);
            let errors = Arc::clone(&server_errors);
            let host_a = host_a.clone();
            let ip_a = ip_a.clone();
            requesters.push(tokio::spawn(async move {
                let app = routed_app();
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    // Lane 0 writes, the others read.
                    let (status, _) = send(
                        app,
                        if lane == 0 { "POST" } else { "GET" },
                        &host_a,
                        &format!("/bg66a-flood-{lane}-{n}"),
                        &ip_a,
                    )
                    .await;
                    if status.is_server_error() {
                        errors.fetch_add(1, Ordering::Relaxed);
                    }
                    n += 1;
                    done.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }
        let saves_stop = Arc::clone(&stop);
        let saves_done = Arc::new(AtomicU64::new(0));
        let saves_count = Arc::clone(&saves_done);
        let saves = tokio::spawn(async move {
            let app = routed_app();
            let mut n = 0u64;
            while !saves_stop.load(Ordering::Relaxed) {
                let mut saved = gather_a.clone();
                saved.label = format!("A, flood save {n}");
                tenant_scope::scope(scope_of(a), app.state.gather().register_query(saved))
                    .await
                    .expect("a flood save of site A's gather");
                n += 1;
                saves_count.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });

        let beside_started = Instant::now();
        let beside_hits = quiet_load(&cache, b, 20, 25, Some(a)).await;
        let mut beside_latency = Vec::new();
        let mut beside_statuses = Vec::new();
        for _ in 0..3 {
            for n in 0..20 {
                let started = Instant::now();
                let (status, _) = send(app, "GET", &host_b, pages[n % pages.len()], &ip_b).await;
                beside_latency.push(started.elapsed());
                beside_statuses.push(status);
            }
        }
        let beside_p90 = p90(&mut beside_latency);
        let beside_latency = median(&mut beside_latency);
        let beside_took = beside_started.elapsed();
        stop.store(true, Ordering::Relaxed);
        for requester in requesters {
            requester.await.expect("a flood requester");
        }
        saves.await.expect("the gather saves");

        eprintln!(
            "BG66a two site measurement: quiet site hit rate alone {alone_hits:.3}, beside the \
             flood {beside_hits:.3}; median latency alone {alone_latency:?} (p90 {alone_p90:?}), \
             beside the flood {beside_latency:?} (p90 {beside_p90:?}); flood over \
             {beside_took:?}: 20000 distinct cached paths, {} requests, {} gather saves",
            requests_done.load(Ordering::Relaxed),
            saves_done.load(Ordering::Relaxed),
        );
        assert!(
            requests_done.load(Ordering::Relaxed) > 0 && saves_done.load(Ordering::Relaxed) > 0,
            "the flood ran: its requests and its gather saves were made"
        );
        assert_eq!(
            server_errors.load(Ordering::Relaxed),
            0,
            "the flood's requests were answered, not failed"
        );
        assert_eq!(
            beside_statuses, alone_statuses,
            "the quiet site answers each of its pages beside the flood as it does alone"
        );
        assert!(
            beside_hits >= alone_hits - 0.02,
            "the quiet site's hit rate beside the flood ({beside_hits:.3}) is within 2 points \
             of its rate alone ({alone_hits:.3})"
        );
        assert!(
            beside_latency <= alone_latency * 10 + Duration::from_millis(100),
            "the quiet site's median latency beside the flood ({beside_latency:?}) is within \
             ten times its median alone ({alone_latency:?}) plus 100 ms"
        );
    });
}

// =============================================================================
// (f) A single site is unchanged
// =============================================================================

/// A single site has no site budget: its requests count in the per IP
/// buckets as before and in no `site` key.
#[test]
fn a_single_site_has_no_site_budget() {
    run_test(async {
        let app = TestApp::with_rate_limits(|_| {}).await;
        let ip = client_ip(&app, "bg66a-single");
        for _ in 0..3 {
            let response = app
                .request(
                    Request::get("/user/login")
                        .header("x-forwarded-for", &ip)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            assert_ne!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        let limiter = app.state.rate_limiter();
        assert_eq!(limiter.get_count("page", &ip).await.unwrap(), 3);
        assert_eq!(
            limiter
                .get_count("site", &DEFAULT_TENANT_ID.to_string())
                .await
                .unwrap(),
            0,
            "a single site counts in no site budget"
        );
    });
}

/// Outside a site's scope the redirect cache keeps its whole capacity: 10,000
/// distinct paths are all cached, as before.
#[test]
fn a_single_site_keeps_the_whole_redirect_cache() {
    run_test(async {
        let cache = RedirectCache::new();
        let loads = AtomicUsize::new(0);
        let lookup = |path: String| {
            let cache = &cache;
            let loads = &loads;
            async move {
                cache
                    .find_or_load(&path, "en", || async {
                        loads.fetch_add(1, Ordering::Relaxed);
                        Ok(None)
                    })
                    .await
                    .unwrap();
            }
        };
        for n in 0..MAX_CACHE_ENTRIES {
            lookup(format!("/single/{n}")).await;
        }
        assert_eq!(loads.load(Ordering::Relaxed), MAX_CACHE_ENTRIES);
        loads.store(0, Ordering::Relaxed);
        for n in 0..MAX_CACHE_ENTRIES {
            lookup(format!("/single/{n}")).await;
        }
        assert_eq!(
            loads.load(Ordering::Relaxed),
            0,
            "every one of {MAX_CACHE_ENTRIES} paths stays cached for a single site"
        );
    });
}

/// Outside a site's scope the exact alias cache's shape keeps its whole
/// capacity too.
#[test]
fn a_single_site_keeps_the_whole_alias_cache() {
    run_test(async {
        let cache: SiteShareCache<String, u32> = SiteShareCache::new(
            trovato_kernel::middleware::EXACT_ALIAS_CAPACITY,
            Duration::from_secs(300),
        );
        let capacity = trovato_kernel::middleware::EXACT_ALIAS_CAPACITY;
        for n in 0..capacity as u32 {
            cache.insert((None, format!("/single/{n}")), n);
        }
        cache.run_pending_tasks();
        assert_eq!(
            cache.entry_count(),
            capacity,
            "a single site has no share to stop at"
        );
    });
}

/// A gather save on a single site rebuilds its one router, as before.
#[test]
fn a_single_site_gather_save_rebuilds_its_router() {
    run_test(async {
        let app = single_app();
        let s = suffix();
        let gather = routed_gather(
            &format!("bg66a_single_{s}"),
            &format!("/bg66a-single-{s}"),
            "S",
        );
        let registry = app.state.gather().clone();
        let id = gather.query_id.clone();
        defer_cleanup(move || async move {
            let _ = registry.delete_query(&id).await;
        });
        let builds = app.state.live_route_builds();
        let before = builds.snapshot().full;
        app.state
            .gather()
            .register_query(gather.clone())
            .await
            .expect("a single site gather");
        assert!(
            builds.snapshot().full > before,
            "a single site's gather save rebuilds its router"
        );
    });
}
