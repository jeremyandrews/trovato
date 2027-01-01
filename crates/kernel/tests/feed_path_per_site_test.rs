#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BG55: feed paths are unique per site, not per install.
//!
//! In `host` mode the live routes serve each site its own gathers beside the
//! catalogue's (`routes::live`), so two sites' feeds on one path never meet.
//! The checks run before a gather is saved, through the admin form and
//! `trovato config import`, compare by the same audiences:
//!
//! - two sites, the main site one of them, may each declare one feed path (and so
//!   one derived Atom path), and each serves its own feed there; no other site's
//!   gather is compared with, or named;
//! - a second gather on one site declaring that path is refused, naming the
//!   first;
//! - a catalogue gather is served on every site that has not changed it, so a
//!   site's own gather is refused on its path;
//! - outside `host` mode every gather of the one site is compared with every
//!   other, as before.
//!
//! Every path carries a per-test prefix: the gathers live in the shared
//! database, which every other test binary also loads.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::shared_type::SharedContentType;
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::{self as config_yaml, ConfigImportFailed};
use trovato_kernel::gather::GatherQuery;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg55-test.invalid";
const BASE_DOMAIN: &str = "bg55-test.invalid";
const ITEM_TYPE: &str = "bg55_feed_path_test";
const PASSWORD: &str = "test-password-123";

static HOST_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// A `host` mode app serving the gathers' own routes and feeds, as `main.rs`
/// does.
fn host_app() -> &'static TestApp {
    HOST_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                TestApp::for_site(|config| {
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                })
                .await
            })
        })
        .join()
        .expect("BG55 host app init thread panicked")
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

fn admin_context() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// The fixture item type. A test takes it before any site is seeded, so that
/// it is given back after their items are gone.
static FIXTURE_TYPE: SharedContentType =
    SharedContentType::shared_type_named(ITEM_TYPE, "BG55 Test");

/// [`FIXTURE_TYPE`] for the length of the calling test.
async fn ensure_item_type(app: &TestApp) {
    FIXTURE_TYPE.use_type_until_cleanup(app).await;
}

