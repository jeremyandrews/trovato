#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `/llms.txt` served from config, and the front page in the sitemap as `/`.
//!
//! A site, and each site on a hosted install, holds its own `llms_txt` text.
//! The route answers it as `text/plain; charset=utf-8`, and answers 404 when
//! none is set, never an empty 200. A site never reads the network's text.
//! The sitemap lists the item `site_front_page` names once, as the base URL
//! with a trailing `/`, and never under `/item/<uuid>` or its alias.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::json;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateUrlAlias, SiteConfig, UrlAlias};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.b598-test.invalid";
const BASE_DOMAIN: &str = "b598-test.invalid";
const SITE_URL: &str = "http://network.b598-test.invalid";
const ITEM_TYPE: &str = "b598_llms_test";
const TYPE_SEED_LOCK: i64 = 0x_B598_0000_0001;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// One turn at the shared item type, across both copies of this target.
static TYPE_TURN: common::SiteLock = common::SiteLock::new("llms_txt_item_type");

/// One hosted app for the file.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                TestApp::with_config(|config| {
                    config.site_url = SITE_URL.to_string();
                    config.runtime.site_url = SITE_URL.to_string();
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                })
                .await
            })
        })
        .join()
        .expect("B598 test app init thread panicked")
    })
}

fn admin_context() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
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

/// How many running tests use the fixture type: the last one to finish
/// removes it.
static TYPE_USERS: tokio::sync::Mutex<usize> = tokio::sync::Mutex::const_new(0);

async fn ensure_item_type(app: &TestApp) {
    // The type goes when the last test of this process using it ends, which is the
    // wrong moment while the other copy still has tests on it: one copy at a time.
    TYPE_TURN.hold().await;
    let mut users = TYPE_USERS.lock().await;
    *users += 1;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let mut users = TYPE_USERS.lock().await;
        *users -= 1;
        if *users == 0 {
            let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(ITEM_TYPE)
                .execute(&db)
                .await;
        }
    });
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'B598 Test', 'Fixture type', true, 'Title', 'core', '{}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .execute(&mut *tx)
    .await
    .expect("seed item type");
    tx.commit().await.expect("commit type seed");
    app.state
        .content_types()
        .replace(
            ITEM_TYPE,
            "B598 Test",
            Some("Fixture type"),
            json!({ "fields": [] }),
        )
        .await
        .ok();
    drop(users);
}

/// A site made through the production service; every row a test put on it is
/// removed with it. Returns its host, id and machine name.
async fn seed_site(app: &TestApp, label: &str) -> (String, Uuid, String) {
    let owner_name = format!("b598_owner_{}", suffix());
    app.create_test_admin(
        &owner_name,
        "test-password-123",
        &format!("{owner_name}@example.com"),
    )
    .await;
    let owner: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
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
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM mail_outbox WHERE tenant_id = $1",
            "DELETE FROM plugin_queue WHERE tenant_id = $1",
            "DELETE FROM config_stage_association WHERE target_revision_id IN \
             (SELECT id FROM config_revision WHERE tenant_id = $1)",
            "DELETE FROM config_revision WHERE tenant_id = $1",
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
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&hostname).map(|t| t.id) != Some(tenant) {
        assert!(
            std::time::Instant::now() < deadline,
            "{hostname} never routed to {tenant}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    (hostname, tenant, machine_name)
}

/// `GET path` on `host`: status, content type and body.
async fn get(app: &TestApp, host: &str, path: &str) -> (StatusCode, String, String) {
    let request = Request::get(path)
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap();
    let response = app.request(request).await;
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    (
        status,
        content_type,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// A published item on `tenant`'s site.
async fn item_on(app: &TestApp, tenant: Uuid, title: &str) -> Uuid {
    tenant_scope::scope(scope_of(tenant), async {
        app.state
            .items()
            .create(
                CreateItem {
                    item_type: ITEM_TYPE.to_string(),
                    title: title.to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("B598 test".to_string()),
                },
                &admin_context(),
            )
            .await
            .expect("create item")
            .id
    })
    .await
}

/// A site holding its text answers it, and a second site answers its own.
#[test]
fn each_site_serves_its_own_llms_txt() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new("llms_txt");
        TURN.hold().await;
        let app = app();
        let (host_one, one, _) = seed_site(app, "b598-one").await;
        let (host_two, two, _) = seed_site(app, "b598-two").await;
        let m = suffix();
        let (text_one, text_two) = (format!("# One {m}\n> first\n"), format!("# Two {m}\n"));
        SiteConfig::set_for_tenant(&app.db, "llms_txt", json!(text_one), one)
            .await
            .unwrap();
        SiteConfig::set_for_tenant(&app.db, "llms_txt", json!(text_two), two)
            .await
            .unwrap();

        let (status, content_type, body) = get(app, &host_one, "/llms.txt").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(content_type, "text/plain; charset=utf-8");
        assert_eq!(body, text_one);
        let (status, _, body) = get(app, &host_two, "/llms.txt").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, text_two);
    });
}

