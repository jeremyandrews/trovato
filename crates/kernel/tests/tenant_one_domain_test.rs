#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The hosting network on one domain: `BASE_DOMAIN` and `NETWORK_HOST` are
//! both `trovato.site`. The network answers at the apex and each site at
//! `<site>.trovato.site`.
//!
//! Requires Postgres + Redis. Builds its own app, since it needs host
//! resolution and its own two settings.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::services::tenant_service::{add_domain, create_site};

const ONE_DOMAIN: &str = "trovato.site";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(TestApp::with_config(|config| {
                config.runtime.tenant_resolution = TenantResolution::Host;
                config.runtime.network_host = Some(ONE_DOMAIN.to_string());
                config.runtime.base_domain = Some(ONE_DOMAIN.to_string());
            }))
        })
        .join()
        .expect("one-domain test app init thread panicked")
    })
}

async fn metrics_status(app: &TestApp, host: &str) -> StatusCode {
    app.request(
        Request::get("/metrics")
            .header("host", host)
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .status()
}

async fn wait_for_route(app: &TestApp, hostname: &str, tenant: uuid::Uuid) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if app.state.tenant_domains().lookup(hostname).map(|t| t.id) == Some(tenant) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{hostname} never routed to {tenant}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Create the site `machine_name` under the one domain, with cleanup registered.
async fn seed_site(app: &TestApp, machine_name: &str) -> (String, uuid::Uuid) {
    // A site left by an aborted earlier run of this test would refuse the
    // name; remove only a tenant whose accounts are all this fixture's own.
    let _ = sqlx::query(
        "DELETE FROM tenant t WHERE t.machine_name = $1
         AND EXISTS (SELECT 1 FROM users u WHERE u.tenant_id = t.id)
         AND NOT EXISTS (SELECT 1 FROM users u WHERE u.tenant_id = t.id
                         AND u.name NOT LIKE 'one-domain-%')",
    )
    .bind(machine_name)
    .execute(&app.db)
    .await;
    let owner_name = format!(
        "one-domain-{}",
        &uuid::Uuid::now_v7().simple().to_string()[16..]
    );
    app.create_test_user(
        &owner_name,
        "test-password-123",
        &format!("{owner_name}@example.com"),
    )
    .await;
    let owner: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE tenant_id = $1 AND LOWER(name) = LOWER($2)")
            .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
            .bind(&owner_name)
            .fetch_one(&app.db)
            .await
            .expect("owner id");
    let owner_db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(owner)
            .execute(&owner_db)
            .await;
    });
    let created = create_site(
        &app.db,
        "Jib notes",
        machine_name,
        owner,
        Some(ONE_DOMAIN),
        Some(ONE_DOMAIN),
        None,
    )
    .await
    .expect("create site under the one domain");
    let tenant_id = created.tenant.id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(tenant_id)
            .execute(&db)
            .await;
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    (created.primary_domain.expect("a primary domain"), tenant_id)
}

#[test]
fn tenant_the_apex_serves_the_network() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("tenant_one_domain_test:tenant_the_apex_serves_the_network");
        TURN.hold().await;
        let app = app();
        assert_eq!(metrics_status(app, ONE_DOMAIN).await, StatusCode::OK);
        // The apex is the network's by the network host, with no domain row.
        assert!(app.state.tenant_domains().lookup(ONE_DOMAIN).is_none());
    });
}

#[test]
fn tenant_a_site_lives_at_its_machine_name_under_the_apex() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "tenant_one_domain_test:tenant_a_site_lives_at_its_machine_name_under_the_apex",
        );
        TURN.hold().await;
        let app = app();
        let (hostname, tenant) = seed_site(app, "jibnotes").await;
        assert_eq!(hostname, "jibnotes.trovato.site");
        wait_for_route(app, &hostname, tenant).await;
        assert_eq!(metrics_status(app, &hostname).await, StatusCode::OK);
        // A sibling nobody created is still unknown.
        assert_eq!(
            metrics_status(app, "nobody.trovato.site").await,
            StatusCode::NOT_FOUND
        );
    });
}

#[test]
fn tenant_a_site_cannot_take_the_apex_or_the_network_labels() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "tenant_one_domain_test:tenant_a_site_cannot_take_the_apex_or_the_network_labels",
        );
        TURN.hold().await;
        let app = app();
        seed_site(app, "guarded").await;
        for host in ["trovato.site", "www.trovato.site", "admin.trovato.site"] {
            let error = add_domain(&app.db, "guarded", host, Some(ONE_DOMAIN), Some(ONE_DOMAIN))
                .await
                .expect_err(host);
            assert!(
                error.to_string().contains("cannot be a domain"),
                "{host}: {error}"
            );
        }
    });
}

#[test]
fn tenant_a_custom_domain_on_or_under_the_one_domain_is_refused() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "tenant_one_domain_test:tenant_a_custom_domain_on_or_under_the_one_domain_is_refused",
        );
        TURN.hold().await;
        let app = app();
        let owner = uuid::Uuid::nil();
        for domain in ["trovato.site", "other.trovato.site", "a.b.trovato.site"] {
            let error = create_site(
                &app.db,
                "C",
                "one-domain-custom",
                owner,
                Some(ONE_DOMAIN),
                Some(ONE_DOMAIN),
                Some(domain),
            )
            .await
            .expect_err(domain);
            assert!(
                error.to_string().contains("custom domain"),
                "{domain}: {error}"
            );
        }
        let made: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM tenant WHERE machine_name = 'one-domain-custom'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(made, 0);
    });
}

#[test]
fn tenant_site_creation_refuses_the_network_labels() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "tenant_one_domain_test:tenant_site_creation_refuses_the_network_labels",
        );
        TURN.hold().await;
        let app = app();
        for label in ["www", "admin"] {
            let error = create_site(
                &app.db,
                "Reserved",
                label,
                uuid::Uuid::nil(),
                Some(ONE_DOMAIN),
                Some(ONE_DOMAIN),
                None,
            )
            .await
            .expect_err(label);
            assert!(error.to_string().contains("reserved"), "{label}: {error}");
        }
    });
}