/// A site made through the production service, with its own domain when
/// `host_mode`; every row a test put on it is removed with it. Returns its
/// host (empty outside `host` mode), id and machine name.
async fn seed_site(
    app: &TestApp,
    label: &str,
    owner: Uuid,
    host_mode: bool,
) -> (String, Uuid, String) {
    let machine_name = format!("{label}-{}", suffix());
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine_name,
        owner,
        host_mode.then_some(BASE_DOMAIN),
        host_mode.then_some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM config_stage_association WHERE target_revision_id IN \
             (SELECT id FROM config_revision WHERE tenant_id = $1)",
            "DELETE FROM config_revision WHERE tenant_id = $1",
            "DELETE FROM site_gather_query WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM item_embed_status WHERE item_id IN (SELECT id FROM item WHERE tenant_id = $1)",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM redirect WHERE tenant_id = $1",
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
    if !host_mode {
        return (String::new(), tenant, machine_name);
    }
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

/// A network administrator, removed afterwards: the id and name.
async fn network_admin(app: &TestApp) -> (Uuid, String) {
    let name = format!("bg55_admin_{}", suffix());
    app.create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .expect("admin id");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    (id, name)
}

/// The session cookies of `name` signed in on `host` (none for the
/// unscoped single site app).
async fn login_as(app: &TestApp, host: Option<&str>, name: &str) -> String {
    if let Some(host) = host {
        app.put_account_on_host(name, host).await;
    }
    app.state.lockout().clear_all(name).await.ok();
    let ip = common::test_ip_for(name);
    app.state.rate_limiter().reset("login", &ip).await.ok();
    let mut request = Request::post("/user/login/json")
        .header("content-type", "application/json")
        .header("x-forwarded-for", &ip);
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request(
            request
                .body(Body::from(
                    json!({ "username": name, "password": PASSWORD }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "login on {host:?}");
    extract_cookies(&response)
}

async fn body_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `GET path` on `host` signed in with `cookies`.
async fn get(app: &TestApp, host: Option<&str>, cookies: &str, path: &str) -> (StatusCode, String) {
    let mut request = Request::get(path).header("x-forwarded-for", common::test_ip_for("bg55"));
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request_with_cookies(request.body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, body_of(response).await)
}

/// Post the gather editor on `host`: create `query` when `create`, else save
/// it. The status and the body.
async fn post_editor(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    query: &GatherQuery,
    create: bool,
) -> (StatusCode, String) {
    let id = &query.query_id;
    let (form_path, action) = if create {
        (
            "/admin/gather/create".to_string(),
            "/admin/gather/create".to_string(),
        )
    } else {
        (
            format!("/admin/gather/{id}/edit"),
            format!("/admin/gather/{id}/save"),
        )
    };
    let (status, form) = get(app, host, cookies, &form_path).await;
    assert_eq!(status, StatusCode::OK, "{form_path} on {host:?}: {form}");
    let body = format!(
        "{}&query_id={}&label={}&description=&definition_json={}&display_json={}",
        common::form_fields(&form, "gather-form"),
        urlencoding::encode(id),
        urlencoding::encode(&query.label),
        urlencoding::encode(&serde_json::to_string(&query.definition).unwrap()),
        urlencoding::encode(&serde_json::to_string(&query.display).unwrap()),
    );
    let mut request = Request::post(action.as_str())
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header("x-forwarded-for", common::test_ip_for("bg55"));
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request_with_cookies(request.body(Body::from(body)).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, body_of(response).await)
}

/// Whether the refusal page names `text`, as written or HTML escaped.
fn names(page: &str, text: &str) -> bool {
    page.contains(text)
        || page.contains(&text.replace('/', "&#x2F;"))
        || page.contains(&text.replace('\'', "&#x27;").replace('/', "&#x2F;"))
}

/// A gather over the fixture type, newest first, with a feed at `feed`
/// titled `title`.
fn listing(query_id: &str, title: &str, feed: &str) -> GatherQuery {
    serde_json::from_value(json!({
        "query_id": query_id,
        "label": title,
        "description": null,
        "definition": {
            "base_table": "item",
            "item_type": ITEM_TYPE,
            "sorts": [{ "field": "created", "direction": "desc" }],
        },
        "display": {
            "items_per_page": 50,
            "feed": { "path": feed, "title": title, "items": 50 },
        },
        "plugin": "core",
    }))
    .expect("gather definition")
}

/// Remove the gather `query_id` when the test ends, whichever site's it is, and
/// the catalogue's (stored by an import or not), and the registry's copies.
fn delete_gather_later(app: &TestApp, query_id: &str) {
    let gather = app.state.gather().clone();
    let pool = app.db.clone();
    let query_id = query_id.to_string();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM site_gather_query WHERE query_id = $1")
            .bind(&query_id)
            .execute(&pool)
            .await;
        let _ = trovato_kernel::gather::store::unship(&pool, &query_id).await;
        let _ = gather.reload_from_db().await;
    });
}

/// The feed path of the gather `query_id` of `tenant`'s own, if it has one.
async fn own_path(app: &TestApp, tenant: Uuid, query_id: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT display->'feed'->>'path' FROM site_gather_query \
         WHERE tenant_id = $1 AND query_id = $2",
    )
    .bind(tenant)
    .bind(query_id)
    .fetch_optional(&app.db)
    .await
    .expect("the site's gathers")
}

/// A published item titled `title` on `tenant`'s site.
async fn item_on(app: &TestApp, tenant: Uuid, title: &str, author: Uuid) {
    // Content names an author of its own site.
    let author = app.account_on(tenant, author).await;
    tenant_scope::scope(scope_of(tenant), async {
        app.state
            .items()
            .create(
                CreateItem {
                    item_type: ITEM_TYPE.to_string(),
                    title: title.to_string(),
                    author_id: author,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("BG55 test".to_string()),
                },
                &admin_context(),
            )
            .await
            .expect("create item")
    })
    .await;
}

/// A config directory holding `queries`, one file each.
fn config_dir(queries: &[&GatherQuery]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("config dir");
    for query in queries {
        let yaml = serde_yml::to_string(&serde_json::to_value(query).unwrap()).unwrap();
        std::fs::write(
            dir.path()
                .join(format!("gather_query.{}.yml", query.query_id)),
            yaml,
        )
        .expect("config file");
    }
    dir
}

/// `trovato config import <dir> [--site <machine_name>] [--dry-run]`, with
/// the storage told the install's mode as the command line tells it.
async fn import(
    app: &TestApp,
    site: Option<&str>,
    dir: &std::path::Path,
    dry_run: bool,
) -> anyhow::Result<config_yaml::ConfigOpResult> {
    let host_mode = matches!(
        app.state.runtime().tenant_resolution,
        TenantResolution::Host
    );
    let storage = DirectConfigStorage::new(app.db.clone()).with_host_mode(host_mode);
    match site {
        Some(site) => {
            let scope = tenant_scope::of_site(&app.db, site)
                .await
                .expect("the site's scope");
            tenant_scope::scope(
                scope,
                config_yaml::import_config(&storage, &app.db, dir, dry_run),
            )
            .await
        }
        None => config_yaml::import_config(&storage, &app.db, dir, dry_run).await,
    }
}

/// The failure messages of a refused import.
fn refusals(result: anyhow::Result<config_yaml::ConfigOpResult>) -> Vec<String> {
    match result {
        Ok(done) => panic!("the import must be refused, it imported {done:?}"),
        Err(e) => {
            let failed = e
                .downcast_ref::<ConfigImportFailed>()
                .unwrap_or_else(|| panic!("not a refusal: {e:#}"));
            assert_eq!(failed.imported_total(), 0, "nothing written");
            failed.failures.iter().map(|f| f.error.clone()).collect()
        }
    }
}

async fn stored(app: &TestApp, query_id: &str) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM site_gather_query WHERE query_id = $1")
        .bind(query_id)
        .fetch_one(&app.db)
        .await
        .unwrap()
        > 0
}

