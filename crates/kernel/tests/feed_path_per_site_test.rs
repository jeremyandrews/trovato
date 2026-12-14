#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BG55: feed paths are unique per site, not per install.
//!
//! In `host` mode the live routes serve each site its own gathers beside the
//! shared ones (`routes::live`), so two sites' feeds on one path never meet.
//! The checks run before a gather is saved, through the admin form and
//! `trovato config import`, compare by the same audiences:
//!
//! - two sites may each declare one feed path (and so one derived Atom path),
//!   and each serves its own feed there; the network host serves neither;
//! - a second gather on one site declaring that path is refused, naming the
//!   first "on this site";
//! - a shared gather is served on every site, so its path is refused when any
//!   site's own gather holds it (naming that site), and a site's own gather is
//!   refused on a shared gather's path;
//! - outside `host` mode every gather is compared with every other, as before.
//!
//! Every path carries a per-test prefix: the gathers live in the shared
//! database, which every other test binary also loads.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml::{self as config_yaml, ConfigImportFailed};
use trovato_kernel::gather::GatherQuery;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg55-test.invalid";
const BASE_DOMAIN: &str = "bg55-test.invalid";
const ITEM_TYPE: &str = "bg55_feed_path_test";
const TYPE_SEED_LOCK: i64 = 0x_B550_0000_0001;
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

/// How many running tests use the fixture type: the last one to finish
/// removes it.
static TYPE_USERS: tokio::sync::Mutex<usize> = tokio::sync::Mutex::const_new(0);

/// The fixture item type, for the length of the calling test. Called before
/// any site is seeded, so its cleanup runs after theirs.
async fn ensure_item_type(app: &TestApp) {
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
         VALUES ($1, 'BG55 Test', 'Fixture type', true, 'Title', 'core', '{}'::jsonb) \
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
            "BG55 Test",
            Some("Fixture type"),
            json!({ "fields": [] }),
        )
        .await
        .ok();
    drop(users);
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
            "DELETE FROM gather_query WHERE tenant_id = $1",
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

