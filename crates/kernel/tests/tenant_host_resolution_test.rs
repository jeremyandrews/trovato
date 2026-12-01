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
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::{SiteConfig, Tenant, TenantDomain};

const NETWORK_HOST: &str = "network.tenant-host-test.invalid";
const BASE_DOMAIN: &str = "tenant-host-test.invalid";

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
            }))
        })
        .join()
        .expect("host-mode test app init thread panicked")
    })
}

/// Seed one blog hostname, reload the directory, and return it.
async fn seed_blog(app: &TestApp, label: &str) -> String {
    let hostname = format!("{label}-{}.{BASE_DOMAIN}", uuid::Uuid::now_v7().simple());
    let tenant = Tenant::create(&app.db, label, &hostname.replace(['.', '-'], "_"))
        .await
        .expect("create tenant");
    TenantDomain::create(&app.db, tenant.id, &hostname, true)
        .await
        .expect("create tenant_domain");
    app.state
        .tenant_domains()
        .reload_from_db(&app.db)
        .await
        .expect("reload tenant directory");

    // Cascades to the tenant_domain row too (its FK is ON DELETE CASCADE).
    let db = app.db.clone();
    let tenant_id = tenant.id;
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(tenant_id)
            .execute(&db)
            .await;
    });

    hostname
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
fn a_seeded_blog_hostname_resolves_and_reaches_the_route() {
    run_test(async {
        let app = host_app();
        let hostname = seed_blog(app, "resolves").await;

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
        let hostname = seed_blog(app, "removed").await;
        assert_eq!(metrics_status(app, Some(&hostname)).await, StatusCode::OK);

        sqlx::query("DELETE FROM tenant_domain WHERE hostname = $1")
            .bind(&hostname)
            .execute(&app.db)
            .await
            .expect("delete tenant_domain");
        app.state
            .tenant_domains()
            .reload_from_db(&app.db)
            .await
            .expect("reload tenant directory");

        assert_eq!(
            metrics_status(app, Some(&hostname)).await,
            StatusCode::NOT_FOUND
        );
    });
}

/// A blog's own setting that happens to start with `env:` is returned
/// literally, never resolved against the process environment: a per-blog
/// value is data an unprivileged blog owner typed in, not a network secret
/// reference, so `get_resolved_for_tenant` must not let it read anything
/// `OPENAI_API_KEY`-shaped out of the host process (`SiteConfig::
/// get_resolved_for_tenant`'s doc comment, BG4 part a).
#[test]
fn a_blogs_env_prefixed_setting_is_returned_literally() {
    run_test(async {
        let app = host_app();
        let hostname = seed_blog(app, "env-setting").await;
        let tenant_id: uuid::Uuid = sqlx::query_scalar(
            "SELECT t.id FROM tenant t JOIN tenant_domain td ON td.tenant_id = t.id \
             WHERE td.hostname = $1",
        )
        .bind(&hostname)
        .fetch_one(&app.db)
        .await
        .expect("tenant id for the seeded hostname");

        const KEY: &str = "bg4-part-a-env-prefixed-test-key";
        let literal_value = serde_json::json!("env:BG4_PART_A_SHOULD_NOT_RESOLVE");

        SiteConfig::set_for_tenant(&app.db, KEY, literal_value.clone(), tenant_id)
            .await
            .expect("set the blog's own setting");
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
            .expect("resolve the blog's own setting")
            .expect("the setting is present");

        assert_eq!(
            resolved, literal_value,
            "a blog's own env:-prefixed value must come back unresolved"
        );
    });
}

/// A browser asking for a host no blog claims gets the same bare `404` as a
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
fn blog_creation_refuses_reserved_names() {
    run_test(async {
        let app = host_app();
        let owner = uuid::Uuid::nil();
        use trovato_kernel::services::tenant_service::create_blog;

        let error = create_blog(&app.db, "W", "www", owner, Some(BASE_DOMAIN), None, None)
            .await
            .expect_err("www is reserved");
        assert!(error.to_string().contains("reserved"), "{error}");

        let error = create_blog(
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
        assert!(error.to_string().contains("network host"), "{error}");

        for (base, domain) in [
            (None, "localhost"),
            (None, NETWORK_HOST),
            (Some(BASE_DOMAIN), "admin"),
        ] {
            let error = create_blog(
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
            "SELECT count(*) FROM tenant WHERE machine_name IN ('www', 'network', 'bg4c-reserved-custom')",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(made, 0);
    });
}
