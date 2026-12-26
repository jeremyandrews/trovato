#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Host-based tenant resolution (BG4 part a), end to end.
//!
//! `/metrics` is the probe: it is not exempt from host resolution (unlike
//! `/health`), and a loopback caller with no forwarding header always gets a
//! deterministic `200` once past it, so whether a request reaches the route
//! handler at all is exactly what each case below is testing.
//!
//! Requires Postgres + Redis. Builds its own app, not the shared one (it
//! needs `TENANT_RESOLUTION_METHOD=host`, which the shared app does not use),
//! but only once for every test in this file, see `app_with_host_mode`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use trovato_kernel::middleware::{TenantDirectory, TenantResolution};
use trovato_kernel::models::SiteConfig;

const NETWORK_HOST: &str = "network.tenant-host-test.invalid";
const BASE_DOMAIN: &str = "tenant-host-test.invalid";
const DOMAIN_CHECK_SECRET: &str = "tenant-host-test-domain-check-secret-0123456789";

/// The one app every test in this file shares, see
/// `recovery_plugin_flow_test`'s identical `APP` for why one app, not one per
/// test: a second concurrently-built `AppState` races the first on plugin
/// migrations, and a wasmtime pooling allocator per app would add up fast.
static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn host_app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(TestApp::with_config(|config| {
                config.runtime.tenant_resolution = TenantResolution::Host;
                config.runtime.network_host = Some(NETWORK_HOST.to_string());
                config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                config.runtime.domain_check_secret = Some(DOMAIN_CHECK_SECRET.to_string());
            }))
        })
        .join()
        .expect("host-mode test app init thread panicked")
    })
}

/// Wait until the running directory routes `hostname` to `tenant` (or, with
/// `None`, to nothing), the way a request would see it: only through the
/// generation watcher a write's bump reaches, never a manual reload.
async fn wait_for_route(app: &TestApp, hostname: &str, tenant: Option<uuid::Uuid>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let routed = app.state.tenant_domains().lookup(hostname).map(|t| t.id);
        if routed == tenant {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{hostname} routed to {routed:?}, expected {tenant:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Create a site through the production service (the one `trovato site
/// create` calls), wait until the running directory routes its hostname to
/// it, and return `(hostname, tenant id)`. The site, its domains and its
/// owner are removed when the test ends.
async fn seed_site(app: &TestApp, label: &str) -> (String, uuid::Uuid) {
    seed_site_with(app, label, None).await
}

async fn seed_site_with(
    app: &TestApp,
    label: &str,
    custom_domain: Option<&str>,
) -> (String, uuid::Uuid) {
    let suffix = &uuid::Uuid::now_v7().simple().to_string()[16..];
    let machine_name = format!("{label}-{suffix}");
    let owner_name = format!("bg4c-owner-{suffix}");
    app.create_test_user(
        &owner_name,
        "test-password-123",
        &format!("{owner_name}@example.com"),
    )
    .await;
    let owner: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&owner_name)
        .fetch_one(&app.db)
        .await
        .expect("owner id");
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine_name,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        custom_domain,
    )
    .await
    .expect("create site");
    let tenant_id = created.tenant.id;

    // Cascades to the tenant_domain and user_tenant rows too.
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(tenant_id)
            .execute(&db)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(owner)
            .execute(&db)
            .await;
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });

    let hostname = created
        .primary_domain
        .expect("a primary domain under BASE_DOMAIN");
    wait_for_route(app, &hostname, Some(tenant_id)).await;
    if let Some(custom) = custom_domain {
        wait_for_route(app, custom, Some(tenant_id)).await;
    }
    (hostname, tenant_id)
}

async fn metrics_status(app: &TestApp, host: Option<&str>) -> StatusCode {
    let mut builder = Request::get("/metrics");
    if let Some(host) = host {
        builder = builder.header("host", host);
    }
    app.request(builder.body(Body::empty()).unwrap())
        .await
        .status()
}

#[test]
fn unknown_host_is_refused_before_the_route_runs() {
    run_test(async {
        let app = host_app();
        assert_eq!(
            metrics_status(app, Some("nobody-routes-here.invalid")).await,
            StatusCode::NOT_FOUND
        );
    });
}