/// Remove the gather `query_id` when the test ends, whoever owns it: an
/// unscoped delete removes the row (stored by an import or not) and the
/// registry's copy.
fn delete_gather_later(app: &TestApp, query_id: &str) {
    let gather = app.state.gather().clone();
    let query_id = query_id.to_string();
    defer_cleanup(move || async move {
        let _ = gather.delete_query(&query_id).await;
    });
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
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM gather_query WHERE query_id = $1")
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
                if !errors.iter().any(|e| {
                    e.contains(&first.query_id)
                        && e.contains(&clashing)
                        && e.contains("on this site")
                }) {
                    failures.push(format!(
                        "{path} into site one (dry run {dry_run}) names {} {clashing} on this \
                         site: {errors:?}",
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
/// that path, or its Atom path, is refused naming the first "on this site";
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
            if app.state.gather().owner_of(id) != Some(site) {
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
                || !page.contains("on this site")
            {
                failures.push(format!(
                    "{path} on site one: {status}, names {}: {}, {clashing}: {}, on this site: {}",
                    first.query_id,
                    names(&page, &first.query_id),
                    names(&page, &clashing),
                    page.contains("on this site")
                ));
            }
            if stored(app, &third.query_id).await {
                failures.push(format!("{path}: the refused gather was stored"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// A shared gather is served on every site: one declaring a path site one's
/// own gather holds is refused naming site one, through the form on the
/// network host and through a network import; a site's own gather declaring
/// a shared gather's path is refused, through its host's form and
/// `config import --site`.
#[test]
fn a_shared_gather_and_a_sites_own_gather_never_share_a_feed_path() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, admin_name) = network_admin(app).await;
        let (host_one, one, name_one) = seed_site(app, "bg55-so", admin, true).await;
        let s = suffix();
        let own_rss = format!("/bg55{s}/own.xml");
        let shared_rss = format!("/bg55{s}/shared.xml");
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
        let shared = listing(&format!("bg55_shared_{s}"), "Shared", &shared_rss);
        delete_gather_later(app, &shared.query_id);
        app.state
            .gather()
            .register_query(shared.clone())
            .await
            .expect("a shared gather");
        assert_eq!(app.state.gather().owner_of(&own.query_id), Some(one));
        assert_eq!(app.state.gather().owner_of(&shared.query_id), None);

        let mut failures = Vec::new();
        // A new shared gather on site one's path (and on its Atom path).
        for (n, path) in [own_rss.clone(), format!("/bg55{s}/own")]
            .into_iter()
            .enumerate()
        {
            let new_shared = listing(&format!("bg55_new_shared{n}_{s}"), "New shared", &path);
            delete_gather_later(app, &new_shared.query_id);
            let (status, page) =
                post_editor(app, Some(NETWORK_HOST), &cookies_net, &new_shared, true).await;
            if status == StatusCode::SEE_OTHER
                || !names(&page, &own.query_id)
                || !names(&page, &name_one)
            {
                failures.push(format!(
                    "shared {path} on the network host: {status}, names {}: {}, site {name_one}: {}",
                    own.query_id,
                    names(&page, &own.query_id),
                    names(&page, &name_one)
                ));
            }
            let dir = config_dir(&[&new_shared]);
            for dry_run in [true, false] {
                let errors = refusals(import(app, None, dir.path(), dry_run).await);
                if !errors
                    .iter()
                    .any(|e| e.contains(&own.query_id) && e.contains(&name_one))
                {
                    failures.push(format!(
                        "shared {path} by a network import (dry run {dry_run}) names {} on \
                         site {name_one}: {errors:?}",
                        own.query_id
                    ));
                }
            }
            if stored(app, &new_shared.query_id).await {
                failures.push(format!("shared {path}: the refused gather was stored"));
            }
        }

        // A new gather of site one's own on the shared gather's path.
        let new_own = listing(&format!("bg55_new_own_{s}"), "New own", &shared_rss);
        delete_gather_later(app, &new_own.query_id);
        let (status, page) = post_editor(app, Some(&host_one), &cookies_one, &new_own, true).await;
        if status == StatusCode::SEE_OTHER || !names(&page, &shared.query_id) {
            failures.push(format!("own {shared_rss} on site one's host: {status}"));
        }
        let dir = config_dir(&[&new_own]);
        let errors = refusals(import(app, Some(&name_one), dir.path(), false).await);
        if !errors.iter().any(|e| e.contains(&shared.query_id)) {
            failures.push(format!("own {shared_rss} by import --site: {errors:?}"));
        }
        if stored(app, &new_own.query_id).await {
            failures.push("the refused own gather was stored".to_string());
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// Outside `host` mode every gather is compared with every other: a gather
/// one site owns, edited onto the feed path another site's gather holds, is
/// refused.
#[test]
fn outside_host_mode_two_sites_gathers_still_collide() {
    run_test(async {
        let app = common::shared_app().await;
        ensure_item_type(app).await;
        let (admin, admin_name) = network_admin(app).await;
        let (_, one, _) = seed_site(app, "bg55-ss", admin, false).await;
        let (_, two, _) = seed_site(app, "bg55-st", admin, false).await;
        let s = suffix();
        let rss = format!("/bg55{s}/single.xml");
        let first = listing(&format!("bg55_single_one_{s}"), "One", &rss);
        let second = listing(
            &format!("bg55_single_two_{s}"),
            "Two",
            &format!("/bg55{s}/other.xml"),
        );
        delete_gather_later(app, &first.query_id);
        delete_gather_later(app, &second.query_id);
        for (tenant, query) in [(one, &first), (two, &second)] {
            tenant_scope::scope(
                scope_of(tenant),
                app.state.gather().register_query(query.clone()),
            )
            .await
            .expect("a site's own gather");
        }
        let cookies = login_as(app, None, &admin_name).await;
        let mut moved = second.clone();
        moved.display.feed.as_mut().unwrap().path = rss.clone();
        let (status, page) = post_editor(app, None, &cookies, &moved, false).await;
        assert_ne!(status, StatusCode::SEE_OTHER, "must be refused: {page}");
        assert!(names(&page, &first.query_id), "{page}");
        assert!(names(&page, &rss), "{page}");

        // A shared gather on the path, by a network import, too.
        let shared = listing(&format!("bg55_single_shared_{s}"), "Shared", &rss);
        delete_gather_later(app, &shared.query_id);
        let dir = config_dir(&[&shared]);
        let errors = refusals(import(app, None, dir.path(), false).await);
        assert!(
            errors.iter().any(|e| e.contains(&first.query_id)),
            "{errors:?}"
        );
    });
}

/// A save on one site's host is compared by that site's audience whatever
/// id it names: a create naming another site's gather, or a shared one,
/// never reports the other sites' gathers, and changes nothing.
#[test]
fn a_sites_form_never_names_another_sites_gathers() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, admin_name) = network_admin(app).await;
        let (_, one, _) = seed_site(app, "bg55-xo", admin, true).await;
        let (host_two, _, _) = seed_site(app, "bg55-xt", admin, true).await;
        let s = suffix();
        let first_rss = format!("/bg55{s}/first.xml");
        let taken = format!("/bg55{s}/taken.xml");
        let first = listing(&format!("bg55_x_first_{s}"), "First", &first_rss);
        let hidden = listing(&format!("bg55_x_hidden_{s}"), "Hidden", &taken);
        let shared = listing(
            &format!("bg55_x_shared_{s}"),
            "Shared",
            &format!("/bg55{s}/shared.xml"),
        );
        for query in [&first, &hidden, &shared] {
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
            .register_query(shared.clone())
            .await
            .expect("a shared gather");
        let cookies_two = login_as(app, Some(&host_two), &admin_name).await;

        let mut failures = Vec::new();
        for named in [&first, &shared] {
            // The id of a gather site two does not own, with a feed path
            // only site one's own hidden gather holds.
            let mut probe = named.clone();
            probe.display.feed.as_mut().unwrap().path = taken.clone();
            let (status, page) =
                post_editor(app, Some(&host_two), &cookies_two, &probe, true).await;
            // The form echoes the submitted path; the other gather's id it never
            // shows unless a refusal names it.
            if names(&page, &hidden.query_id) {
                failures.push(format!(
                    "creating {} on site two ({status}) reports site one's gather: {}",
                    named.query_id,
                    names(&page, &hidden.query_id)
                ));
            }
            let stored = app.state.gather().owner_of(&named.query_id);
            let path: Option<String> = sqlx::query_scalar(
                "SELECT display->'feed'->>'path' FROM gather_query WHERE query_id = $1",
            )
            .bind(&named.query_id)
            .fetch_one(&app.db)
            .await
            .expect("the gather's row");
            if path.as_deref() != named.display.feed.as_ref().map(|f| f.path.as_str())
                || stored != app.state.gather().owner_of(&named.query_id)
            {
                failures.push(format!("{} was changed from site two", named.query_id));
            }
        }
        assert_eq!(app.state.gather().owner_of(&first.query_id), Some(one));
        assert_eq!(app.state.gather().owner_of(&shared.query_id), None);
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// `config import` compares by the install's mode, not by whether a site is
/// named: on a single site a `--site` import still meets every gather, and
/// in `host` mode a network import updating a site's own gather meets only
/// that site's audience, since the gather keeps its owner.
#[test]
fn import_compares_by_the_installs_mode() {
    run_test(async {
        let s = suffix();

        // A single site: site two's import onto site one's path is refused.
        let single = common::shared_app().await;
        ensure_item_type(single).await;
        let (admin, _) = network_admin(single).await;
        let (_, one, _) = seed_site(single, "bg55-ms", admin, false).await;
        let (_, _, name_two) = seed_site(single, "bg55-mt", admin, false).await;
        let rss = format!("/bg55{s}/single.xml");
        let held = listing(&format!("bg55_m_held_{s}"), "Held", &rss);
        delete_gather_later(single, &held.query_id);
        tenant_scope::scope(
            scope_of(one),
            single.state.gather().register_query(held.clone()),
        )
        .await
        .expect("site one's own gather");
        let incoming = listing(&format!("bg55_m_incoming_{s}"), "Incoming", &rss);
        delete_gather_later(single, &incoming.query_id);
        let dir = config_dir(&[&incoming]);
        let errors = refusals(import(single, Some(&name_two), dir.path(), false).await);
        assert!(
            errors.iter().any(|e| e.contains(&held.query_id)),
            "a single site's --site import meets every gather: {errors:?}"
        );
        assert!(!stored(single, &incoming.query_id).await);

        // Host mode: a network import moves site one's own gather onto the
        // path site two's own gather holds; site one keeps it.
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, _) = network_admin(app).await;
        let (_, one, _) = seed_site(app, "bg55-mo", admin, true).await;
        let (_, two, _) = seed_site(app, "bg55-mw", admin, true).await;
        let rss = format!("/bg55{s}/hosted.xml");
        let mine = listing(
            &format!("bg55_m_mine_{s}"),
            "Mine",
            &format!("/bg55{s}/mine.xml"),
        );
        let theirs = listing(&format!("bg55_m_theirs_{s}"), "Theirs", &rss);
        for (tenant, query) in [(one, &mine), (two, &theirs)] {
            delete_gather_later(app, &query.query_id);
            tenant_scope::scope(
                scope_of(tenant),
                app.state.gather().register_query(query.clone()),
            )
            .await
            .expect("a site's own gather");
        }
        let mut moved = mine.clone();
        moved.display.feed.as_mut().unwrap().path = rss.clone();
        let dir = config_dir(&[&moved]);
        import(app, None, dir.path(), true)
            .await
            .expect("dry run: site one's gather beside site two's own path");
        import(app, None, dir.path(), false)
            .await
            .expect("site one's gather beside site two's own path");
        let owner: Option<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM gather_query WHERE query_id = $1")
                .bind(&mine.query_id)
                .fetch_one(&app.db)
                .await
                .expect("site one's gather");
        assert_eq!(owner, Some(one), "the import keeps the gather's owner");
    });
}