/// With no text set the answer is 404, an empty text included, and a site
/// never serves the network's text.
#[test]
fn llms_txt_unset_is_a_404_and_a_site_never_reads_the_networks() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new("llms_txt");
        TURN.hold().await;
        let app = app();
        let (host, tenant, _) = seed_site(app, "b598-unset").await;
        // The network's own text, put back as found.
        let prior = SiteConfig::get(&app.db, "llms_txt").await.unwrap();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = match prior {
                Some(value) => SiteConfig::set(&db, "llms_txt", value).await,
                None => SiteConfig::delete(&db, "llms_txt").await.map(|_| ()),
            };
        });

        let (status, _, body) = get(app, &host, "/llms.txt").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(!body.contains("llms"), "{body}");

        // The network's text does not reach the site, and the network answers it.
        SiteConfig::set(&app.db, "llms_txt", json!("# Network\n"))
            .await
            .unwrap();
        let (status, content_type, body) = get(app, NETWORK_HOST, "/llms.txt").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(content_type, "text/plain; charset=utf-8");
        assert_eq!(body, "# Network\n");
        let (status, ..) = get(app, &host, "/llms.txt").await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "the site read the network's text"
        );

        // An empty text is unset.
        SiteConfig::set_for_tenant(&app.db, "llms_txt", json!(""), tenant)
            .await
            .unwrap();
        let (status, ..) = get(app, &host, "/llms.txt").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "an empty text answered 200");
    });
}

/// `config import --site` stores the text, `config export --site` writes it
/// back, and a second import changes nothing.
#[test]
fn llms_txt_round_trips_through_site_config() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new("llms_txt");
        TURN.hold().await;
        let app = app();
        let (host, tenant, name) = seed_site(app, "b598-cfg").await;
        let text = format!("# Config {}\n- [Home](/)\n", suffix());
        let dir = tempfile::tempdir().expect("config dir");
        std::fs::write(
            dir.path().join("variable.llms_txt.yml"),
            json!({ "key": "llms_txt", "value": text }).to_string(),
        )
        .unwrap();
        let storage = DirectConfigStorage::new(app.db.clone());
        let scope = tenant_scope::of_site(&app.db, &name).await.unwrap();
        let result = tenant_scope::scope(
            scope,
            config_yaml::import_config(&storage, &app.db, dir.path(), false),
        )
        .await
        .expect("import");
        assert_eq!((result.total(), result.skipped), (1, 0), "{result:?}");
        let (status, _, body) = get(app, &host, "/llms.txt").await;
        assert_eq!((status, body), (StatusCode::OK, text.clone()));

        let out = tempfile::tempdir().expect("export dir");
        let scope = tenant_scope::of_site(&app.db, &name).await.unwrap();
        tenant_scope::scope(
            scope,
            config_yaml::export_config(&storage, &app.db, out.path(), false),
        )
        .await
        .expect("export");
        assert!(out.path().join("variable.llms_txt.yml").exists());
        let scope = tenant_scope::of_site(&app.db, &name).await.unwrap();
        let again = tenant_scope::scope(
            scope,
            config_yaml::import_config(&storage, &app.db, out.path(), false),
        )
        .await
        .expect("reimport");
        assert_eq!(again.total(), 0, "{again:?}");
        let stored = SiteConfig::get_own_for_tenant(&app.db, "llms_txt", tenant)
            .await
            .unwrap();
        assert_eq!(stored, Some(json!(text)));
    });
}

/// The sitemap lists the front page once, as the base URL with `/`, and not
/// under its item path or its alias. `front` is the path the site's
/// `site_front_page` holds, made from the item's id and the alias.
async fn front_page_in_sitemap(label: &str, front: impl Fn(Uuid, &str) -> String) {
    let app = app();
    ensure_item_type(app).await;
    let (host, tenant, _) = seed_site(app, label).await;
    let m = suffix();
    let id = item_on(app, tenant, &format!("Front {m}")).await;
    let other = item_on(app, tenant, &format!("Other {m}")).await;
    // A date no other item has: 2023-11-14.
    sqlx::query("UPDATE item SET changed = 1700000000 WHERE id = $1")
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
    let alias = format!("/front-{m}");
    tenant_scope::scope(scope_of(tenant), async {
        UrlAlias::create(
            &app.db,
            CreateUrlAlias {
                source: format!("/item/{id}"),
                alias: alias.clone(),
                language: None,
                stage_id: Some(LIVE_STAGE_ID),
            },
        )
        .await
        .expect("create alias");
    })
    .await;
    SiteConfig::set_for_tenant(&app.db, "site_front_page", json!(front(id, &alias)), tenant)
        .await
        .unwrap();
    app.state.front_page().clear();

    let (status, _, body) = get(app, &host, "/sitemap-items-1.xml").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let home = body.matches(&format!("{host}/</loc>")).count();
    assert_eq!(home, 1, "the base URL with / appears once: {body}");
    assert!(
        !body.contains(&format!("/item/{id}")) && !body.contains(&alias),
        "the front page item is listed under its own path: {body}"
    );
    assert!(
        body.contains(&format!("/item/{other}")),
        "another item is still listed under its path: {body}"
    );
    // lastmod comes from the item's `changed`.
    let entry = body
        .split("<url>")
        .find(|e| e.contains(&format!("{host}/</loc>")))
        .expect("the front page entry");
    assert!(entry.contains("<lastmod>2023-11-14</lastmod>"), "{entry}");
}

#[test]
fn the_front_page_item_is_listed_as_the_base_url() {
    run_test(front_page_in_sitemap("b598-fp1", |id, _| {
        format!("/item/{id}")
    }));
}

#[test]
fn a_front_page_set_by_alias_is_listed_as_the_base_url() {
    run_test(front_page_in_sitemap("b598-fp2", |_, alias| {
        alias.to_string()
    }));
}

/// A front page path that carries a query string is still the front page.
#[test]
fn a_front_page_path_with_a_query_string_is_listed_as_the_base_url() {
    run_test(front_page_in_sitemap("b598-fp3", |id, _| {
        format!("/item/{id}?view=full")
    }));
}

#[test]
fn a_front_page_alias_with_a_query_string_is_listed_as_the_base_url() {
    run_test(front_page_in_sitemap("b598-fp4", |_, alias| {
        format!("{alias}?view=full")
    }));
}