/// `config import --site one` and `--site two` of two gathers on one feed
/// path both import, dry run and real; each site serves its own feed, RSS and
/// Atom, and the network host neither. A second gather on site one on that
/// path, or on its Atom path, is refused naming the first.
#[test]
fn two_sites_import_one_feed_path_and_each_serves_its_own() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, admin_name) = network_admin(app).await;
        let (host_one, one, name_one) = seed_site(app, "bg55-io", admin, true).await;
        let (host_two, two, name_two) = seed_site(app, "bg55-it", admin, true).await;
        let s = suffix();
        let rss = format!("/bg55{s}/rss.xml");
        let atom = format!("/bg55{s}/rss.atom");
        let (mark_one, mark_two) = (format!("bg55one{s}"), format!("bg55two{s}"));
        item_on(app, one, &mark_one, admin).await;
        item_on(app, two, &mark_two, admin).await;

        let first = listing(&format!("bg55_imp_one_{s}"), &format!("One {s}"), &rss);
        let second = listing(&format!("bg55_imp_two_{s}"), &format!("Two {s}"), &rss);
        delete_gather_later(app, &first.query_id);
        delete_gather_later(app, &second.query_id);

        let dir_one = config_dir(&[&first]);
        import(app, Some(&name_one), dir_one.path(), true)
            .await
            .expect("dry run into site one");
        import(app, Some(&name_one), dir_one.path(), false)
            .await
            .expect("import into site one");
        let dir_two = config_dir(&[&second]);
        import(app, Some(&name_two), dir_two.path(), true)
            .await
            .expect("dry run into site two, same feed path");
        import(app, Some(&name_two), dir_two.path(), false)
            .await
            .expect("import into site two, same feed path");
        app.state.gather().reload_from_db().await.expect("reload");

        let cookies_one = login_as(app, Some(&host_one), &admin_name).await;
        let cookies_two = login_as(app, Some(&host_two), &admin_name).await;
        let cookies_net = login_as(app, Some(NETWORK_HOST), &admin_name).await;
        let mut failures = Vec::new();
        for path in [&rss, &atom] {
            for (host, cookies, title, mine, theirs) in [
                (&host_one, &cookies_one, &first.label, &mark_one, &mark_two),
                (&host_two, &cookies_two, &second.label, &mark_two, &mark_one),
            ] {
                let (status, body) = get(app, Some(host), cookies, path).await;
                if status != StatusCode::OK
                    || !body.contains(title.as_str())
                    || !body.contains(mine.as_str())
                    || body.contains(theirs.as_str())
                {
                    failures.push(format!(
                        "{path} on {host}: {status}, title {}, own item {}, other's item {}",
                        body.contains(title.as_str()),
                        body.contains(mine.as_str()),
                        body.contains(theirs.as_str())
                    ));
                }
            }
            let (status, _) = get(app, Some(NETWORK_HOST), &cookies_net, path).await;
            if status != StatusCode::NOT_FOUND {
                failures.push(format!("{path} on the network host: {status}"));
            }
        }

        // One site, one path: the RSS path and the Atom path it derives.
        for (n, path, clashing) in [
            (0, rss.clone(), rss.clone()),
            (1, format!("/bg55{s}/rss"), atom.clone()),
        ] {
            let third = listing(&format!("bg55_imp_three{n}_{s}"), "Three", &path);
            delete_gather_later(app, &third.query_id);
            let dir = config_dir(&[&third]);
            for dry_run in [true, false] {
                let errors = refusals(import(app, Some(&name_one), dir.path(), dry_run).await);
                if !errors
                    .iter()
                    .any(|e| e.contains(&first.query_id) && e.contains(&clashing))
                {
                    failures.push(format!(
                        "{path} into site one (dry run {dry_run}) names {} {clashing}: {errors:?}",
                        first.query_id
                    ));
                }
            }
            if stored(app, &third.query_id).await {
                failures.push(format!("{path}: the refused gather was stored"));
            }
            // The same path on site two's own Atom derivation is site two's.
            if n == 1 {
                let fourth = listing(&format!("bg55_imp_four_{s}"), "Four", &path);
                delete_gather_later(app, &fourth.query_id);
                let dir = config_dir(&[&fourth]);
                let errors = refusals(import(app, Some(&name_two), dir.path(), false).await);
                if !errors.iter().any(|e| e.contains(&second.query_id)) {
                    failures.push(format!("{path} into site two names its own: {errors:?}"));
                }
                if errors.iter().any(|e| e.contains(&first.query_id)) {
                    failures.push(format!("{path} into site two names site one's: {errors:?}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// The same pair saved through the admin gather form on each site's host:
/// both saved, and each site serves its own; a second gather on site one on
/// that path, or its Atom path, is refused naming the first;
/// site two may take the path site one derives its Atom path from.
#[test]
fn two_sites_save_one_feed_path_through_the_form() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, admin_name) = network_admin(app).await;
        let (host_one, one, _) = seed_site(app, "bg55-fo", admin, true).await;
        let (host_two, two, _) = seed_site(app, "bg55-ft", admin, true).await;
        let s = suffix();
        let rss = format!("/bg55{s}/rss.xml");
        let atom = format!("/bg55{s}/rss.atom");
        let (mark_one, mark_two) = (format!("bg55fone{s}"), format!("bg55ftwo{s}"));
        item_on(app, one, &mark_one, admin).await;
        item_on(app, two, &mark_two, admin).await;
        let cookies_one = login_as(app, Some(&host_one), &admin_name).await;
        let cookies_two = login_as(app, Some(&host_two), &admin_name).await;

        let first = listing(&format!("bg55_form_one_{s}"), &format!("One {s}"), &rss);
        let second = listing(&format!("bg55_form_two_{s}"), &format!("Two {s}"), &rss);
        delete_gather_later(app, &first.query_id);
        delete_gather_later(app, &second.query_id);
        let (status, page) = post_editor(app, Some(&host_one), &cookies_one, &first, true).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "site one's gather: {page}");
        let (status, page) = post_editor(app, Some(&host_two), &cookies_two, &second, true).await;
        assert_eq!(
            status,
            StatusCode::SEE_OTHER,
            "site two's gather on the same path: {page}"
        );
        // Saved again, as an edit: still its own site's alone.
        let (status, page) = post_editor(app, Some(&host_two), &cookies_two, &second, false).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "saved again: {page}");

        let mut failures = Vec::new();
        for (who, id, site) in [
            ("one", &first.query_id, one),
            ("two", &second.query_id, two),
        ] {
            if own_path(app, site, id).await.as_deref() != Some(rss.as_str()) {
                failures.push(format!("site {who}'s gather is not its own"));
            }
        }
        for path in [&rss, &atom] {
            for (host, cookies, title, mine, theirs) in [
                (&host_one, &cookies_one, &first.label, &mark_one, &mark_two),
                (&host_two, &cookies_two, &second.label, &mark_two, &mark_one),
            ] {
                let (status, body) = get(app, Some(host), cookies, path).await;
                if status != StatusCode::OK
                    || !body.contains(title.as_str())
                    || !body.contains(mine.as_str())
                    || body.contains(theirs.as_str())
                {
                    failures.push(format!("{path} on {host}: {status}"));
                }
            }
        }

        for (n, path, clashing) in [
            (0, rss.clone(), rss.clone()),
            (1, format!("/bg55{s}/rss"), atom.clone()),
        ] {
            let third = listing(&format!("bg55_form_three{n}_{s}"), "Three", &path);
            delete_gather_later(app, &third.query_id);
            let (status, page) =
                post_editor(app, Some(&host_one), &cookies_one, &third, true).await;
            if status == StatusCode::SEE_OTHER
                || !names(&page, &first.query_id)
                || !names(&page, &clashing)
            {
                failures.push(format!(
                    "{path} on site one: {status}, names {}: {}, {clashing}: {}",
                    first.query_id,
                    names(&page, &first.query_id),
                    names(&page, &clashing)
                ));
            }
            if stored(app, &third.query_id).await {
                failures.push(format!("{path}: the refused gather was stored"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// The main site is a site like any other: a gather of its own may declare a path
/// site one's own gather holds, through the form on the network host and through
/// an import without `--site`. What the catalogue holds every site serves: a
/// site's own gather on such a gather's path is refused, through its host's form
/// and `config import --site`.
#[test]
fn a_sites_own_gather_meets_the_catalogues_and_not_the_main_sites() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, admin_name) = network_admin(app).await;
        let (host_one, one, name_one) = seed_site(app, "bg55-so", admin, true).await;
        let s = suffix();
        let own_rss = format!("/bg55{s}/own.xml");
        let shipped_rss = format!("/bg55{s}/shipped.xml");
        let cookies_one = login_as(app, Some(&host_one), &admin_name).await;
        let cookies_net = login_as(app, Some(NETWORK_HOST), &admin_name).await;

        let own = listing(&format!("bg55_own_{s}"), "Own", &own_rss);
        delete_gather_later(app, &own.query_id);
        tenant_scope::scope(
            scope_of(one),
            app.state.gather().register_query(own.clone()),
        )
        .await
        .expect("site one's own gather");
        let shipped = listing(&format!("bg55_shipped_{s}"), "Shipped", &shipped_rss);
        delete_gather_later(app, &shipped.query_id);
        app.state
            .gather()
            .ship_query(shipped.clone())
            .await
            .expect("a shipped gather");

        let mut failures = Vec::new();
        // The main site's own on site one's path, by the form and by an import.
        let by_form = listing(&format!("bg55_main_form_{s}"), "Main", &own_rss);
        delete_gather_later(app, &by_form.query_id);
        let (status, page) =
            post_editor(app, Some(NETWORK_HOST), &cookies_net, &by_form, true).await;
        if status != StatusCode::SEE_OTHER || names(&page, &own.query_id) {
            failures.push(format!("{own_rss} on the network host: {status}: {page}"));
        }
        // Its Atom path is taken there now, and by its own gather alone.
        let by_import = listing(
            &format!("bg55_main_import_{s}"),
            "Main",
            &format!("/bg55{s}/own"),
        );
        delete_gather_later(app, &by_import.query_id);
        let dir = config_dir(&[&by_import]);
        for dry_run in [true, false] {
            let errors = refusals(import(app, None, dir.path(), dry_run).await);
            if !errors.iter().any(|e| e.contains(&by_form.query_id))
                || errors.iter().any(|e| e.contains(&own.query_id))
            {
                failures.push(format!("a second of the main site's: {errors:?}"));
            }
        }
        if stored(app, &by_import.query_id).await {
            failures.push("the refused gather of the main site was stored".to_string());
        }
        app.state
            .gather()
            .delete_query(&by_form.query_id)
            .await
            .expect("delete the main site's");
        for dry_run in [true, false] {
            import(app, None, dir.path(), dry_run)
                .await
                .expect("site one's path is free on the main site");
        }

        // A new gather of site one's own on the shipped gather's path.
        let new_own = listing(&format!("bg55_new_own_{s}"), "New own", &shipped_rss);
        delete_gather_later(app, &new_own.query_id);
        let (status, page) = post_editor(app, Some(&host_one), &cookies_one, &new_own, true).await;
        if status == StatusCode::SEE_OTHER || !names(&page, &shipped.query_id) {
            failures.push(format!("own {shipped_rss} on site one's host: {status}"));
        }
        let dir = config_dir(&[&new_own]);
        let errors = refusals(import(app, Some(&name_one), dir.path(), false).await);
        if !errors.iter().any(|e| e.contains(&shipped.query_id)) {
            failures.push(format!("own {shipped_rss} by import --site: {errors:?}"));
        }
        if stored(app, &new_own.query_id).await {
            failures.push("the refused own gather was stored".to_string());
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// Outside `host` mode every gather of the one site is compared with every other,
/// its own and the catalogue's: one edited, or imported, onto the feed path another
/// holds is refused.
#[test]
fn outside_host_mode_a_gather_collides_with_every_other() {
    run_test(async {
        let app = common::shared_app().await;
        ensure_item_type(app).await;
        let (_, admin_name) = network_admin(app).await;
        let s = suffix();
        let own_rss = format!("/bg55{s}/single.xml");
        let shipped_rss = format!("/bg55{s}/shipped.xml");
        let first = listing(&format!("bg55_single_one_{s}"), "One", &own_rss);
        let shipped = listing(&format!("bg55_single_shipped_{s}"), "Shipped", &shipped_rss);
        let second = listing(
            &format!("bg55_single_two_{s}"),
            "Two",
            &format!("/bg55{s}/other.xml"),
        );
        for query in [&first, &shipped, &second] {
            delete_gather_later(app, &query.query_id);
        }
        let gathers = app.state.gather();
        gathers.register_query(first.clone()).await.expect("one");
        gathers.register_query(second.clone()).await.expect("two");
        gathers.ship_query(shipped.clone()).await.expect("shipped");
        let cookies = login_as(app, None, &admin_name).await;
        for (held, rss) in [(&first, &own_rss), (&shipped, &shipped_rss)] {
            let mut moved = second.clone();
            moved.display.feed.as_mut().unwrap().path = rss.clone();
            let (status, page) = post_editor(app, None, &cookies, &moved, false).await;
            assert_ne!(status, StatusCode::SEE_OTHER, "must be refused: {page}");
            assert!(names(&page, &held.query_id), "{page}");
            assert!(names(&page, rss), "{page}");

            let incoming = listing(&format!("bg55_single_incoming_{s}"), "Incoming", rss);
            let dir = config_dir(&[&incoming]);
            let errors = refusals(import(app, None, dir.path(), false).await);
            assert!(
                errors.iter().any(|e| e.contains(&held.query_id)),
                "{errors:?}"
            );
            assert!(!stored(app, &incoming.query_id).await);
        }
    });
}

/// A save on one site's host is compared with what that site serves whatever id it
/// names: a create naming another site's gather makes the site's own, one naming a
/// shipped gather is refused, neither reports another site's gathers, and neither
/// changes them.
#[test]
fn a_sites_form_never_names_another_sites_gathers() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, admin_name) = network_admin(app).await;
        let (_, one, _) = seed_site(app, "bg55-xo", admin, true).await;
        let (host_two, two, _) = seed_site(app, "bg55-xt", admin, true).await;
        let s = suffix();
        let first_rss = format!("/bg55{s}/first.xml");
        let taken = format!("/bg55{s}/taken.xml");
        let first = listing(&format!("bg55_x_first_{s}"), "First", &first_rss);
        let hidden = listing(&format!("bg55_x_hidden_{s}"), "Hidden", &taken);
        let shipped = listing(
            &format!("bg55_x_shipped_{s}"),
            "Shipped",
            &format!("/bg55{s}/shipped.xml"),
        );
        for query in [&first, &hidden, &shipped] {
            delete_gather_later(app, &query.query_id);
        }
        for query in [&first, &hidden] {
            tenant_scope::scope(
                scope_of(one),
                app.state.gather().register_query(query.clone()),
            )
            .await
            .expect("site one's own gather");
        }
        app.state
            .gather()
            .ship_query(shipped.clone())
            .await
            .expect("a shipped gather");
        let cookies_two = login_as(app, Some(&host_two), &admin_name).await;

        for (named, saves) in [(&first, true), (&shipped, false)] {
            // A feed path only site one's hidden gather holds.
            let mut probe = named.clone();
            probe.display.feed.as_mut().unwrap().path = taken.clone();
            let (status, page) =
                post_editor(app, Some(&host_two), &cookies_two, &probe, true).await;
            assert_eq!(status == StatusCode::SEE_OTHER, saves, "{status}: {page}");
            // The form echoes the submitted path; the other gather's id it never
            // shows unless a refusal names it.
            assert!(
                !names(&page, &hidden.query_id),
                "creating {} on site two ({status}) reports site one's gather",
                named.query_id
            );
            assert_eq!(
                own_path(app, two, &named.query_id).await,
                saves.then(|| taken.clone()),
                "{} on site two",
                named.query_id
            );
        }
        assert_eq!(own_path(app, one, &first.query_id).await, Some(first_rss));
        assert_eq!(own_path(app, one, &hidden.query_id).await, Some(taken));
        let path: Option<String> = sqlx::query_scalar(
            "SELECT display->'feed'->>'path' FROM gather_query WHERE query_id = $1",
        )
        .bind(&shipped.query_id)
        .fetch_one(&app.db)
        .await
        .expect("the shipped gather's row");
        assert_eq!(path, shipped.display.feed.map(|f| f.path));
    });
}

/// `config import` compares by the site it writes and no other, in either mode: one
/// into site two takes the path site one's own gather holds; and one without
/// `--site` that names a gather of site one's writes the main site's own, and
/// leaves site one's as it was.
#[test]
fn import_compares_by_the_site_it_writes() {
    run_test(async {
        for (app, host_mode) in [(common::shared_app().await, false), (host_app(), true)] {
            let s = suffix();
            ensure_item_type(app).await;
            let (admin, _) = network_admin(app).await;
            let (_, one, _) = seed_site(app, "bg55-mo", admin, host_mode).await;
            let (_, two, name_two) = seed_site(app, "bg55-mw", admin, host_mode).await;
            let rss = format!("/bg55{s}/held.xml");
            let held = listing(&format!("bg55_m_held_{s}"), "Held", &rss);
            delete_gather_later(app, &held.query_id);
            tenant_scope::scope(
                scope_of(one),
                app.state.gather().register_query(held.clone()),
            )
            .await
            .expect("site one's own gather");
            let incoming = listing(&format!("bg55_m_incoming_{s}"), "Incoming", &rss);
            delete_gather_later(app, &incoming.query_id);
            let dir = config_dir(&[&incoming]);
            for dry_run in [true, false] {
                import(app, Some(&name_two), dir.path(), dry_run)
                    .await
                    .expect("site one's path is free on site two");
            }
            assert_eq!(
                own_path(app, two, &incoming.query_id).await,
                Some(rss.clone())
            );

            let mut moved = held.clone();
            let moved_to = format!("/bg55{s}/moved.xml");
            moved.display.feed.as_mut().unwrap().path = moved_to.clone();
            let dir = config_dir(&[&moved]);
            for dry_run in [true, false] {
                import(app, None, dir.path(), dry_run)
                    .await
                    .expect("the main site's own");
            }
            assert_eq!(own_path(app, one, &held.query_id).await, Some(rss));
            assert_eq!(
                own_path(app, DEFAULT_TENANT_ID, &held.query_id).await,
                Some(moved_to)
            );
        }
    });
}