#[test]
fn a_missing_host_header_is_refused_too() {
    run_test(async {
        let app = host_app();
        assert_eq!(metrics_status(app, None).await, StatusCode::NOT_FOUND);
    });
}

#[test]
fn the_configured_network_host_is_exempt_from_the_lookup() {
    run_test(async {
        let app = host_app();
        // No tenant_domain row for NETWORK_HOST at all, it still gets through.
        assert_eq!(
            metrics_status(app, Some(NETWORK_HOST)).await,
            StatusCode::OK
        );
    });
}

#[test]
fn a_seeded_site_hostname_resolves_and_reaches_the_route() {
    run_test(async {
        let app = host_app();
        let (hostname, _) = seed_site(app, "resolves").await;

        assert_eq!(metrics_status(app, Some(&hostname)).await, StatusCode::OK);

        // Uppercase and a trailing dot and an explicit port all normalise to
        // the same stored (lowercase, bare) hostname.
        assert_eq!(
            metrics_status(app, Some(&format!("{}.", hostname.to_ascii_uppercase()))).await,
            StatusCode::OK
        );
        assert_eq!(
            metrics_status(app, Some(&format!("{hostname}:8443"))).await,
            StatusCode::OK
        );
    });
}

#[test]
fn removing_a_domain_and_bumping_the_generation_closes_it_again() {
    run_test(async {
        let app = host_app();
        let (hostname, _) = seed_site(app, "removed").await;
        assert_eq!(metrics_status(app, Some(&hostname)).await, StatusCode::OK);

        sqlx::query("DELETE FROM tenant_domain WHERE hostname = $1")
            .bind(&hostname)
            .execute(&app.db)
            .await
            .expect("delete tenant_domain");
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
        wait_for_route(app, &hostname, None).await;

        assert_eq!(
            metrics_status(app, Some(&hostname)).await,
            StatusCode::NOT_FOUND
        );
    });
}

/// A site's own setting that happens to start with `env:` is returned
/// literally, never resolved against the process environment: a per-site
/// value is data an unprivileged site owner typed in, not a network secret
/// reference, so `get_resolved_for_tenant` must not let it read anything
/// `OPENAI_API_KEY`-shaped out of the host process (`SiteConfig::
/// get_resolved_for_tenant`'s doc comment, BG4 part a).
#[test]
fn a_sites_env_prefixed_setting_is_returned_literally() {
    run_test(async {
        let app = host_app();
        let (_, tenant_id) = seed_site(app, "env-setting").await;

        const KEY: &str = "bg4-part-a-env-prefixed-test-key";
        let literal_value = serde_json::json!("env:BG4_PART_A_SHOULD_NOT_RESOLVE");

        SiteConfig::set_for_tenant(&app.db, KEY, literal_value.clone(), tenant_id)
            .await
            .expect("set the site's own setting");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM site_config WHERE tenant_id = $1 AND key = $2")
                .bind(tenant_id)
                .bind(KEY)
                .execute(&db)
                .await;
        });

        let resolved = SiteConfig::get_resolved_for_tenant(&app.db, KEY, tenant_id)
            .await
            .expect("resolve the site's own setting")
            .expect("the setting is present");

        assert_eq!(
            resolved, literal_value,
            "a site's own env:-prefixed value must come back unresolved"
        );
    });
}

/// A browser asking for a host no site claims gets the same bare `404` as a
/// script: never the network site's themed error page, with its name, menus
/// and the viewer's session, drawn on a hostname it does not own.
#[test]
fn an_unknown_host_gets_a_bare_404_even_for_a_browser() {
    run_test(async {
        let app = host_app();
        let response = app
            .request(
                Request::get("/")
                    .header("host", "nobody-routes-here.invalid")
                    .header("accept", "text/html,application/xhtml+xml")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"not found");
    });
}

/// Only the certificate check itself is exempt from host resolution, not
/// everything under `/_tenant/`.
#[test]
fn only_the_domain_check_path_is_exempt() {
    run_test(async {
        let app = host_app();
        let response = app
            .request(
                Request::get("/_tenant/anything-else")
                    .header("host", "nobody-routes-here.invalid")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"not found");
    });
}

/// A reserved machine name, a primary domain equal to the network host, and
/// a reserved custom domain are refused before anything is written, whether
/// or not `BASE_DOMAIN` is set.
#[test]
fn site_creation_refuses_reserved_names() {
    run_test(async {
        let app = host_app();
        let owner = uuid::Uuid::nil();
        use trovato_kernel::services::tenant_service::create_site;

        // `_` cannot be in a public DNS label, so it cannot name a hostname.
        let error = create_site(
            &app.db,
            "U",
            "has_underscore",
            owner,
            Some(BASE_DOMAIN),
            None,
            None,
        )
        .await
        .expect_err("an underscore cannot be in the site's hostname");
        assert!(error.to_string().contains("may not contain `_`"), "{error}");

        let error = create_site(&app.db, "W", "www", owner, Some(BASE_DOMAIN), None, None)
            .await
            .expect_err("www is reserved");
        assert!(error.to_string().contains("reserved"), "{error}");

        let error = create_site(
            &app.db,
            "N",
            "network",
            owner,
            Some(BASE_DOMAIN),
            Some(NETWORK_HOST),
            None,
        )
        .await
        .expect_err("network.{base} is the network host here");
        assert!(
            error.to_string().contains("main site's host name"),
            "{error}"
        );

        for (base, domain) in [
            (None, "localhost"),
            (None, NETWORK_HOST),
            (Some(BASE_DOMAIN), "admin"),
        ] {
            let error = create_site(
                &app.db,
                "C",
                "bg4c-reserved-custom",
                owner,
                base,
                Some(NETWORK_HOST),
                Some(domain),
            )
            .await
            .expect_err("a reserved custom domain");
            assert!(error.to_string().contains("custom domain"), "{error}");
        }

        let made: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM tenant WHERE machine_name IN \
             ('www', 'network', 'bg4c-reserved-custom', 'has_underscore')",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(made, 0);
    });
}

async fn bare_404(response: axum::response::Response) {
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"not found");
}

/// An unknown host is refused before any credential is looked at: a bearer
/// token that is no one's still gets the bare `404`, never a `401` (or the
/// themed login page a browser would be shown for one).
#[test]
fn an_unknown_host_is_refused_before_credentials_are_checked() {
    run_test(async {
        let app = host_app();
        let response = app
            .request(
                Request::get("/")
                    .header("host", "nobody-routes-here.invalid")
                    .header("accept", "text/html")
                    .header("authorization", "Bearer not-anybodys-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        bare_404(response).await;
    });
}

/// Only a read of an exempt path skips host resolution: another method on
/// `/health` from an unknown host gets the bare `404`, not a themed `405`.
#[test]
fn another_method_on_an_exempt_path_is_resolved_like_any_request() {
    run_test(async {
        let app = host_app();
        let response = app
            .request(
                Request::post("/health")
                    .header("host", "nobody-routes-here.invalid")
                    .header("accept", "text/html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        bare_404(response).await;
    });
}

async fn domain_allowed(app: &TestApp, domain: &str, headers: &[(&str, &str)]) -> StatusCode {
    let mut request = Request::get(format!("/_tenant/domain-allowed?domain={domain}"))
        .header("host", "proxy-asks-from-anywhere.invalid");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    app.request(request.body(Body::empty()).unwrap())
        .await
        .status()
}

/// The certificate check end to end, through the same middleware as
/// production: a registered custom domain is allowed for the proxy on the
/// same host and for a remote proxy with the secret, refused for a remote
/// caller without it, and a subdomain of the base domain (already covered by
/// the wildcard certificate) and an unknown domain are always refused.
#[test]
fn the_domain_check_answers_operators_only() {
    run_test(async {
        let app = host_app();
        let custom = format!(
            "site-{}.custom-domain-test.invalid",
            &uuid::Uuid::now_v7().simple().to_string()[16..]
        );
        let (primary, _) = seed_site_with(app, "domain-check", Some(&custom)).await;
        let bearer = format!("Bearer {DOMAIN_CHECK_SECRET}");
        let remote = ("x-forwarded-for", "203.0.113.9");

        // The proxy on the same host.
        assert_eq!(domain_allowed(app, &custom, &[]).await, StatusCode::OK);
        // A remote proxy with the secret.
        assert_eq!(
            domain_allowed(app, &custom, &[remote, ("authorization", bearer.as_str())]).await,
            StatusCode::OK
        );
        // A remote caller without it, or with a wrong one.
        assert_eq!(
            domain_allowed(app, &custom, &[remote]).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            domain_allowed(app, &custom, &[remote, ("authorization", "Bearer wrong")]).await,
            StatusCode::NOT_FOUND
        );
        // Covered by the wildcard, or nobody's: never.
        assert_eq!(
            domain_allowed(app, &primary, &[]).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            domain_allowed(app, "nobody-routes-here.invalid", &[]).await,
            StatusCode::NOT_FOUND
        );
    });
}

/// The timed refresh converges on what the table holds with no bump at all,
/// which is what covers a bump missed at startup or a reload that failed.
#[test]
fn the_directory_refreshes_without_a_bump() {
    run_test(async {
        let app = host_app();
        let (_, tenant_id) = seed_site(app, "refresh").await;
        let directory = std::sync::Arc::new(trovato_kernel::middleware::TenantDirectory::default());
        directory
            .clone()
            .spawn_refresh(app.db.clone(), std::time::Duration::from_millis(100));

        let extra = format!(
            "extra-{}.refresh-test.invalid",
            &uuid::Uuid::now_v7().simple().to_string()[16..]
        );
        sqlx::query(
            "INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created) \
             VALUES (gen_random_uuid(), $1, $2, FALSE, 0)",
        )
        .bind(tenant_id)
        .bind(&extra)
        .execute(&app.db)
        .await
        .unwrap();

        let wait = |want: bool| {
            let directory = directory.clone();
            let extra = extra.clone();
            async move {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while directory.contains(&extra) != want {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "{extra} routed != {want}"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        };
        wait(true).await;
        assert_eq!(directory.lookup(&extra).map(|t| t.id), Some(tenant_id));

        sqlx::query("DELETE FROM tenant_domain WHERE hostname = $1")
            .bind(&extra)
            .execute(&app.db)
            .await
            .unwrap();
        wait(false).await;
    });
}

/// Reloads run one at a time. Of two at once the one that read first could
/// publish last, and a domain added between them was not routed.
#[test]
fn an_older_reload_does_not_take_a_new_domain_out_again() {
    run_test(async {
        let app = host_app();
        let (_, tenant) = seed_site(app, "reloads").await;
        let directory = std::sync::Arc::new(TenantDirectory::default());

        // The older reload reads the domains on this pool's fresh connection
        // and is held where it takes that connection up again.
        let (held, release) = (
            std::sync::Arc::new(tokio::sync::Notify::new()),
            std::sync::Arc::new(tokio::sync::Notify::new()),
        );
        let hold = (held.clone(), release.clone());
        let options = (*app.db.connect_options()).clone();
        let slow = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .before_acquire(move |_, _| {
                let (held, release) = hold.clone();
                Box::pin(async move {
                    held.notify_one();
                    release.notified().await;
                    // Every later statement goes straight through.
                    release.notify_one();
                    Ok(true)
                })
            })
            .connect_lazy_with(options);
        let older = tokio::spawn({
            let (directory, slow) = (directory.clone(), slow.clone());
            async move { directory.reload_from_db(&slow).await }
        });
        held.notified().await;

        // Goes with its site, which `seed_site` removes.
        let host = format!("late-{}.{BASE_DOMAIN}", uuid::Uuid::now_v7().simple());
        sqlx::query("INSERT INTO tenant_domain (tenant_id, hostname) VALUES ($1, $2)")
            .bind(tenant)
            .bind(&host)
            .execute(&app.db)
            .await
            .expect("add a domain");
        let mut newer = tokio::spawn({
            let directory = directory.clone();
            async move { directory.reload_from_db(&app.db).await }
        });
        // One that does not wait its turn is done by now; one that does is
        // still waiting, and either way the older goes on.
        let early = tokio::time::timeout(std::time::Duration::from_secs(1), &mut newer).await;
        release.notify_one();
        older.await.expect("join").expect("the older reload");
        if early.is_err() {
            newer.await.expect("join").expect("the newer reload");
        }
        slow.close().await;
        assert_eq!(directory.lookup(&host).map(|site| site.id), Some(tenant));
    });
}
