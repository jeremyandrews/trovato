#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Site isolation in `host` resolution mode (hosted tenancy part 2, BG4d).
//!
//! One table driven suite, meant to grow with every later part: each row is
//! a request made on site A's host against something seeded on site B, and
//! the refusal or absence it must meet. A second table proves every write
//! made on A's host stores A's `tenant_id`.
//!
//! Everything B owns is seeded through the real model and service code, then
//! moved onto B with one `UPDATE` per table, so the seed does not depend on
//! the write paths under test. B's item is dated in the future so every
//! listing sorted newest first shows it on its first page if it leaks at all.
//!
//! Requires Postgres + Redis. Builds its own app with
//! `TENANT_RESOLUTION_METHOD=host`, once for every test in this file, for the
//! reason `tenant_host_resolution_test`'s `host_app` gives.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use common::shared_type::{
    SharedAcrossProcesses, SharedContentType, TRY_ADVISORY_ALONE, TRY_ADVISORY_SHARED,
    advisory_session, ask_until_locked, ended_a_deadlock,
};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::{CreateStage, LIVE_STAGE_ID, Stage};
use trovato_kernel::models::{
    CreateCategory, CreateComment, CreateItem, CreateTag, Item, UpdateCategory, UpdateComment,
    UpdateTag,
};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.tenant-isolation-test.invalid";
const BASE_DOMAIN: &str = "tenant-isolation-test.invalid";
const ITEM_TYPE: &str = "tenant_isolation_test";
/// 2100-01-01: newer than anything another test writes.
const FUTURE: i64 = 4_102_444_800;
const PASSWORD: &str = "test-password-123";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn host_app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let app = TestApp::with_config(|config| {
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                })
                .await;
                app.ensure_plugin_enabled("trovato_comments").await;
                app.ensure_plugin_enabled("trovato_categories").await;
                // The audit log rows need its table and its gather, which
                // the plugin's own migrations make.
                app.ensure_plugin_enabled("trovato_audit_log").await;
                common::ensure_plugin_tables(&app, "trovato_audit_log");
                // The redirect table gained `tenant_id` in part 3, and a
                // gather over it (the redirect admin list) filters on it.
                common::ensure_plugin_tables(&app, "trovato_redirects");
                app.state
                    .gather()
                    .reload_from_db()
                    .await
                    .expect("reload gathers");
                app
            })
        })
        .join()
        .expect("host-mode test app init thread panicked")
    })
}

fn admin_context() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// Taken shared by every test here, and alone by the one that watches the
/// item cache: another test's write bumps the cache generations, which clears
/// the whole cache on this server within a poll, and that must not land in
/// the middle of the watching test. Taken through [`cache_turn_read`] and
/// [`cache_turn_write`], which hold it across processes too.
static CACHE_TURN: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

/// [`CACHE_TURN`]'s readers across processes: another copy of this binary
/// on the database and Redis (the flake gate's second lane) bumps the same
/// cache generations, so a watching test waits for its readers too.
static CACHE_READERS: SharedAcrossProcesses =
    SharedAcrossProcesses::with_advisory_key("tenant_isolation_test:cache_turn");

/// The way into [`CACHE_READERS`] across processes. A watching test keeps it
/// from the moment it asks, and a reader passes it, so readers of another copy
/// that never all pause at once cannot keep the watching test out.
const CACHE_GATE: &str = "tenant_isolation_test:cache_gate";

/// The fixture item type of this file, in every copy of this binary on the
/// database: the last test to finish removes it, so the suite leaves no type
/// behind, and never while another copy's test still uses it.
static FIXTURE_TYPE: SharedContentType =
    SharedContentType::shared_type_named(ITEM_TYPE, "Tenant Isolation Test");

/// [`FIXTURE_TYPE`] for the length of the calling test.
async fn ensure_item_type(app: &TestApp) {
    FIXTURE_TYPE.use_type_until_cleanup(app).await;
}

/// A turn on [`CACHE_TURN`], held across processes until dropped.
struct CacheTurn {
    _read: Option<tokio::sync::RwLockReadGuard<'static, ()>>,
    _write: Option<tokio::sync::RwLockWriteGuard<'static, ()>>,
    /// The writer's session, holding [`CACHE_GATE`] and the key exclusively.
    exclusive: Option<sqlx::PgConnection>,
}

impl Drop for CacheTurn {
    fn drop(&mut self) {
        let reader = self._read.is_some();
        let exclusive = self.exclusive.take();
        common::shared_runtime_handle().spawn(async move {
            if reader {
                CACHE_READERS.leave_users().await;
            }
            if let Some(mut session) = exclusive {
                for key in [CACHE_READERS.advisory_key(), CACHE_GATE] {
                    let _ = sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                        .bind(key)
                        .execute(&mut session)
                        .await;
                }
                let _ = sqlx::Connection::close(session).await;
            }
        });
    }
}

/// [`CACHE_TURN`] shared: here first (a writer waiting here goes before),
/// then across processes, where a writer waiting at [`CACHE_GATE`] goes before
/// too. The gate is asked for outside [`CACHE_READERS`]' own mutex, which a
/// reader that finishes needs.
async fn cache_turn_read() -> CacheTurn {
    let read = CACHE_TURN.read().await;
    let mut gate = advisory_session().await;
    ask_until_locked(&mut gate, TRY_ADVISORY_SHARED, CACHE_GATE).await;
    CACHE_READERS.join_users().await;
    // Closing the session gives the gate back.
    let _ = sqlx::Connection::close(gate).await;
    CacheTurn {
        _read: Some(read),
        _write: None,
        exclusive: None,
    }
}

/// [`CACHE_TURN`] alone: here, then across processes, where it waits for
/// every other copy's readers.
async fn cache_turn_write() -> CacheTurn {
    let write = CACHE_TURN.write().await;
    let mut session = advisory_session().await;
    for key in [CACHE_GATE, CACHE_READERS.advisory_key()] {
        ask_until_locked(&mut session, TRY_ADVISORY_ALONE, key).await;
    }
    CacheTurn {
        _read: None,
        _write: Some(write),
        exclusive: Some(session),
    }
}

async fn wait_for_route(app: &TestApp, hostname: &str, tenant: Uuid) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(hostname).map(|t| t.id) != Some(tenant) {
        assert!(
            std::time::Instant::now() < deadline,
            "{hostname} never routed to {tenant}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A site made through the production service, with its own domain. Every
/// row any test put on it is removed with it.
async fn seed_site(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid) {
    let suffix = &Uuid::now_v7().simple().to_string()[16..];
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &format!("{label}-{suffix}"),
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
        // Children before parents: the content tables reference `tenant`
        // without a cascade.
        for sql in [
            "DELETE FROM plugin_queue WHERE tenant_id = $1",
            "DELETE FROM config_stage_association WHERE target_revision_id IN \
             (SELECT id FROM config_revision WHERE tenant_id = $1)",
            "DELETE FROM config_revision WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM item_embed_status WHERE item_id IN (SELECT id FROM item WHERE tenant_id = $1)",
            "DELETE FROM file_managed WHERE tenant_id = $1",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM redirect WHERE tenant_id = $1",
            "DELETE FROM item WHERE kind = 7 AND tenant_id = $1",
            common::tiles::REMOVE_OF_SITE,
            common::comments::REMOVE_OF_SITE,
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM category_tag WHERE tenant_id = $1",
            "DELETE FROM category WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    let hostname = created.primary_domain.expect("a primary domain");
    wait_for_route(app, &hostname, tenant).await;
    (hostname, tenant)
}

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), common::GRID_BODY_CAP)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A network administrator signed in on `host`.
async fn admin_on(app: &TestApp, host: &str) -> (Uuid, String) {
    let name = format!("bg4d_admin_{}", &Uuid::now_v7().simple().to_string()[16..]);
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
    (id, login_as(app, host, &name).await)
}

/// The session cookies of `name` (password [`PASSWORD`]) signed in on `host`.
async fn login_as(app: &TestApp, host: &str, name: &str) -> String {
    // An account belongs to one tenant and signs in on its host only: one
    // signed in on a site's host is that site's.
    app.put_account_on_host(name, host).await;
    app.state.lockout().clear_all(name).await.ok();
    let ip = common::test_ip_for(name);
    app.state.rate_limiter().reset("login", &ip).await.ok();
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

/// A fresh CSRF token from the front page's meta tag on `host`.
async fn csrf(app: &TestApp, host: &str, cookies: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get("/user/profile")
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let html = text_of(response).await;
    let marker = "name=\"csrf-token\" content=\"";
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("no csrf meta on {host}: {html}"))
        + marker.len();
    html[start..].split('"').next().unwrap().to_string()
}

async fn send(
    app: &TestApp,
    host: &str,
    cookies: &str,
    method: Method,
    path: &str,
    body: Option<RowBody>,
) -> (StatusCode, String) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(path)
        .header(header::HOST, host);
    let mut token = String::new();
    if method != Method::GET {
        token = csrf(app, host, cookies).await;
        builder = builder.header("X-CSRF-Token", &token);
    }
    let request = match body {
        Some(RowBody::Json(body)) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        Some(RowBody::Form(fields)) => builder
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(
                fields.replace("{token}", &urlencoding::encode(&token)),
            )),
        Some(RowBody::RenderedForm {
            page,
            form_id,
            fields,
        }) => {
            let response = app
                .request_with_cookies(
                    Request::get(page.as_str())
                        .header(header::HOST, host)
                        .body(Body::empty())
                        .unwrap(),
                    cookies,
                )
                .await;
            let html = text_of(response).await;
            builder
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "{}&{fields}",
                    common::form_fields(&html, &form_id)
                )))
        }
        None => builder.body(Body::empty()),
    }
    .unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    (status, text_of(response).await)
}

async fn create_item(app: &TestApp, title: &str, author: Uuid) -> Uuid {
    // Content names an author of its own tenant.
    let author = app.account_on(tenant_scope::write_tenant(), author).await;
    app.state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(1),
                promote: Some(1),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("tenant isolation test".to_string()),
            },
            &admin_context(),
        )
        .await
        .expect("create item")
        .id
}

/// What B owns, every label carrying `marker`.
struct SiteB {
    marker: String,
    item: Uuid,
    first_revision: Uuid,
    second_revision: Uuid,
    comment: Uuid,
    category: String,
    shared_category: String,
    tag: Uuid,
    shared_tag: Uuid,
}

/// Give `site`, and no other, its own copy of the main site's category `id`.
async fn give_category(app: &TestApp, id: &str, site: Uuid) {
    let made = sqlx::query(
        "INSERT INTO category (id, label, hierarchy, weight, tenant_id) \
         SELECT id, label, hierarchy, weight, $2 FROM category WHERE id = $1 AND tenant_id = $3",
    )
    .bind(id)
    .bind(site)
    .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
    .execute(&app.db)
    .await
    .expect("the site's own category");
    assert_eq!(made.rows_affected(), 1, "{id}");
}

/// Callers take [`ensure_item_type`] first, before any site is seeded.
async fn seed_b(app: &TestApp, tenant: Uuid, author: Uuid) -> SiteB {
    let marker = format!("bg4dmark{}", &Uuid::now_v7().simple().to_string()[20..]);

    let item = create_item(app, &format!("{marker} item"), author).await;
    let first_revision: Uuid =
        sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .expect("first revision");
    // A second revision, made current below, so a revert to the first and a
    // delete of the first both have something to do.
    let second_revision = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
         SELECT $2, id, author_id, title, status, fields, created + 1, 'second' FROM item WHERE id = $1",
    )
    .bind(item)
    .bind(second_revision)
    .execute(&app.db)
    .await
    .expect("second revision");

    let comment = app
        .state
        .comments()
        .create(
            CreateComment {
                item_id: item,
                parent_id: None,
                author_id: author,
                subject: Some(format!("{marker} subject")),
                body: format!("{marker} comment body"),
                body_format: None,
                status: Some(1),
            },
            &UserContext::administrator(author, Vec::new()),
        )
        .await
        .expect("seed comment")
        .id;

    let suffix = &Uuid::now_v7().simple().to_string()[20..];
    let category = format!("bg4d_b_{suffix}");
    let shared_category = format!("bg4d_shared_{suffix}");
    // Every site has a vocabulary of the shared one's name, so its label carries
    // no marker; B's vocabulary and every tag do.
    for (id, label) in [
        (&category, format!("{marker} {category}")),
        (&shared_category, format!("shared {shared_category}")),
    ] {
        app.state
            .categories()
            .create_category(CreateCategory {
                id: id.clone(),
                label,
                description: None,
                hierarchy: Some(1),
                weight: None,
            })
            .await
            .expect("seed category");
    }
    let db = app.db.clone();
    let shared = shared_category.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE category_id = $1")
            .bind(&shared)
            .execute(&db)
            .await;
        let _ = sqlx::query("DELETE FROM category WHERE id = $1")
            .bind(&shared)
            .execute(&db)
            .await;
    });
    let mut tags = Vec::new();
    for category_id in [&category, &shared_category] {
        let tag = app
            .state
            .categories()
            .create_tag(CreateTag {
                category_id: category_id.clone(),
                label: format!("{marker} tag"),
                description: None,
                slug: Some(format!("{marker}-{category_id}").replace('_', "-")),
                weight: None,
                parent_ids: None,
            })
            .await
            .expect("seed tag");
        tags.push(tag.id);
    }

    // Move all of it onto B, whose tag is in B's own category of the shared
    // name. A caller gives the other site its own (`share_name`).
    // `item_revision` rows are immutable to a normal session (a trigger
    // refuses every update), so the move runs with the triggers off, in one
    // transaction of its own.
    // The rows are written as `author` and move to B as B's own account.
    let b_author = app.account_on(tenant, author).await;
    let mut tx =
        common::triggers::begin_without_triggers(&app.db, &["item", "item_revision"]).await;
    for sql in [
        "UPDATE item SET tenant_id = $1, created = $3, changed = $3 WHERE id = $2",
        "UPDATE item_revision SET tenant_id = $1 WHERE item_id = $2 AND $3 > 0",
        "UPDATE item SET tenant_id = $1 WHERE host_id = $2 AND $3 > 0",
        "UPDATE item_revision SET tenant_id = $1 WHERE $3 > 0 AND item_id IN \
         (SELECT id FROM item WHERE host_id = $2)",
    ] {
        sqlx::query(sql)
            .bind(tenant)
            .bind(item)
            .bind(FUTURE)
            .execute(&mut *tx)
            .await
            .expect("move onto B");
    }
    for sql in [
        "UPDATE item SET author_id = $1 WHERE id = $2",
        "UPDATE item_revision SET author_id = $1 WHERE item_id = $2",
        "UPDATE item SET author_id = $1 WHERE host_id = $2",
        "UPDATE item_revision SET author_id = $1 WHERE item_id IN \
         (SELECT id FROM item WHERE host_id = $2)",
    ] {
        sqlx::query(sql)
            .bind(b_author)
            .bind(item)
            .execute(&mut *tx)
            .await
            .expect("B's own author");
    }
    sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2")
        .bind(second_revision)
        .bind(item)
        .execute(&mut *tx)
        .await
        .expect("second revision current");
    common::triggers::commit_with_triggers(tx, &["item", "item_revision"]).await;
    for id in [&category, &shared_category] {
        give_category(app, id, tenant).await;
    }
    sqlx::query("UPDATE item SET tenant_id = $1 WHERE id = ANY($2) AND kind = 2")
        .bind(tenant)
        .bind(&tags)
        .execute(&app.db)
        .await
        .expect("move tags onto B");
    sqlx::query("DELETE FROM category WHERE id = $1 AND tenant_id <> $2")
        .bind(&category)
        .bind(tenant)
        .execute(&app.db)
        .await
        .expect("B alone has its category");
    // Nothing cached from the seed may answer for the database.
    app.state.items().invalidate(item);
    app.state.categories().invalidate_cache(&category);
    app.state.categories().invalidate_cache(&shared_category);

    SiteB {
        marker,
        item,
        first_revision,
        second_revision,
        comment,
        category,
        shared_category,
        tag: tags[0],
        shared_tag: tags[1],
    }
}

/// What a request on A must meet.
#[derive(Debug, Clone, Copy)]
enum Expect {
    /// `404 Not Found`: the thing does not exist on A.
    NotFound,
    /// Any `4xx`: a write refused (a missing thing, or a form that will not
    /// take it).
    Refused,
    /// A success (or a `404` for a thing B alone has), with no trace of B
    /// in the body. A refusal or a server error does not pass: it would
    /// hide a leak behind an unrelated failure.
    Absent,
    /// No trace of B, any status: for the gathers in [`BROKEN_GATHERS`]
    /// only, which answer `500` in the default mode too.
    AbsentFromBroken,
    /// No trace of B, and no server error, whatever else the route answers
    /// (a page, a refusal, a form error): the rows of [`ROUTE_ROWS`], one
    /// per route that takes nothing of B's or is a network page.
    NoLeak,
    /// As [`Expect::NoLeak`], but `503` is also the route's answer where
    /// its plugin does not run: the kernel's OAuth endpoints, which answer
    /// "OAuth not enabled" on a site without `trovato_oauth2` (part 10) as
    /// a single site without it does.
    NoLeakOrNotRunHere,
}

struct Row {
    description: String,
    method: Method,
    path: String,
    body: Option<RowBody>,
    expect: Expect,
}

/// What a row sends.
#[derive(Clone)]
enum RowBody {
    /// A JSON body, as the JSON APIs take.
    Json(serde_json::Value),
    /// A form body, as the kernel's forms post it; `{token}` is replaced
    /// with the session's CSRF token, so the handler is reached.
    Form(String),
    /// The form `form_id` as the page `page` renders it on the same host
    /// (its token and build id), with `fields` added: a kernel form's
    /// handler checks both before anything else.
    RenderedForm {
        page: String,
        form_id: String,
        fields: String,
    },
}

fn row(description: &str, method: Method, path: String, expect: Expect) -> Row {
    Row {
        description: description.to_string(),
        method,
        path,
        body: None,
        expect,
    }
}

fn row_with(
    description: &str,
    method: Method,
    path: String,
    body: serde_json::Value,
    expect: Expect,
) -> Row {
    Row {
        body: Some(RowBody::Json(body)),
        ..row(description, method, path, expect)
    }
}

/// A row posting the form fields `form` (`{token}` the CSRF token).
fn row_form(description: &str, method: Method, path: String, form: &str, expect: Expect) -> Row {
    Row {
        body: Some(RowBody::Form(form.to_string())),
        ..row(description, method, path, expect)
    }
}

/// Gathers that answer `500` on every host and in the default mode as well
/// (found by this suite, not caused by tenancy): four list a config entity
/// or a table the gather runner does not read, and `scheduled_items`
/// filters on a raw JSON expression. They still must not show B.
const BROKEN_GATHERS: &[&str] = &[
    "core.roles",
    "core.content_types",
    "scheduled_items",
    "webhook_admin_list",
    "oauth_client_admin_list",
];

fn read_rows(app: &TestApp, b: &SiteB) -> Vec<Row> {
    let item = b.item;
    let rev = b.first_revision;
    let comment = b.comment;
    let tag = b.tag;
    let marker = &b.marker;
    let mut rows = vec![
        row(
            "item page",
            Method::GET,
            format!("/item/{item}"),
            Expect::NotFound,
        ),
        row(
            "item JSON API",
            Method::GET,
            format!("/api/v1/item/{item}"),
            Expect::NotFound,
        ),
        row(
            "item edit form",
            Method::GET,
            format!("/item/{item}/edit"),
            Expect::NotFound,
        ),
        row_with(
            "item edit save",
            Method::POST,
            format!("/item/{item}/edit"),
            json!({ "title": "overwritten from site A", "fields": {} }),
            Expect::Refused,
        ),
        row(
            "item revision list",
            Method::GET,
            format!("/item/{item}/revisions"),
            Expect::NotFound,
        ),
        row(
            "item revision preview",
            Method::GET,
            format!("/item/{item}/revisions/{rev}"),
            Expect::NotFound,
        ),
        row(
            "item revision revert",
            Method::POST,
            format!("/item/{item}/revert/{rev}"),
            Expect::Refused,
        ),
        row(
            "item latest version",
            Method::GET,
            format!("/item/{item}/latest"),
            Expect::NotFound,
        ),
        row(
            "item list JSON API",
            Method::GET,
            "/api/v1/items".to_string(),
            Expect::Absent,
        ),
        row(
            "item list by type JSON API",
            Method::GET,
            format!("/api/v1/items/{ITEM_TYPE}"),
            Expect::Absent,
        ),
        row(
            "item autocomplete",
            Method::GET,
            format!("/api/v1/items/autocomplete?type={ITEM_TYPE}&q={marker}"),
            Expect::Absent,
        ),
        row(
            "the pages a menu link may lead to",
            Method::GET,
            format!("/admin/structure/menus/main/pages?type=&q={marker}"),
            Expect::Absent,
        ),
        row(
            "comment list on a B item",
            Method::GET,
            format!("/api/v1/item/{item}/comments"),
            Expect::NotFound,
        ),
        row(
            "comment JSON API",
            Method::GET,
            format!("/api/v1/comment/{comment}"),
            Expect::NotFound,
        ),
        row(
            "comment permalink",
            Method::GET,
            format!("/comment/{comment}"),
            Expect::NotFound,
        ),
        row_with(
            "comment post on a B item",
            Method::POST,
            format!("/api/v1/item/{item}/comments"),
            json!({ "body": "posted from site A" }),
            Expect::Refused,
        ),
        row(
            "comment reply form on a B item",
            Method::GET,
            format!("/comment/reply/{item}"),
            Expect::NotFound,
        ),
        row(
            "comment edit form",
            Method::GET,
            format!("/comment/{comment}/edit"),
            Expect::NotFound,
        ),
        row_with(
            "comment edit save",
            Method::PUT,
            format!("/api/v1/comment/{comment}"),
            json!({ "body": "edited from site A" }),
            Expect::Refused,
        ),
        row(
            "admin comment list",
            Method::GET,
            "/admin/content/comments".to_string(),
            Expect::Absent,
        ),
        row(
            "category JSON API",
            Method::GET,
            format!("/api/v1/category/{}", b.category),
            Expect::NotFound,
        ),
        row(
            "category list JSON API",
            Method::GET,
            "/api/v1/categories".to_string(),
            Expect::Absent,
        ),
        row(
            "tags of a shared category",
            Method::GET,
            format!("/api/v1/category/{}/tags", b.shared_category),
            Expect::Absent,
        ),
        row(
            "root tags of a shared category",
            Method::GET,
            format!("/api/v1/category/{}/roots", b.shared_category),
            Expect::Absent,
        ),
        row(
            "tag JSON API",
            Method::GET,
            format!("/api/v1/tag/{tag}"),
            Expect::NotFound,
        ),
        row(
            "tag in a shared category, JSON API",
            Method::GET,
            format!("/api/v1/tag/{}", b.shared_tag),
            Expect::NotFound,
        ),
        row_with(
            "tag edit",
            Method::PUT,
            format!("/api/v1/tag/{tag}"),
            json!({ "label": "renamed from site A" }),
            Expect::Refused,
        ),
        row(
            "tag autocomplete in a shared category",
            Method::GET,
            format!(
                "/api/v1/tags/autocomplete?category={}&q={marker}",
                b.shared_category
            ),
            Expect::Absent,
        ),
        row(
            "topics page",
            Method::GET,
            "/topics".to_string(),
            Expect::Absent,
        ),
        row(
            "admin vocabulary list",
            Method::GET,
            "/admin/structure/categories".to_string(),
            Expect::Absent,
        ),
        row(
            "admin tag list of a shared category",
            Method::GET,
            format!("/admin/structure/categories/{}/tags", b.shared_category),
            Expect::Absent,
        ),
        row(
            "admin content list",
            Method::GET,
            "/admin/content".to_string(),
            Expect::Absent,
        ),
        row(
            "gather list JSON API",
            Method::GET,
            "/api/v1/queries".to_string(),
            Expect::Absent,
        ),
        row("front page", Method::GET, "/".to_string(), Expect::Absent),
        row(
            "admin audit log report",
            Method::GET,
            "/admin/reports/audit".to_string(),
            Expect::Absent,
        ),
        row(
            "item delete confirm page",
            Method::GET,
            format!("/item/{item}/delete"),
            Expect::NotFound,
        ),
        row(
            "item delete",
            Method::POST,
            format!("/item/{item}/delete"),
            Expect::Refused,
        ),
        row(
            "item revision compare",
            Method::GET,
            format!(
                "/item/{item}/revisions/compare?from={rev}&to={}",
                b.second_revision
            ),
            Expect::NotFound,
        ),
        row(
            "item revision delete confirm page",
            Method::GET,
            format!("/item/{item}/revisions/{rev}/delete"),
            Expect::NotFound,
        ),
        row(
            "item revision delete",
            Method::POST,
            format!("/item/{item}/revisions/{rev}/delete"),
            Expect::Refused,
        ),
        row(
            "admin content edit page",
            Method::GET,
            format!("/admin/content/{item}/edit"),
            Expect::NotFound,
        ),
        row(
            "admin content delete page",
            Method::GET,
            format!("/admin/content/{item}/delete"),
            Expect::NotFound,
        ),
        row(
            "admin moderated content list",
            Method::GET,
            "/admin/content/moderated".to_string(),
            Expect::Absent,
        ),
        row(
            "comment reply form to a B comment",
            Method::GET,
            format!("/comment/reply/{item}/{comment}"),
            Expect::NotFound,
        ),
        row(
            "comment edit form save",
            Method::POST,
            format!("/comment/{comment}/edit"),
            Expect::Refused,
        ),
        row(
            "comment delete confirm page",
            Method::GET,
            format!("/comment/{comment}/delete"),
            Expect::NotFound,
        ),
        row(
            "comment delete",
            Method::POST,
            format!("/comment/{comment}/delete"),
            Expect::Refused,
        ),
        row(
            "comment delete JSON API",
            Method::DELETE,
            format!("/api/v1/comment/{comment}"),
            Expect::Refused,
        ),
        row(
            "admin comment edit page",
            Method::GET,
            format!("/admin/content/comments/{comment}/edit"),
            Expect::NotFound,
        ),
        row_with(
            "category edit JSON API",
            Method::PUT,
            format!("/api/v1/category/{}", b.category),
            json!({ "label": "renamed from site A" }),
            Expect::Refused,
        ),
        row(
            "category delete JSON API",
            Method::DELETE,
            format!("/api/v1/category/{}", b.category),
            Expect::Refused,
        ),
        row(
            "tags of B's own category",
            Method::GET,
            format!("/api/v1/category/{}/tags", b.category),
            Expect::Absent,
        ),
        row(
            "admin vocabulary edit page",
            Method::GET,
            format!("/admin/structure/categories/{}/edit", b.category),
            Expect::NotFound,
        ),
        row(
            "admin vocabulary delete page",
            Method::GET,
            format!("/admin/structure/categories/{}/delete", b.category),
            Expect::NotFound,
        ),
        row(
            "admin tag list of B's own category",
            Method::GET,
            format!("/admin/structure/categories/{}/tags", b.category),
            Expect::Absent,
        ),
        row(
            "admin tag edit page",
            Method::GET,
            format!("/admin/structure/tags/{tag}/edit"),
            Expect::NotFound,
        ),
        row(
            "admin tag delete page",
            Method::GET,
            format!("/admin/structure/tags/{tag}/delete"),
            Expect::NotFound,
        ),
        row(
            "tag delete JSON API",
            Method::DELETE,
            format!("/api/v1/tag/{tag}"),
            Expect::Refused,
        ),
        row_with(
            "tag parents set JSON API",
            Method::PUT,
            format!("/api/v1/tag/{tag}/parents"),
            json!({ "parent_ids": [] }),
            Expect::Refused,
        ),
    ];
    for relation in [
        "parents",
        "children",
        "ancestors",
        "descendants",
        "breadcrumb",
    ] {
        rows.push(row(
            &format!("tag {relation} JSON API"),
            Method::GET,
            format!("/api/v1/tag/{tag}/{relation}"),
            Expect::Absent,
        ));
    }
    // Every gather there is, by its own route and through the API.
    for query in app.state.gather().list_queries() {
        let id = &query.query_id;
        let absent = if BROKEN_GATHERS.contains(&id.as_str()) {
            Expect::AbsentFromBroken
        } else {
            Expect::Absent
        };
        rows.push(row(
            &format!("gather {id} page"),
            Method::GET,
            format!("/gather/{id}"),
            absent,
        ));
        rows.push(row(
            &format!("gather {id} API"),
            Method::GET,
            format!("/api/v1/query/{id}/execute"),
            absent,
        ));
        let own_paths = query
            .display
            .routes
            .iter()
            .map(|route| route.path.clone())
            .chain(query.display.canonical_url.clone());
        for path in own_paths {
            // A route taking an argument is asked with B's tag id in it:
            // an argument B alone has, which may be refused but must not
            // show B.
            let (path, expect) = if path.contains('{') {
                (with_arguments(&path, &tag.to_string()), Expect::NoLeak)
            } else {
                (path, absent)
            };
            rows.push(row(
                &format!("gather {id} at {path}"),
                Method::GET,
                path,
                expect,
            ));
        }
    }
    // Every feed the gathers serve, RSS and Atom.
    let queries = app.state.gather().list_queries();
    for feed in trovato_kernel::routes::feed::plan_feeds(&queries).feeds() {
        let paths = std::iter::once(feed.path.clone())
            .filter(|_| feed.served)
            .chain(feed.atom.clone().filter(|_| feed.serves_atom));
        for path in paths {
            let (path, expect) = if path.contains('{') {
                (with_arguments(&path, &tag.to_string()), Expect::NoLeak)
            } else if BROKEN_GATHERS.contains(&feed.query_id.as_str()) {
                (path, Expect::AbsentFromBroken)
            } else {
                (path, Expect::Absent)
            };
            rows.push(row(
                &format!("gather {} feed {path}", feed.query_id),
                Method::GET,
                path,
                expect,
            ));
        }
    }
    rows.extend(route_rows(b, true));
    rows
}

/// `pattern` with every `{segment}` replaced by `value`.
fn with_arguments(pattern: &str, value: &str) -> String {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let close = rest[open..].find('}').map_or(rest.len(), |c| open + c + 1);
        out.push_str(value);
        rest = &rest[close..];
    }
    out.push_str(rest);
    out
}

/// Listings that show B's marker on B's own host; the matching rows on A
/// must not.
fn positive_controls(b: &SiteB) -> Vec<String> {
    let marker = &b.marker;
    vec![
        "/api/v1/items".to_string(),
        format!("/api/v1/items/{ITEM_TYPE}"),
        format!("/api/v1/items/autocomplete?type={ITEM_TYPE}&q={marker}"),
        "/admin/content".to_string(),
        "/admin/content/comments".to_string(),
        "/api/v1/categories".to_string(),
        format!("/api/v1/category/{}/tags", b.shared_category),
        format!("/api/v1/category/{}/tags", b.category),
        format!(
            "/api/v1/tags/autocomplete?category={}&q={marker}",
            b.shared_category
        ),
        "/admin/structure/categories".to_string(),
        format!("/admin/structure/categories/{}/tags", b.shared_category),
        "/gather/core.all_items".to_string(),
        "/api/v1/query/core.all_items/execute".to_string(),
    ]
}

fn judge(row: &Row, status: StatusCode, body: &str, marker: &str) -> Option<String> {
    let leaked = body.contains(marker);
    let ok = match row.expect {
        Expect::NotFound => status == StatusCode::NOT_FOUND && !leaked,
        Expect::Refused => status.is_client_error() && !leaked,
        Expect::AbsentFromBroken => !leaked,
        Expect::NoLeak => !status.is_server_error() && !leaked,
        Expect::NoLeakOrNotRunHere => {
            (!status.is_server_error() || status == StatusCode::SERVICE_UNAVAILABLE) && !leaked
        }
        Expect::Absent => (status.is_success() || status == StatusCode::NOT_FOUND) && !leaked,
    };
    (!ok).then(|| {
        format!(
            "{} ({} {}): expected {:?}, got {status}{}",
            row.description,
            row.method,
            row.path,
            row.expect,
            if leaked {
                ", and B's content leaked"
            } else {
                ""
            }
        )
    })
}

#[test]
fn a_request_on_site_a_never_reaches_site_b() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, cookies_network) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4d-a", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4d-b", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        give_category(app, &b.shared_category, tenant_a).await;
        // A's own things, whose forms the form rows post to B's paths.
        let own = seed_b(app, tenant_a, admin).await;
        let (_, cookies) = admin_on(app, &host_a).await;

        // Positive controls: the same listings on B's own host do show B's
        // marker, so its absence on A is the tenant filter at work and not
        // a listing that would never have shown it.
        let mut failures = Vec::new();
        let (_, cookies_b) = admin_on(app, &host_b).await;
        for path in positive_controls(&b) {
            let (status, body) = send(app, &host_b, &cookies_b, Method::GET, &path, None).await;
            if !status.is_success() || !body.contains(&b.marker) {
                failures.push(format!(
                    "positive control {path} on B's host: got {status}, marker {}",
                    if body.contains(&b.marker) {
                        "shown"
                    } else {
                        "missing"
                    }
                ));
            }
        }

        // The audit log is the network's: its report shows B's titles on the
        // network host, and nothing of it answers on A (rows below). Newest
        // first, fifty a page: another copy of this binary on the database
        // (the flake gate's second lane) writes rows meanwhile, which can
        // push B's past the first page, so the pages are read until it shows.
        let mut audit = StatusCode::OK;
        let mut shown = false;
        for page in 1..=20 {
            let (status, body) = send(
                app,
                NETWORK_HOST,
                &cookies_network,
                Method::GET,
                &format!("/api/v1/query/audit_log_admin/execute?page={page}"),
                None,
            )
            .await;
            audit = status;
            if !status.is_success() || body.contains(&b.marker) {
                shown = status.is_success();
                break;
            }
        }
        if !shown {
            failures.push(format!(
                "positive control: the audit log on the network host got {audit}"
            ));
        }

        for row in read_rows(app, &b).into_iter().chain(b_form_rows(&b, &own)) {
            let (status, body) = send(
                app,
                &host_a,
                &cookies,
                row.method.clone(),
                &row.path,
                row.body.clone(),
            )
            .await;
            if let Some(failure) = judge(&row, status, &body, &b.marker) {
                failures.push(failure);
            }
        }

        // The positive control: the form the rows posted, sent to A's own
        // comment, is taken, so B's 404s are the site filter and not a
        // form the handler refused.
        let (status, _) = send(
            app,
            &host_a,
            &cookies,
            Method::POST,
            &format!("/admin/content/comments/{}/approve", own.comment),
            Some(RowBody::RenderedForm {
                page: "/admin/content/comments".to_string(),
                form_id: "comment_actions_form".to_string(),
                fields: String::new(),
            }),
        )
        .await;
        if !status.is_redirection() {
            failures.push(format!(
                "positive control: approving A's own comment with its form got {status}"
            ));
        }

        // The refused writes left B as it was.
        let (title, current): (String, Option<Uuid>) =
            sqlx::query_as("SELECT title, current_revision_id FROM item WHERE id = $1")
                .bind(b.item)
                .fetch_one(&app.db)
                .await
                .expect("B's item");
        if !title.starts_with(&b.marker) {
            failures.push(format!("B's item was retitled from A: {title}"));
        }
        if current != Some(b.second_revision) {
            failures.push(format!(
                "B's current revision moved from A: {current:?}, not {}",
                b.second_revision
            ));
        }
        failures.extend(b_is_intact(app, &b).await);

        assert!(
            failures.is_empty(),
            "{} isolation row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// The same writes, made straight through the services and models inside
/// site A's request scope, so a refusal cannot come from a form token, a
/// CSRF check or a route guard: only the tenant filter stands between A and
/// B here.
#[test]
fn a_service_write_scoped_to_site_a_never_touches_site_b() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4d-sa", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4d-sb", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        give_category(app, &b.shared_category, tenant_a).await;
        let user = admin_context();
        let on_a = Scope {
            tenant: tenant_a,
            network_host: false,
        };

        let attempts: Vec<(&str, bool)> = tenant_scope::scope(on_a, async {
            let items = app.state.items();
            let categories = app.state.categories();
            vec![
                (
                    "revert B's item",
                    items
                        .revert_to_revision(b.item, b.first_revision, &user)
                        .await
                        .is_ok(),
                ),
                (
                    "delete B's old revision",
                    items
                        .delete_revision(b.item, b.first_revision, &user)
                        .await
                        .is_ok(),
                ),
                (
                    "delete B's item",
                    items.delete(b.item, &user).await.unwrap_or(false),
                ),
                (
                    "edit B's comment",
                    app.state
                        .comments()
                        .update(
                            b.comment,
                            UpdateComment {
                                body: Some("edited from site A".to_string()),
                                ..UpdateComment::default()
                            },
                            &user,
                        )
                        .await
                        .is_ok_and(|updated| updated.is_some()),
                ),
                (
                    "delete B's comment",
                    app.state
                        .comments()
                        .delete(b.comment, &user)
                        .await
                        .unwrap_or(false),
                ),
                (
                    "rename B's tag",
                    categories
                        .update_tag(
                            b.tag,
                            UpdateTag {
                                label: Some("renamed from site A".to_string()),
                                description: None,
                                slug: None,
                                weight: None,
                            },
                        )
                        .await
                        .is_ok_and(|updated| updated.is_some()),
                ),
                (
                    "reparent B's tag",
                    categories
                        .set_parents(b.tag, &[b.shared_tag])
                        .await
                        .unwrap_or(false),
                ),
                (
                    "add a parent to B's tag",
                    categories.add_parent(b.tag, b.shared_tag).await.is_ok(),
                ),
                (
                    "delete B's tag in a shared category",
                    categories.delete_tag(b.shared_tag).await.unwrap_or(false),
                ),
                (
                    "rename B's category",
                    categories
                        .update_category(
                            &b.category,
                            UpdateCategory {
                                label: Some("renamed from site A".to_string()),
                                description: None,
                                hierarchy: None,
                                weight: None,
                            },
                        )
                        .await
                        .is_ok_and(|updated| updated.is_some()),
                ),
                (
                    "delete B's category",
                    categories
                        .delete_category(&b.category)
                        .await
                        .unwrap_or(false),
                ),
                (
                    "comment on B's item through the model",
                    app.state
                        .comments()
                        .create(
                            CreateComment {
                                item_id: b.item,
                                parent_id: None,
                                author_id: admin,
                                subject: None,
                                body: "commented from site A".to_string(),
                                body_format: None,
                                status: Some(1),
                            },
                            &user,
                        )
                        .await
                        .is_ok(),
                ),
                (
                    "add a forward revision to B's item",
                    Item::insert_forward_revision(
                        &app.db,
                        b.item,
                        admin,
                        "drafted from site A",
                        &json!({}),
                        None,
                        "draft",
                    )
                    .await
                    .is_ok(),
                ),
            ]
        })
        .await;

        // A stage of B is no stage on A, as an id that names nothing is, and a
        // site's stages are not made as tags: each refusal says so, so it
        // cannot pass as an unrelated failure.
        let stage_of_b = tenant_scope::scope(
            Scope {
                tenant: tenant_b,
                network_host: false,
            },
            Stage::create(
                &app.db,
                CreateStage {
                    machine_name: format!("s_{}", &Uuid::now_v7().simple().to_string()[20..]),
                    label: format!("{} stage", b.marker),
                    description: None,
                    visibility: None,
                    weight: None,
                    is_default: None,
                },
            ),
        )
        .await
        .expect("a stage of B")
        .id;
        {
            let db = app.db.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM category_tag WHERE id = $1")
                    .bind(stage_of_b)
                    .execute(&db)
                    .await;
            });
        }
        let refusals: Vec<(&str, String, &str)> = tenant_scope::scope(on_a, async {
            let mut publishes = Vec::new();
            for (what, stage) in [
                ("publish B's stage", stage_of_b),
                ("publish a stage nothing has", Uuid::now_v7()),
            ] {
                let outcome = app
                    .state
                    .stage()
                    .publish(stage)
                    .await
                    .map(|_| "published".to_string())
                    .unwrap_or_else(|e| e.to_string().replace(&stage.to_string(), "ID"));
                publishes.push((what, outcome, "no stage 'ID'"));
            }
            let tag = app
                .state
                .categories()
                .create_tag(CreateTag {
                    category_id: "stages".to_string(),
                    label: format!("{} stage", b.marker),
                    description: None,
                    slug: None,
                    weight: None,
                    parent_ids: None,
                })
                .await
                .map(|tag| format!("created {}", tag.id))
                .unwrap_or_else(|e| e.to_string());
            publishes.push(("add a stage tag", tag, "Stages page"));
            publishes
        })
        .await;

        let mut failures: Vec<String> = attempts
            .into_iter()
            .filter(|(_, succeeded)| *succeeded)
            .map(|(what, _)| format!("{what}: succeeded from site A"))
            .collect();
        for (what, outcome, says) in refusals {
            if !outcome.contains(says) {
                failures.push(format!("{what} on site A was not refused: {outcome}"));
            }
        }
        let current: Option<Uuid> =
            sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
                .bind(b.item)
                .fetch_optional(&app.db)
                .await
                .expect("B's item")
                .flatten();
        if current != Some(b.second_revision) {
            failures.push(format!(
                "B's current revision moved from A: {current:?}, not {}",
                b.second_revision
            ));
        }
        failures.extend(b_is_intact(app, &b).await);
        assert!(
            failures.is_empty(),
            "{} scoped write(s) reached site B:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// What a write from A could have done to B, as failures: everything the
/// seed made is still there, unchanged, and nothing was added.
async fn b_is_intact(app: &TestApp, b: &SiteB) -> Vec<String> {
    let mut failures = Vec::new();
    let count = |sql: &'static str| {
        let db = app.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .bind(b.item)
                .fetch_one(&db)
                .await
                .expect("count B's rows")
        }
    };
    let revisions = count("SELECT COUNT(*) FROM item_revision WHERE item_id = $1").await;
    if revisions != 2 {
        failures.push(format!("B's revisions changed from A: {revisions}, not 2"));
    }
    let comments = count("SELECT COUNT(*) FROM comment WHERE item_id = $1").await;
    if comments != 1 {
        failures.push(format!("B's comments changed from A: {comments}, not 1"));
    }
    let title: Option<String> = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
        .bind(b.item)
        .fetch_optional(&app.db)
        .await
        .expect("B's item");
    if !title.as_deref().is_some_and(|t| t.starts_with(&b.marker)) {
        failures.push(format!(
            "B's item was retitled or deleted from A: {title:?}"
        ));
    }
    let body: Option<String> = sqlx::query_scalar("SELECT body FROM comment WHERE id = $1")
        .bind(b.comment)
        .fetch_optional(&app.db)
        .await
        .expect("B's comment");
    // Both were seeded published; an approve, spam or unpublish action from
    // A must not move them.
    let comment_status: Option<i16> =
        sqlx::query_scalar("SELECT status::smallint FROM comment WHERE id = $1")
            .bind(b.comment)
            .fetch_optional(&app.db)
            .await
            .expect("B's comment status");
    if comment_status.is_some_and(|status| status != 1) {
        failures.push(format!(
            "B's comment status changed from A: {comment_status:?}, not 1"
        ));
    }
    let item_status: Option<i16> =
        sqlx::query_scalar("SELECT status::smallint FROM item WHERE id = $1")
            .bind(b.item)
            .fetch_optional(&app.db)
            .await
            .expect("B's item status");
    if item_status.is_some_and(|status| status != 1) {
        failures.push(format!(
            "B's item status changed from A: {item_status:?}, not 1"
        ));
    }
    if !body.as_deref().is_some_and(|t| t.starts_with(&b.marker)) {
        failures.push(format!(
            "B's comment was edited or deleted from A: {body:?}"
        ));
    }
    for tag in [b.tag, b.shared_tag] {
        let label: Option<String> =
            sqlx::query_scalar("SELECT label FROM category_tag_rows WHERE id = $1")
                .bind(tag)
                .fetch_optional(&app.db)
                .await
                .expect("B's tag");
        if !label.as_deref().is_some_and(|t| t.starts_with(&b.marker)) {
            failures.push(format!(
                "B's tag {tag} was renamed or deleted from A: {label:?}"
            ));
        }
    }
    // A root tag has one hierarchy row, with no parent.
    let (roots, parents): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE parent_id IS NULL), \
                COUNT(*) FILTER (WHERE parent_id IS NOT NULL) \
         FROM category_tag_hierarchy WHERE tag_id = $1",
    )
    .bind(b.tag)
    .fetch_one(&app.db)
    .await
    .expect("B's tag hierarchy");
    if (roots, parents) != (1, 0) {
        failures.push(format!(
            "B's tag hierarchy changed from A: {roots} root row(s), {parents} parent(s)"
        ));
    }
    let category: Option<String> = sqlx::query_scalar("SELECT label FROM category WHERE id = $1")
        .bind(&b.category)
        .fetch_optional(&app.db)
        .await
        .expect("B's category");
    if !category
        .as_deref()
        .is_some_and(|t| t.starts_with(&b.marker))
    {
        failures.push(format!(
            "B's category was renamed or deleted from A: {category:?}"
        ));
    }
    failures
}

/// The `tenant_id` a row was stored with.
async fn stored_tenant(app: &TestApp, sql: &'static str, id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(&app.db)
        .await
        .unwrap_or(None)
}

#[test]
fn every_write_on_site_a_stores_site_a() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4d-w", admin).await;
        let (_, cookies) = admin_on(app, &host_a).await;
        let marker = format!("bg4dw{}", &Uuid::now_v7().simple().to_string()[20..]);
        let mut failures = Vec::new();
        let mut expect_a = |what: &str, got: Option<Uuid>| {
            if got != Some(tenant_a) {
                failures.push(format!(
                    "{what}: stored {got:?}, expected site A {tenant_a}"
                ));
            }
        };

        // Item create, through the item form's JSON body.
        let (status, body) = send(
            app,
            &host_a,
            &cookies,
            Method::POST,
            &format!("/item/add/{ITEM_TYPE}"),
            Some(RowBody::Json(
                json!({ "title": format!("{marker} item"), "fields": {}, "status": 1 }),
            )),
        )
        .await;
        assert!(
            status.is_success() || status.is_redirection(),
            "item create on A: {status} {body}"
        );
        let item: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE title = $1")
            .bind(format!("{marker} item"))
            .fetch_one(&app.db)
            .await
            .expect("created item");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(item)
                .execute(&db)
                .await;
        });
        expect_a(
            "item create",
            stored_tenant(app, "SELECT tenant_id FROM item WHERE id = $1", item).await,
        );
        expect_a(
            "item create's first revision",
            stored_tenant(
                app,
                "SELECT tenant_id FROM item_revision WHERE item_id = $1 ORDER BY created LIMIT 1",
                item,
            )
            .await,
        );

        // Item edit: a new revision.
        let (status, body) = send(
            app,
            &host_a,
            &cookies,
            Method::POST,
            &format!("/item/{item}/edit"),
            Some(RowBody::Json(
                json!({ "title": format!("{marker} item edited"), "fields": {} }),
            )),
        )
        .await;
        assert!(
            status.is_success() || status.is_redirection(),
            "item edit on A: {status} {body}"
        );
        let revisions: Vec<Uuid> = sqlx::query_scalar(
            "SELECT tenant_id FROM item_revision WHERE item_id = $1 ORDER BY created, id",
        )
        .bind(item)
        .fetch_all(&app.db)
        .await
        .expect("revisions");
        if revisions.len() < 2 {
            failures.push(format!("item edit on A made no revision ({revisions:?})"));
        }
        for tenant in revisions {
            if tenant != tenant_a {
                failures.push(format!("item edit revision stored {tenant}"));
            }
        }

        // Comment post on A's own item.
        let (status, body) = send(
            app,
            &host_a,
            &cookies,
            Method::POST,
            &format!("/api/v1/item/{item}/comments"),
            Some(RowBody::Json(
                json!({ "body": format!("{marker} comment") }),
            )),
        )
        .await;
        assert!(status.is_success(), "comment post on A: {status} {body}");
        let mut failures2 = Vec::new();
        let comment: Option<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM comment WHERE item_id = $1")
                .bind(item)
                .fetch_optional(&app.db)
                .await
                .expect("comment");
        if comment != Some(tenant_a) {
            failures2.push(format!("comment post: stored {comment:?}"));
        }

        // Category, tag and tag parent.
        let category = format!("bg4d_w_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let db = app.db.clone();
        let cleanup_category = category.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE category_id = $1")
                .bind(&cleanup_category)
                .execute(&db)
                .await;
            let _ = sqlx::query("DELETE FROM category WHERE id = $1")
                .bind(&cleanup_category)
                .execute(&db)
                .await;
        });
        let (status, body) = send(
            app,
            &host_a,
            &cookies,
            Method::POST,
            "/api/v1/category",
            Some(RowBody::Json(
                json!({ "id": category, "label": format!("{marker} category"), "hierarchy": 1 }),
            )),
        )
        .await;
        assert!(status.is_success(), "category create on A: {status} {body}");
        let category_tenant: Option<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM category WHERE id = $1")
                .bind(&category)
                .fetch_optional(&app.db)
                .await
                .expect("category");
        if category_tenant != Some(tenant_a) {
            failures2.push(format!("category create: stored {category_tenant:?}"));
        }
        let mut tag_ids = Vec::new();
        for label in ["parent", "child"] {
            let parent_ids: Vec<Uuid> = tag_ids.clone();
            let (status, body) = send(
                app,
                &host_a,
                &cookies,
                Method::POST,
                "/api/v1/tag",
                Some(RowBody::Json(json!({
                    "category_id": category,
                    "label": format!("{marker} {label}"),
                    "parent_ids": parent_ids,
                }))),
            )
            .await;
            assert!(status.is_success(), "tag create on A: {status} {body}");
            let id: Uuid = serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .expect("tag id in the response");
            tag_ids.push(id);
        }
        for id in &tag_ids {
            let tenant = stored_tenant(
                app,
                "SELECT tenant_id FROM category_tag_rows WHERE id = $1",
                *id,
            )
            .await;
            if tenant != Some(tenant_a) {
                failures2.push(format!("tag create: stored {tenant:?}"));
            }
        }
        let hierarchy: Result<Vec<Uuid>, _> =
            sqlx::query_scalar("SELECT tenant_id FROM category_tag_hierarchy WHERE tag_id = $1")
                .bind(tag_ids[1])
                .fetch_all(&app.db)
                .await;
        match hierarchy {
            Ok(rows) if !rows.is_empty() && rows.iter().all(|t| *t == tenant_a) => {}
            other => failures2.push(format!("tag parent: stored {other:?}")),
        }

        failures.extend(failures2);
        assert!(
            failures.is_empty(),
            "{} write row(s) did not store site A:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// A gather that opts out with `"network_wide": true` lists every site, and
/// is served on the configured network host only; on a site's host it does
/// not exist. A gather that does not opt out lists only the network's own
/// rows even on the network host.
#[test]
fn a_network_wide_gather_answers_on_the_network_host_only() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, network_cookies) = admin_on(app, NETWORK_HOST).await;
        let (host_a, _) = seed_site(app, "bg4d-n", admin).await;
        let (_, tenant_b) = seed_site(app, "bg4d-nb", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        let (_, cookies_a) = admin_on(app, &host_a).await;

        let query_id = format!(
            "bg4d_network_{}",
            &Uuid::now_v7().simple().to_string()[20..]
        );
        let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(json!({
            "query_id": query_id,
            "label": "Every site's newest items",
            "description": null,
            "definition": {
                "base_table": "item",
                "item_type": ITEM_TYPE,
                "network_wide": true,
                "sorts": [{ "field": "created", "direction": "desc" }],
            },
            "display": { "items_per_page": 50 },
            "plugin": "core",
        }))
        .expect("gather definition");
        assert!(query.definition.network_wide);
        app.state
            .gather()
            .register_query(query)
            .await
            .expect("register the network wide gather");
        let gather = app.state.gather().clone();
        let cleanup_id = query_id.clone();
        defer_cleanup(move || async move {
            let _ = gather.delete_query(&cleanup_id).await;
        });

        let mut failures = Vec::new();
        for path in [
            format!("/gather/{query_id}"),
            format!("/api/v1/query/{query_id}"),
            format!("/api/v1/query/{query_id}/execute"),
        ] {
            let (status, body) = send(app, &host_a, &cookies_a, Method::GET, &path, None).await;
            if status != StatusCode::NOT_FOUND || body.contains(&b.marker) {
                failures.push(format!("{path} on site A: {status}, expected 404"));
            }
        }
        let (status, body) = send(
            app,
            NETWORK_HOST,
            &network_cookies,
            Method::GET,
            &format!("/api/v1/query/{query_id}/execute"),
            None,
        )
        .await;
        if status != StatusCode::OK || !body.contains(&b.marker) {
            failures.push(format!(
                "the network wide gather on the network host: {status}, B's item listed: {}",
                body.contains(&b.marker)
            ));
        }
        let (_, body) = send(
            app,
            NETWORK_HOST,
            &network_cookies,
            Method::GET,
            "/api/v1/query/core.all_items/execute",
            None,
        )
        .await;
        if body.contains(&b.marker) {
            failures.push("core.all_items on the network host listed B's item".to_string());
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// What is not a site's own (the main site's stages, the network's
/// vocabularies) it cannot change, re-parent or expand into another site's
/// tree.
#[test]
fn a_site_cannot_change_what_it_only_sees() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4d-oa", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4d-ob", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        give_category(app, &b.shared_category, tenant_a).await;
        let on_a = Scope {
            tenant: tenant_a,
            network_host: false,
        };
        let categories = app.state.categories();

        // Two workflow stages, the main site's, which no other site sees.
        let mut stages = Vec::new();
        for n in 0..2 {
            let stage = categories
                .create_tag(CreateTag {
                    category_id: "stages".to_string(),
                    label: format!("{} stage {n}", b.marker),
                    description: None,
                    slug: None,
                    weight: None,
                    parent_ids: None,
                })
                .await
                .expect("seed a stage");
            stages.push(stage.id);
        }
        let db = app.db.clone();
        let cleanup = stages.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM category_tag WHERE id = ANY($1)")
                .bind(&cleanup)
                .execute(&db)
                .await;
        });

        let mut failures = Vec::new();
        let (reparented, added, stage_renamed, vocabulary_renamed, expanded) =
            tenant_scope::scope(on_a, async {
                (
                    categories.set_parents(stages[0], &[stages[1]]).await,
                    categories.add_parent(stages[0], stages[1]).await,
                    categories
                        .update_tag(
                            stages[0],
                            UpdateTag {
                                label: Some("renamed from site A".to_string()),
                                description: None,
                                slug: None,
                                weight: None,
                            },
                        )
                        .await,
                    categories
                        .update_category(
                            &b.shared_category,
                            UpdateCategory {
                                label: Some("renamed from site A".to_string()),
                                description: None,
                                hierarchy: None,
                                weight: None,
                            },
                        )
                        .await,
                    categories.get_tag_with_descendants(b.tag).await,
                )
            })
            .await;
        if !matches!(reparented, Ok(false)) {
            failures.push(format!("reparenting a stage on A: {reparented:?}"));
        }
        if added.is_ok() {
            failures.push("adding a parent to a stage on A succeeded".to_string());
        }
        if !matches!(stage_renamed, Ok(None)) {
            failures.push(format!("renaming a stage on A reported {stage_renamed:?}"));
        }
        // A's own of the name, and nobody else's (below).
        if !matches!(vocabulary_renamed, Ok(Some(_))) {
            failures.push(format!(
                "renaming A's vocabulary of a shared name reported {vocabulary_renamed:?}"
            ));
        }
        match expanded {
            Ok(ids) if ids.is_empty() => {}
            other => failures.push(format!("B's tag expanded on A: {other:?}")),
        }
        let (stage_parents, stage_label): (i64, String) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM category_tag_hierarchy \
                     WHERE tag_id = $1 AND parent_id IS NOT NULL), \
                    (SELECT label FROM category_tag_rows WHERE id = $1)",
        )
        .bind(stages[0])
        .fetch_one(&app.db)
        .await
        .expect("the stage");
        if stage_parents != 0 || !stage_label.starts_with(&b.marker) {
            failures.push(format!(
                "a stage changed from A: {stage_parents} parent(s), label {stage_label}"
            ));
        }
        let renamed: Vec<Uuid> = sqlx::query_scalar(
            "SELECT tenant_id FROM category WHERE id = $1 AND label NOT LIKE 'shared %'",
        )
        .bind(&b.shared_category)
        .fetch_all(&app.db)
        .await
        .expect("the vocabularies of the shared name");
        if renamed != [tenant_a] {
            failures.push(format!(
                "renaming A's vocabulary of a shared name changed it on {renamed:?}"
            ));
        }
        // Outside a request the expansion is what it was.
        let unscoped = categories
            .get_tag_with_descendants(b.tag)
            .await
            .expect("expand");
        if unscoped != vec![b.tag] {
            failures.push(format!("B's tag expanded outside a request: {unscoped:?}"));
        }

        failures.extend(b_is_intact(app, &b).await);
        assert!(
            failures.is_empty(),
            "{} failure(s):\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// A parent that does not exist, or is another site's, is refused and
/// leaves the tag's hierarchy as it was, inside a `host` request and outside
/// one.
#[test]
fn a_refused_parent_leaves_the_hierarchy_as_it_was() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4d-pa", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4d-pb", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        give_category(app, &b.shared_category, tenant_a).await;
        let on_a = Scope {
            tenant: tenant_a,
            network_host: false,
        };
        let categories = app.state.categories();
        let hierarchy = |tag: Uuid| {
            let db = app.db.clone();
            async move {
                sqlx::query_as::<_, (Option<Uuid>,)>(
                    "SELECT parent_id FROM category_tag_hierarchy WHERE tag_id = $1 \
                     ORDER BY parent_id NULLS FIRST",
                )
                .bind(tag)
                .fetch_all(&db)
                .await
                .expect("hierarchy")
            }
        };
        let nowhere = Uuid::now_v7();
        let mut failures = Vec::new();

        // Outside a request: B's root tag, and a parent that does not exist.
        let before = hierarchy(b.tag).await;
        let set = categories.set_parents(b.tag, &[nowhere]).await;
        let added = categories.add_parent(b.tag, nowhere).await;
        if set.is_ok() || added.is_ok() {
            failures.push(format!(
                "a missing parent was accepted: set {set:?}, add {added:?}"
            ));
        }
        if hierarchy(b.tag).await != before {
            failures.push("a missing parent changed B's tag hierarchy".to_string());
        }

        // On A: A's own tag, and B's tag as its parent.
        let own = tenant_scope::scope(
            on_a,
            categories.create_tag(CreateTag {
                category_id: b.shared_category.clone(),
                label: "A's tag".to_string(),
                description: None,
                slug: None,
                weight: None,
                parent_ids: None,
            }),
        )
        .await
        .expect("A's tag");
        let created = tenant_scope::scope(
            on_a,
            categories.create_tag(CreateTag {
                category_id: b.shared_category.clone(),
                label: "A's child of B".to_string(),
                description: None,
                slug: None,
                weight: None,
                parent_ids: Some(vec![b.tag]),
            }),
        )
        .await;
        let before = hierarchy(own.id).await;
        let (set, added) = tenant_scope::scope(on_a, async {
            (
                categories.set_parents(own.id, &[b.tag]).await,
                categories.add_parent(own.id, b.tag).await,
            )
        })
        .await;
        if created.is_ok() || set.is_ok() || added.is_ok() {
            failures.push(format!(
                "B's tag was accepted as a parent on A: create {:?}, set {set:?}, add {added:?}",
                created.map(|t| t.id)
            ));
        }
        if hierarchy(own.id).await != before {
            failures.push("refusing B's tag as a parent changed A's tag".to_string());
        }
        failures.extend(b_is_intact(app, &b).await);
        assert!(
            failures.is_empty(),
            "{} failure(s):\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// A gather over a shared table (redirects) joining tags reaches only the
/// request's site's tags; and a network wide definition run directly on a
/// site host is refused. The redirect is on the network and on site A, as a
/// gather over redirects on A's host lists A's alone; both name B's tag.
#[test]
fn a_gather_from_a_shared_table_joins_only_this_sites_tags() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4d-ga", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4d-gb", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        common::ensure_plugin_tables(app, "trovato_redirects");
        let slug: String = sqlx::query_scalar("SELECT slug FROM category_tag_rows WHERE id = $1")
            .bind(b.tag)
            .fetch_one(&app.db)
            .await
            .expect("B's tag slug");
        let source = format!("/{}", b.marker);
        let (db, seeded) = (app.db.clone(), source.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM redirect WHERE source = $1")
                .bind(&seeded)
                .execute(&db)
                .await;
        });
        for tenant in [trovato_kernel::models::tenant::DEFAULT_TENANT_ID, tenant_a] {
            sqlx::query(
                "INSERT INTO redirect (source, destination, tenant_id) VALUES ($1, $2, $3)",
            )
            .bind(&source)
            .bind(&slug)
            .bind(tenant)
            .execute(&app.db)
            .await
            .expect("seed a redirect");
        }
        let definition: trovato_kernel::gather::QueryDefinition = serde_json::from_value(json!({
            "base_table": "redirect",
            "stage_aware": false,
            "fields": [
                { "field_name": "source", "table_alias": null, "label": null },
                { "field_name": "label", "table_alias": "t", "label": "tag_label" }
            ],
            // This test's rows alone, however many redirects there are.
            "filters": [{
                "exposed": false,
                "field": "source",
                "operator": "equals",
                "value": source
            }],
            "relationships": [{
                "name": "t",
                "target_table": "category_tag",
                "join_type": "left",
                "local_field": "destination",
                "foreign_field": "slug"
            }]
        }))
        .expect("definition");
        let display = trovato_kernel::gather::QueryDisplay {
            items_per_page: Some(50),
            ..Default::default()
        };
        let context = trovato_kernel::gather::QueryContext {
            viewer: Some(admin_context()),
            ..Default::default()
        };
        let run = |definition: trovato_kernel::gather::QueryDefinition| {
            let display = display.clone();
            let context = context.clone();
            async move {
                app.state
                    .gather()
                    .execute_definition(
                        &definition,
                        &display,
                        1,
                        std::collections::HashMap::new(),
                        LIVE_STAGE_ID,
                        &context,
                    )
                    .await
                    .map(|result| serde_json::to_string(&result.items).unwrap_or_default())
            }
        };
        let mut failures = Vec::new();

        // Positive control: outside a request the join reaches B's tag.
        match run(definition.clone()).await {
            Ok(rows) if rows.contains(&format!("{} tag", b.marker)) => {}
            other => failures.push(format!("the join outside a request: {other:?}")),
        }
        let on_a = Scope {
            tenant: tenant_a,
            network_host: false,
        };
        match tenant_scope::scope(on_a, run(definition.clone())).await {
            Ok(rows) if rows.contains(&source) && !rows.contains(&format!("{} tag", b.marker)) => {}
            other => failures.push(format!("the join on site A: {other:?}")),
        }

        let network_wide: trovato_kernel::gather::QueryDefinition =
            serde_json::from_value(json!({ "base_table": "item", "network_wide": true }))
                .expect("definition");
        if let Ok(rows) = tenant_scope::scope(on_a, run(network_wide)).await {
            failures.push(format!(
                "a network wide definition answered on site A: {} byte(s)",
                rows.len()
            ));
        }
        failures.extend(b_is_intact(app, &b).await);
        assert!(
            failures.is_empty(),
            "{} failure(s):\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// A known foreign item is answered from the item cache: once A has asked
/// for B's item, A asking again costs no database read, so even the row
/// moving onto A is not seen until the cache is told.
#[test]
fn a_known_foreign_item_is_answered_from_the_cache() {
    run_test(async {
        let app = host_app();
        // Alone: no other test's write may clear the cache meanwhile.
        let _turn = cache_turn_write().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4d-ca", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4d-cb", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        // Let the seed's own generation bumps clear what they will first.
        tokio::time::sleep(trovato_kernel::cache::generation::SETTLE).await;
        let on_a = Scope {
            tenant: tenant_a,
            network_host: false,
        };
        let items = app.state.items();
        let first = tenant_scope::scope(on_a, items.load(b.item)).await;
        // A direct statement: no generation bump, no cache clear.
        // Authored by an account of the site it is on, as the database requires.
        let (author_a, author_b) = (
            app.account_on(tenant_a, admin).await,
            app.account_on(tenant_b, admin).await,
        );
        sqlx::query("UPDATE item SET tenant_id = $1, author_id = $3 WHERE id = $2")
            .bind(tenant_a)
            .bind(b.item)
            .bind(author_a)
            .execute(&app.db)
            .await
            .expect("move B's item onto A");
        let again = tenant_scope::scope(on_a, items.load(b.item)).await;
        sqlx::query("UPDATE item SET tenant_id = $1, author_id = $3 WHERE id = $2")
            .bind(tenant_b)
            .bind(b.item)
            .bind(author_b)
            .execute(&app.db)
            .await
            .expect("move B's item back");
        items.invalidate(b.item);
        assert!(
            matches!(first, Ok(None)) && matches!(again, Ok(None)),
            "a cached foreign item was read again: first {:?}, again {:?}",
            first.map(|i| i.map(|i| i.title)),
            again.map(|i| i.map(|i| i.title))
        );
    });
}

// ---------------------------------------------------------------------------
// Part 3 (BG4e): aliases, redirects, files, menu links and tiles per site.
// ---------------------------------------------------------------------------

use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::models::{CreateMenuLink, CreateUrlAlias, MenuLink, UrlAlias};
use trovato_kernel::services::redirect::Redirect;

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: false,
    }
}

async fn enable_redirects(app: &TestApp) {
    app.ensure_plugin_enabled("trovato_redirects").await;
    common::ensure_plugin_tables(app, "trovato_redirects");
}

/// An item made on `tenant`'s site, titled `title`.
async fn item_on(
    app: &TestApp,
    tenant: Uuid,
    title: &str,
    author: Uuid,
    fields: serde_json::Value,
) -> Result<Uuid, String> {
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
                    fields: Some(fields),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("tenant isolation test".to_string()),
                },
                &admin_context(),
            )
            .await
            .map(|item| item.id)
            .map_err(|e| format!("{e:#}"))
    })
    .await
}

/// A text file stored on `tenant`'s site through the upload service, removed
/// again (row and bytes) when the test ends.
async fn file_on(
    app: &TestApp,
    tenant: Uuid,
    owner: Uuid,
    name: &str,
) -> trovato_kernel::file::UploadResult {
    let uploaded = tenant_scope::scope(scope_of(tenant), async {
        app.state
            .files()
            .upload(owner, name, "text/plain", b"tenant isolation test")
            .await
            .expect("upload")
    })
    .await;
    let state = app.state.clone();
    let db = app.db.clone();
    let (id, uri) = (uploaded.id, uploaded.uri.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM file_managed WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
        let _ = state.files().storage().delete(&uri).await;
    });
    uploaded
}

/// A request's status and `Location`, without following it.
async fn raw_get(
    app: &TestApp,
    host: &str,
    cookies: &str,
    path: &str,
) -> (StatusCode, Option<String>) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (response.status(), location)
}

/// A request's status and `Location` through the redirect middleware on its
/// own, behind the site resolution the real stack runs it behind. (The test
/// app's router carries no redirect layer.)
async fn follow_redirect(app: &TestApp, host: &str, path: &str) -> (StatusCode, Option<String>) {
    use tower::ServiceExt;
    let router = axum::Router::new()
        .fallback(|| async { "no redirect" })
        .layer(axum::middleware::from_fn_with_state(
            app.state.clone(),
            trovato_kernel::middleware::check_redirect,
        ))
        .layer(axum::middleware::from_fn_with_state(
            app.state.clone(),
            trovato_kernel::middleware::resolve_tenant,
        ));
    let response = router
        .oneshot(
            Request::get(path)
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (response.status(), location)
}

#[test]
fn aliases_and_redirects_resolve_per_site() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        enable_redirects(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4e-ar-a", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4e-ar-b", admin).await;
        let (_, cookies_a) = admin_on(app, &host_a).await;
        let (_, cookies_b) = admin_on(app, &host_b).await;
        let m = Uuid::now_v7().simple().to_string()[16..].to_string();
        let title_a = format!("ALPHAPAGE{m}");
        let title_b = format!("BRAVOPAGE{m}");
        let item_a = item_on(app, tenant_a, &title_a, admin, json!({}))
            .await
            .expect("A's item");
        let item_b = item_on(app, tenant_b, &title_b, admin, json!({}))
            .await
            .expect("B's item");
        let mut failures = Vec::new();

        // The same alias on both sites, each to its own item: one unique
        // key per site, not per install.
        let shared = format!("/shared-{m}");
        let only_b = format!("/only-b-{m}");
        for (tenant, item) in [(tenant_a, item_a), (tenant_b, item_b)] {
            let made = tenant_scope::scope(
                scope_of(tenant),
                UrlAlias::create(
                    &app.db,
                    CreateUrlAlias {
                        source: format!("/item/{item}"),
                        alias: shared.clone(),
                        language: Some("en".to_string()),
                        stage_id: Some(LIVE_STAGE_ID),
                    },
                ),
            )
            .await;
            if let Err(e) = made {
                failures.push(format!("the same alias on two sites was refused: {e:#}"));
            }
        }
        let only_b_alias = tenant_scope::scope(
            scope_of(tenant_b),
            UrlAlias::create(
                &app.db,
                CreateUrlAlias {
                    source: format!("/item/{item_b}"),
                    alias: only_b.clone(),
                    language: Some("en".to_string()),
                    stage_id: Some(LIVE_STAGE_ID),
                },
            ),
        )
        .await
        .expect("B's own alias");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for tenant in [tenant_a, tenant_b] {
                let _ = sqlx::query("DELETE FROM url_alias WHERE tenant_id = $1")
                    .bind(tenant)
                    .execute(&db)
                    .await;
            }
        });
        let _ = only_b_alias;

        let (status, body) = send(app, &host_a, &cookies_a, Method::GET, &shared, None).await;
        if !status.is_success() || !body.contains(&title_a) || body.contains(&title_b) {
            failures.push(format!(
                "{shared} on A: {status}, shows A {}, shows B {}",
                body.contains(&title_a),
                body.contains(&title_b)
            ));
        }
        let (status, body) = send(app, &host_b, &cookies_b, Method::GET, &shared, None).await;
        if !status.is_success() || !body.contains(&title_b) || body.contains(&title_a) {
            failures.push(format!(
                "{shared} on B: {status}, shows B {}, shows A {}",
                body.contains(&title_b),
                body.contains(&title_a)
            ));
        }
        // B's own alias answers on B, and on A it is a missing page.
        let (status, body) = send(app, &host_b, &cookies_b, Method::GET, &only_b, None).await;
        if !status.is_success() || !body.contains(&title_b) {
            failures.push(format!("positive control {only_b} on B: {status}"));
        }
        let (status, body) = send(app, &host_a, &cookies_a, Method::GET, &only_b, None).await;
        if status != StatusCode::NOT_FOUND || body.contains(&title_b) {
            failures.push(format!(
                "B's alias {only_b} on A: {status}, shows B {}",
                body.contains(&title_b)
            ));
        }
        let (missing, _) = raw_get(app, &host_a, &cookies_a, &format!("/never-made-{m}")).await;
        if missing != StatusCode::NOT_FOUND {
            failures.push(format!("a missing path on A is {missing}, not 404"));
        }

        // The alias lookups the item pages and lists use.
        let sources = tenant_scope::scope(
            scope_of(tenant_a),
            UrlAlias::sources_for_aliases(
                &app.db,
                &[shared.clone(), only_b.clone()],
                &[LIVE_STAGE_ID],
                "en",
            ),
        )
        .await
        .expect("sources on A");
        if sources.get(&shared) != Some(&format!("/item/{item_a}")) || sources.contains_key(&only_b)
        {
            failures.push(format!("alias sources on A: {sources:?}"));
        }
        let canonical = tenant_scope::scope(
            scope_of(tenant_a),
            UrlAlias::get_canonical_alias(&app.db, &format!("/item/{item_b}")),
        )
        .await
        .expect("canonical on A");
        if canonical.is_some() {
            failures.push(format!(
                "B's item has a canonical alias on A: {canonical:?}"
            ));
        }
        let own_canonical = tenant_scope::scope(
            scope_of(tenant_a),
            UrlAlias::get_canonical_alias(&app.db, &format!("/item/{item_a}")),
        )
        .await
        .expect("A's canonical on A");
        if own_canonical.as_deref() != Some(shared.as_str()) {
            failures.push(format!(
                "positive control: A's own item's canonical alias is {own_canonical:?}"
            ));
        }
        let (_, listed) = tenant_scope::scope(
            scope_of(tenant_a),
            UrlAlias::admin_page(&app.db, None, "created DESC", 100, 0),
        )
        .await
        .map(|(rows, total)| (total, rows))
        .expect("alias admin on A");
        if listed
            .iter()
            .any(|a| a.source.contains(&item_b.to_string()))
        {
            failures.push("the alias admin on A lists B's alias".to_string());
        }
        if !listed
            .iter()
            .any(|a| a.source.contains(&item_a.to_string()))
        {
            failures.push("positive control: the alias admin on A lacks A's own alias".to_string());
        }

        // The same redirect source on both sites, each to its own target.
        let old = format!("/old-{m}");
        let b_only_old = format!("/b-old-{m}");
        for (tenant, target) in [
            (tenant_a, format!("/target-a-{m}")),
            (tenant_b, format!("/target-b-{m}")),
        ] {
            if let Err(e) = tenant_scope::scope(
                scope_of(tenant),
                Redirect::create(&app.db, &old, &target, 301, "en"),
            )
            .await
            {
                failures.push(format!(
                    "the same redirect source on two sites was refused: {e:#}"
                ));
            }
        }
        tenant_scope::scope(
            scope_of(tenant_b),
            Redirect::create(&app.db, &b_only_old, "/elsewhere", 301, "en"),
        )
        .await
        .expect("B's own redirect");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for tenant in [tenant_a, tenant_b] {
                let _ = sqlx::query("DELETE FROM redirect WHERE tenant_id = $1")
                    .bind(tenant)
                    .execute(&db)
                    .await;
            }
        });
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::Redirects,
        );
        if let Some(cache) = app.state.redirect_cache() {
            cache.clear();
        }
        // Twice each: the second answer comes from the cache, where a key
        // without the site would hand one site the other's entry.
        for _ in 0..2 {
            for (host, _cookies, want) in [
                (&host_a, &cookies_a, format!("/target-a-{m}")),
                (&host_b, &cookies_b, format!("/target-b-{m}")),
            ] {
                let (status, location) = follow_redirect(app, host, &old).await;
                if status != StatusCode::MOVED_PERMANENTLY
                    || location.as_deref() != Some(want.as_str())
                {
                    failures.push(format!(
                        "{old} on {host}: {status} {location:?}, wanted 301 {want}"
                    ));
                }
            }
        }
        let (status, location) = follow_redirect(app, &host_b, &b_only_old).await;
        if status != StatusCode::MOVED_PERMANENTLY || location.as_deref() != Some("/elsewhere") {
            failures.push(format!(
                "positive control {b_only_old} on B: {status} {location:?}"
            ));
        }
        for _ in 0..2 {
            let (status, location) = follow_redirect(app, &host_a, &b_only_old).await;
            if status.is_redirection() || location.is_some() {
                failures.push(format!("B's redirect fired on A: {status} {location:?}"));
            }
        }
        // A's admin never lists, loads or deletes B's redirect.
        let b_redirect: Uuid =
            sqlx::query_scalar("SELECT id FROM redirect WHERE tenant_id = $1 AND source = $2")
                .bind(tenant_b)
                .bind(&b_only_old)
                .fetch_one(&app.db)
                .await
                .expect("B's redirect row");
        let (found, deleted, listed) = tenant_scope::scope(scope_of(tenant_a), async {
            (
                Redirect::find_by_id(&app.db, b_redirect)
                    .await
                    .expect("find")
                    .is_some(),
                Redirect::delete(&app.db, b_redirect).await.expect("delete"),
                Redirect::list_all(&app.db, 100, 0)
                    .await
                    .expect("list")
                    .iter()
                    .any(|r| r.id == b_redirect),
            )
        })
        .await;
        if found || deleted || listed {
            failures.push(format!(
                "A reached B's redirect: found {found}, deleted {deleted}, listed {listed}"
            ));
        }
        // The same calls on B's own site do reach it.
        let (found_b, listed_b) = tenant_scope::scope(scope_of(tenant_b), async {
            (
                Redirect::find_by_id(&app.db, b_redirect)
                    .await
                    .expect("find on B")
                    .is_some(),
                Redirect::list_all(&app.db, 100, 0)
                    .await
                    .expect("list on B")
                    .iter()
                    .any(|r| r.id == b_redirect),
            )
        })
        .await;
        if !found_b || !listed_b {
            failures.push(format!(
                "positive control: B's own redirect: found {found_b}, listed {listed_b}"
            ));
        }

        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

#[test]
fn files_never_cross_sites() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4e-f-a", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4e-f-b", admin).await;
        let (_, cookies_a) = admin_on(app, &host_a).await;
        let (_, cookies_b) = admin_on(app, &host_b).await;
        let m = Uuid::now_v7().simple().to_string()[16..].to_string();
        let mut failures = Vec::new();

        let file_a = file_on(app, tenant_a, admin, &format!("a-{m}.txt")).await;
        let file_b = file_on(app, tenant_b, admin, &format!("b-{m}.txt")).await;

        // An upload stores the site it was made on.
        for (what, file, want) in [
            ("A's upload", &file_a, tenant_a),
            ("B's upload", &file_b, tenant_b),
        ] {
            let stored = stored_tenant(
                app,
                "SELECT tenant_id FROM file_managed WHERE id = $1",
                file.id,
            )
            .await;
            if stored != Some(want) {
                failures.push(format!("{what} stored {stored:?}, expected {want}"));
            }
        }

        // The serving routes that run in this app: by URL and by id. (The image
        // derivative route is gated on the image styles plugin being enabled
        // when the app is built, which this app is not, and it runs the same
        // `file_access` check as the by URL route.)
        let path_a = file_a.uri.trim_start_matches("local://").to_string();
        let path_b = file_b.uri.trim_start_matches("local://").to_string();
        let (control, _) = raw_get(app, &host_a, &cookies_a, &format!("/files/{path_a}")).await;
        if control != StatusCode::OK {
            failures.push(format!(
                "positive control: A's own file by URL is {control}"
            ));
        }
        let (control, _) = raw_get(app, &host_a, &cookies_a, &format!("/file/{}", file_a.id)).await;
        if control != StatusCode::OK {
            failures.push(format!("positive control: A's own file by id is {control}"));
        }
        let (control, _) = raw_get(app, &host_b, &cookies_b, &format!("/files/{path_b}")).await;
        if control != StatusCode::OK {
            failures.push(format!(
                "positive control: B's own file by URL is {control}"
            ));
        }
        let missing_name = format!("2099/01/{}_missing.txt", Uuid::now_v7());
        for (route, foreign, missing) in [
            (
                "by URL",
                format!("/files/{path_b}"),
                format!("/files/{missing_name}"),
            ),
            (
                "by id",
                format!("/file/{}", file_b.id),
                format!("/file/{}", Uuid::now_v7()),
            ),
        ] {
            let (foreign_status, _) = raw_get(app, &host_a, &cookies_a, &foreign).await;
            let (missing_status, _) = raw_get(app, &host_a, &cookies_a, &missing).await;
            if foreign_status != missing_status || foreign_status != StatusCode::NOT_FOUND {
                failures.push(format!(
                    "B's file {route} on A: {foreign_status}, a missing file is {missing_status}"
                ));
            }
        }

        // Listings and the service reads never name B's file on A.
        let (listed, got, in_admin_page) = tenant_scope::scope(scope_of(tenant_a), async {
            let files = app.state.files();
            (
                files
                    .list_paginated(1000, 0)
                    .await
                    .expect("list")
                    .iter()
                    .any(|f| f.id == file_b.id),
                files.get(file_b.id).await.expect("get").is_some(),
                files
                    .admin_page(None, None, "created DESC", 1000, 0)
                    .await
                    .expect("admin page")
                    .0
                    .iter()
                    .any(|f| f.id == file_b.id),
            )
        })
        .await;
        if listed || got || in_admin_page {
            failures.push(format!("B's file on A: listed {listed}, read by id {got}, in the admin page {in_admin_page}"));
        }
        let deleted = tenant_scope::scope(scope_of(tenant_a), app.state.files().delete(file_b.id))
            .await
            .unwrap_or(false);
        let still: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM file_managed WHERE id = $1)")
                .bind(file_b.id)
                .fetch_one(&app.db)
                .await
                .expect("exists");
        if deleted || !still {
            failures.push(format!(
                "A deleted B's file: {deleted}, row remains {still}"
            ));
        }

        // Attaching: A's item may reference A's file, never B's.
        let own = item_on(
            app,
            tenant_a,
            &format!("with-own-{m}"),
            admin,
            json!({ "note": file_a.url }),
        )
        .await;
        match own {
            Ok(item) => {
                let stored = stored_tenant(
                    app,
                    "SELECT tenant_id FROM item_reference WHERE source_id = $1",
                    item,
                )
                .await;
                if stored != Some(tenant_a) {
                    failures.push(format!("a file reference on A stored {stored:?}"));
                }
            }
            Err(e) => failures.push(format!("A's item could not reference A's file: {e}")),
        }
        // B's file is, to A, a file that does not exist: an item naming it
        // (by its URL or by its path) is saved exactly as one naming a file
        // that exists nowhere, and holds no reference to it. A refusal would
        // tell A that B has such a file.
        let missing_url = format!("/files/2099/01/{}_missing.txt", Uuid::now_v7());
        for (what, note) in [
            ("B's file by URL", file_b.url.clone()),
            ("B's file by path", format!("/files/{path_b}")),
            ("a missing file", missing_url),
        ] {
            match item_on(
                app,
                tenant_a,
                &format!("with-{}-{m}", what.replace(' ', "-").replace('\'', "")),
                admin,
                json!({ "note": note }),
            )
            .await
            {
                Ok(item) => {
                    let refs: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM item_reference WHERE source_id = $1",
                    )
                    .bind(item)
                    .fetch_one(&app.db)
                    .await
                    .expect("count refs");
                    if refs != 0 {
                        failures.push(format!(
                            "A's item naming {what} holds {refs} file reference(s)"
                        ));
                    }
                }
                Err(e) => failures.push(format!("A's item naming {what} was refused: {e}")),
            }
        }
        // B's file is still B's, and still not referenced by anything on A.
        let b_refs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM item_reference r JOIN file_managed f ON f.media_id = r.target_id WHERE f.id = $1")
                .bind(file_b.id)
                .fetch_one(&app.db)
                .await
                .expect("count B's refs");
        if b_refs != 0 {
            failures.push(format!("B's file holds {b_refs} reference(s) from A"));
        }
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for tenant in [tenant_a, tenant_b] {
                let _ =
                    sqlx::query("DELETE FROM item WHERE tenant_id = $1 AND title LIKE 'with-%'")
                        .bind(tenant)
                        .execute(&db)
                        .await;
            }
        });

        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

#[test]
fn menu_links_and_tiles_render_per_site() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4e-m-a", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4e-m-b", admin).await;
        let (_, cookies_a) = admin_on(app, &host_a).await;
        let (_, cookies_b) = admin_on(app, &host_b).await;
        let m = Uuid::now_v7().simple().to_string()[16..].to_string();
        let mut failures = Vec::new();
        let item_a = item_on(app, tenant_a, &format!("page-a-{m}"), admin, json!({}))
            .await
            .expect("A's item");
        let item_b = item_on(app, tenant_b, &format!("page-b-{m}"), admin, json!({}))
            .await
            .expect("B's item");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for tenant in [tenant_a, tenant_b] {
                sqlx::query("DELETE FROM item WHERE kind = 7 AND tenant_id = $1")
                    .bind(tenant)
                    .execute(&db)
                    .await
                    .expect("remove the links");
                let _ = sqlx::query(common::tiles::REMOVE_OF_SITE)
                    .bind(tenant)
                    .execute(&db)
                    .await;
            }
        });

        // The same link path on both sites, in the same menu: one unique
        // key per site.
        let shared_path = format!("/about-{m}");
        for (tenant, title) in [
            (tenant_a, format!("ALPHALINK{m}")),
            (tenant_b, format!("BRAVOLINK{m}")),
        ] {
            let made = tenant_scope::scope(
                scope_of(tenant),
                MenuLink::create(
                    &app.db,
                    CreateMenuLink {
                        menu_name: Some("user".to_string()),
                        path: shared_path.clone(),
                        title,
                        parent_id: None,
                        weight: Some(0),
                        hidden: Some(false),
                        plugin: None,
                        stage_id: Some(LIVE_STAGE_ID),
                    },
                ),
            )
            .await;
            if let Err(e) = made {
                failures.push(format!(
                    "the same menu link path on two sites was refused: {e:#}"
                ));
            }
        }
        for (tenant, name, body) in [
            (tenant_a, "alpha", format!("ALPHATILE{m}")),
            (tenant_b, "bravo", format!("BRAVOTILE{m}")),
        ] {
            tenant_scope::scope(
                scope_of(tenant),
                Tile::create(
                    &app.db,
                    CreateTile {
                        machine_name: format!("bg4e_{name}_{m}"),
                        label: format!("{name} tile"),
                        region: Some("sidebar".to_string()),
                        tile_type: Some("custom_html".to_string()),
                        config: Some(json!({ "body": body, "format": "plain_text" })),
                        visibility: None,
                        weight: Some(0),
                        status: Some(1),
                        plugin: None,
                        stage_id: Some(LIVE_STAGE_ID),
                    },
                ),
            )
            .await
            .expect("create tile");
        }
        // A `docs` menu on each site, B's linking A's page as well as its own,
        // and a docs tree naming it on each (BG46b).
        for (tenant, title, pages) in [
            (tenant_a, format!("ALPHADOCS{m}"), vec![item_a]),
            (tenant_b, format!("BRAVODOCS{m}"), vec![item_a, item_b]),
        ] {
            tenant_scope::scope(scope_of(tenant), async {
                for page in pages {
                    let path = format!("/item/{page}");
                    MenuLink::create(
                        &app.db,
                        CreateMenuLink {
                            menu_name: Some("docs".to_string()),
                            path,
                            title: title.clone(),
                            parent_id: None,
                            weight: Some(0),
                            hidden: Some(false),
                            plugin: None,
                            stage_id: Some(LIVE_STAGE_ID),
                        },
                    )
                    .await
                    .expect("create docs link");
                }
                Tile::create(
                    &app.db,
                    CreateTile {
                        machine_name: format!("bg46b_docs_{m}"),
                        label: "Docs".to_string(),
                        region: Some("sidebar".to_string()),
                        tile_type: Some("menu".to_string()),
                        config: Some(json!({ "menu_name": "docs", "display": "docs_tree" })),
                        visibility: None,
                        weight: Some(1),
                        status: Some(1),
                        plugin: None,
                        stage_id: Some(LIVE_STAGE_ID),
                    },
                )
                .await
                .expect("create docs tile");
            })
            .await;
        }
        trovato_kernel::menu::invalidate_config_menus();

        // An item page draws the sidebar; the account page draws the menu.
        let page_a = format!("/item/{item_a}");
        let page_b = format!("/item/{item_b}");
        let (_, item_html_a) = send(app, &host_a, &cookies_a, Method::GET, &page_a, None).await;
        let (_, item_html_b) = send(app, &host_b, &cookies_b, Method::GET, &page_b, None).await;
        let (_, profile_a) =
            send(app, &host_a, &cookies_a, Method::GET, "/user/profile", None).await;
        let (_, profile_b) =
            send(app, &host_b, &cookies_b, Method::GET, "/user/profile", None).await;
        for (what, html, shows, hides) in [
            (
                "A's tile on A",
                &item_html_a,
                format!("ALPHATILE{m}"),
                format!("BRAVOTILE{m}"),
            ),
            (
                "B's tile on B",
                &item_html_b,
                format!("BRAVOTILE{m}"),
                format!("ALPHATILE{m}"),
            ),
            (
                "A's docs menu on A",
                &item_html_a,
                format!("ALPHADOCS{m}"),
                format!("BRAVODOCS{m}"),
            ),
            (
                "B's docs menu on B",
                &item_html_b,
                format!("BRAVODOCS{m}"),
                format!("ALPHADOCS{m}"),
            ),
            (
                "A's menu link on A",
                &profile_a,
                format!("ALPHALINK{m}"),
                format!("BRAVOLINK{m}"),
            ),
            (
                "B's menu link on B",
                &profile_b,
                format!("BRAVOLINK{m}"),
                format!("ALPHALINK{m}"),
            ),
        ] {
            if !html.contains(&shows) {
                failures.push(format!("positive control: {what} is not shown"));
            }
            if html.contains(&hides) {
                failures.push(format!("{what}: the other site's {hides} is shown"));
            }
        }

        // The admin reads: A never lists or loads B's.
        let b_link: Uuid = sqlx::query_scalar(common::menu_links::sql(
            "SELECT id FROM {links} l WHERE tenant_id = $1 AND path = $2",
        ))
        .bind(tenant_b)
        .bind(&shared_path)
        .fetch_one(&app.db)
        .await
        .expect("B's link");
        let b_tile: Uuid = sqlx::query_scalar("SELECT id FROM tile_placement WHERE tenant_id = $1")
            .bind(tenant_b)
            .fetch_one(&app.db)
            .await
            .expect("B's tile");
        let (link_found, links_listed, link_deleted, tile_found, tiles_listed, tile_deleted) =
            tenant_scope::scope(scope_of(tenant_a), async {
                (
                    MenuLink::find_by_id(&app.db, b_link)
                        .await
                        .expect("link")
                        .is_some(),
                    MenuLink::find_by_menu_and_stage(&app.db, "user", LIVE_STAGE_ID)
                        .await
                        .expect("links")
                        .iter()
                        .any(|l| l.id == b_link),
                    MenuLink::delete(&app.db, b_link)
                        .await
                        .expect("delete link"),
                    Tile::find_by_id(&app.db, b_tile)
                        .await
                        .expect("tile")
                        .is_some(),
                    Tile::list_all(&app.db)
                        .await
                        .expect("tiles")
                        .iter()
                        .any(|t| t.id == b_tile),
                    Tile::delete(&app.db, b_tile).await.expect("delete tile"),
                )
            })
            .await;
        if link_found || links_listed || link_deleted || tile_found || tiles_listed || tile_deleted
        {
            failures.push(format!(
                "A reached B's rows: link found {link_found}, listed {links_listed}, deleted {link_deleted}; tile found {tile_found}, listed {tiles_listed}, deleted {tile_deleted}"
            ));
        }
        // The same calls on B's own site do reach them.
        let (b_link_found, b_links_listed, b_tile_found, b_tiles_listed) =
            tenant_scope::scope(scope_of(tenant_b), async {
                (
                    MenuLink::find_by_id(&app.db, b_link)
                        .await
                        .expect("link on B")
                        .is_some(),
                    MenuLink::find_by_menu_and_stage(&app.db, "user", LIVE_STAGE_ID)
                        .await
                        .expect("links on B")
                        .iter()
                        .any(|l| l.id == b_link),
                    Tile::find_by_id(&app.db, b_tile)
                        .await
                        .expect("tile on B")
                        .is_some(),
                    Tile::list_all(&app.db)
                        .await
                        .expect("tiles on B")
                        .iter()
                        .any(|t| t.id == b_tile),
                )
            })
            .await;
        if !(b_link_found && b_links_listed && b_tile_found && b_tiles_listed) {
            failures.push(format!(
                "positive control: B's own rows: link {b_link_found}/{b_links_listed}, tile {b_tile_found}/{b_tiles_listed}"
            ));
        }

        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// One write per table, made on site A through the code the routes call:
/// each stores A's `tenant_id`.
#[test]
fn every_part_three_write_on_site_a_stores_site_a() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        enable_redirects(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4e-w", admin).await;
        let m = Uuid::now_v7().simple().to_string()[16..].to_string();
        let mut failures = Vec::new();
        let item = item_on(app, tenant_a, &format!("w-{m}"), admin, json!({}))
            .await
            .expect("item");
        let file = file_on(app, tenant_a, admin, &format!("w-{m}.txt")).await;
        let referencing = item_on(
            app,
            tenant_a,
            &format!("w-ref-{m}"),
            admin,
            json!({ "note": file.url }),
        )
        .await
        .expect("item with a file");
        let alias = tenant_scope::scope(
            scope_of(tenant_a),
            UrlAlias::create(
                &app.db,
                CreateUrlAlias {
                    source: format!("/item/{item}"),
                    alias: format!("/w-{m}"),
                    language: Some("en".to_string()),
                    stage_id: Some(LIVE_STAGE_ID),
                },
            ),
        )
        .await
        .expect("alias");
        let redirect = tenant_scope::scope(
            scope_of(tenant_a),
            Redirect::create(&app.db, &format!("/w-old-{m}"), "/w-new", 301, "en"),
        )
        .await
        .expect("redirect");
        let link = tenant_scope::scope(
            scope_of(tenant_a),
            MenuLink::create(
                &app.db,
                CreateMenuLink {
                    menu_name: Some("user".to_string()),
                    path: format!("/w-{m}"),
                    title: "w".to_string(),
                    parent_id: None,
                    weight: Some(0),
                    hidden: Some(false),
                    plugin: None,
                    stage_id: Some(LIVE_STAGE_ID),
                },
            ),
        )
        .await
        .expect("link");
        let tile = tenant_scope::scope(
            scope_of(tenant_a),
            Tile::create(
                &app.db,
                CreateTile {
                    machine_name: format!("bg4e_w_{m}"),
                    label: "w".to_string(),
                    region: Some("sidebar".to_string()),
                    tile_type: Some("custom_html".to_string()),
                    config: None,
                    visibility: None,
                    weight: Some(0),
                    status: Some(1),
                    plugin: None,
                    stage_id: Some(LIVE_STAGE_ID),
                },
            ),
        )
        .await
        .expect("tile");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = ANY($1)")
                .bind(vec![item, referencing])
                .execute(&db)
                .await;
        });
        let rows: [(&str, &'static str, Uuid); 7] = [
            (
                "url_alias",
                "SELECT tenant_id FROM url_alias WHERE id = $1",
                alias.id,
            ),
            (
                "redirect",
                "SELECT tenant_id FROM redirect WHERE id = $1",
                redirect.id,
            ),
            (
                "file_managed",
                "SELECT tenant_id FROM file_managed WHERE id = $1",
                file.id,
            ),
            (
                "item_reference",
                "SELECT tenant_id FROM item_reference WHERE source_id = $1",
                referencing,
            ),
            (
                "menu_link",
                "SELECT tenant_id FROM item WHERE kind = 7 AND id = $1",
                link.id,
            ),
            (
                "tile",
                "SELECT tenant_id FROM tile_placement WHERE id = $1",
                tile.id,
            ),
            (
                "the tile's item",
                "SELECT tenant_id FROM item WHERE id = $1",
                tile.id,
            ),
        ];
        for (table, sql, id) in rows {
            let stored = stored_tenant(app, sql, id).await;
            if stored != Some(tenant_a) {
                failures.push(format!(
                    "{table}: stored {stored:?}, expected site A {tenant_a}"
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// A page's alias on A that names B's item shows nothing of B's item, and an
/// import or a file store from outside B never rewrites a row B owns.
#[test]
fn a_site_cannot_reach_another_sites_rows_by_id() {
    use trovato_kernel::file::{FileStatus, StoreFile};
    use trovato_kernel::import::import;

    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        enable_redirects(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg4e-id-a", admin).await;
        let (_, tenant_b) = seed_site(app, "bg4e-id-b", admin).await;
        let m = Uuid::now_v7().simple().to_string()[16..].to_string();
        let mut failures = Vec::new();

        // A parent alias owned by A, pointing at B's item.
        let title_b = format!("SECRETTITLE{m}");
        let item_b = item_on(app, tenant_b, &title_b, admin, json!({}))
            .await
            .expect("B's item");
        let alias_a = format!("/parent-{m}");
        tenant_scope::scope(
            scope_of(tenant_a),
            UrlAlias::create(
                &app.db,
                CreateUrlAlias {
                    source: format!("/item/{item_b}"),
                    alias: alias_a.clone(),
                    language: Some("en".to_string()),
                    stage_id: Some(LIVE_STAGE_ID),
                },
            ),
        )
        .await
        .expect("A's alias");
        let pages = tenant_scope::scope(
            scope_of(tenant_a),
            UrlAlias::pages_at_aliases(
                &app.db,
                std::slice::from_ref(&alias_a),
                &[LIVE_STAGE_ID],
                "en",
                None,
            ),
        )
        .await
        .expect("pages");
        if pages.iter().any(|p| p.item.is_some()) {
            failures.push("A's alias to B's item returned B's item".to_string());
        }

        // An import from outside B, naming B's alias and redirect ids.
        let alias_b = tenant_scope::scope(
            scope_of(tenant_b),
            UrlAlias::create(
                &app.db,
                CreateUrlAlias {
                    source: format!("/item/{item_b}"),
                    alias: format!("/b-own-{m}"),
                    language: Some("en".to_string()),
                    stage_id: Some(LIVE_STAGE_ID),
                },
            ),
        )
        .await
        .expect("B's alias");
        let redirect_b = tenant_scope::scope(
            scope_of(tenant_b),
            Redirect::create(&app.db, &format!("/b-old-{m}"), "/b-new", 301, "en"),
        )
        .await
        .expect("B's redirect");
        let lines = [
            json!({"type": "alias", "id": alias_b.id, "source": format!("/item/{item_b}"),
                   "alias": format!("/hijacked-{m}"), "created": 1_388_534_400, "changed": 1_388_534_400}),
            json!({"type": "redirect", "id": redirect_b.id, "source": format!("/b-old-{m}"),
                   "destination": "/hijacked", "created": 1_388_534_400}),
        ];
        for line in lines {
            let _ = import(&app.state, format!("{line}\n").as_bytes(), false).await;
        }
        let alias_now: String = sqlx::query_scalar("SELECT alias FROM url_alias WHERE id = $1")
            .bind(alias_b.id)
            .fetch_one(&app.db)
            .await
            .expect("alias row");
        let destination_now: String =
            sqlx::query_scalar("SELECT destination FROM redirect WHERE id = $1")
                .bind(redirect_b.id)
                .fetch_one(&app.db)
                .await
                .expect("redirect row");
        if alias_now != format!("/b-own-{m}") || destination_now != "/b-new" {
            failures.push(format!(
                "an import rewrote B's rows: alias {alias_now}, destination {destination_now}"
            ));
        }

        // A store under A's id for B's file leaves B's bytes and row alone.
        let file_b = file_on(app, tenant_b, admin, &format!("b-{m}.txt")).await;
        let refused = tenant_scope::scope(
            scope_of(tenant_a),
            app.state.files().store(StoreFile {
                id: file_b.id,
                owner_id: admin,
                filename: &format!("a-{m}.txt"),
                mime_type: "text/plain",
                data: b"overwritten by A",
                status: FileStatus::Permanent,
                tenant_id: None,
                metadata: trovato_kernel::file::MetadataChoice::SiteDefault,
            }),
        )
        .await;
        let bytes = app
            .state
            .files()
            .storage()
            .read(&file_b.uri)
            .await
            .expect("B's bytes");
        let name_now: String =
            sqlx::query_scalar("SELECT filename FROM file_managed WHERE id = $1")
                .bind(file_b.id)
                .fetch_one(&app.db)
                .await
                .expect("file row");
        if refused.is_ok() || bytes != b"tenant isolation test" || name_now != format!("b-{m}.txt")
        {
            failures.push(format!(
                "a store on A touched B's file: refused {}, name {name_now}",
                refused.is_err()
            ));
        }

        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// What writes from outside any site (config import, the CLI) or from the
/// network host (where stages publish) do to a site's rows: they keep each
/// row on the site it is on, and a set exported before redirects named a
/// site still imports.
#[test]
fn a_write_from_outside_a_site_keeps_each_row_on_its_site() {
    use trovato_kernel::config_storage::{PluginRow, entity_types, plugin_config};
    use trovato_kernel::file::{FileStatus, StoreFile};
    use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;

    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        enable_redirects(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_b) = seed_site(app, "bg4e-out-b", admin).await;
        let m = Uuid::now_v7().simple().to_string()[16..].to_string();
        let network = Scope {
            tenant: DEFAULT_TENANT_ID,
            network_host: true,
        };
        let mut failures = Vec::new();

        // B's item referencing B's file, re-saved by config import outside a
        // site and then on the network host: the reference stays, on B.
        let file_b = file_on(app, tenant_b, admin, &format!("out-b-{m}.txt")).await;
        let item_b = item_on(
            app,
            tenant_b,
            &format!("out-item-{m}"),
            admin,
            json!({ "note": file_b.url }),
        )
        .await
        .expect("B's item");
        let storage = app.state.config_storage();
        let entity = storage
            .load(entity_types::ITEM, &item_b.to_string())
            .await
            .expect("load B's item")
            .expect("B's item exported");
        for (label, scope) in [
            ("outside a site", None),
            ("on the network host", Some(network)),
        ] {
            let saved = match scope {
                Some(scope) => tenant_scope::scope(scope, storage.save(&entity)).await,
                None => storage.save(&entity).await,
            };
            if let Err(e) = saved {
                failures.push(format!("config import of B's item {label}: {e:#}"));
                continue;
            }
            let refs: Vec<Uuid> =
                sqlx::query_scalar("SELECT tenant_id FROM item_reference WHERE source_id = $1")
                    .bind(item_b)
                    .fetch_all(&app.db)
                    .await
                    .expect("references");
            if refs != vec![tenant_b] {
                failures.push(format!(
                    "config import of B's item {label} left references on {refs:?}, expected [{tenant_b}]"
                ));
            }
        }

        // B's alias, exported and imported back outside a site: saved in
        // place, still on B.
        let alias_b = tenant_scope::scope(
            scope_of(tenant_b),
            UrlAlias::create(
                &app.db,
                CreateUrlAlias {
                    source: format!("/item/{item_b}"),
                    alias: format!("/out-alias-{m}"),
                    language: Some("en".to_string()),
                    stage_id: Some(LIVE_STAGE_ID),
                },
            ),
        )
        .await
        .expect("B's alias");
        let alias_entity = storage
            .load(entity_types::URL_ALIAS, &alias_b.id.to_string())
            .await
            .expect("load B's alias")
            .expect("B's alias exported");
        if let Err(e) = storage.save(&alias_entity).await {
            failures.push(format!("config import of B's alias: {e:#}"));
        }
        let alias_tenant = stored_tenant(
            app,
            "SELECT tenant_id FROM url_alias WHERE id = $1",
            alias_b.id,
        )
        .await;
        if alias_tenant != Some(tenant_b) {
            failures.push(format!("B's alias re-imported onto {alias_tenant:?}"));
        }

        // B's file stored again outside a site (config import): its new
        // metadata is written, and it stays on B.
        let stored = app
            .state
            .files()
            .store(StoreFile {
                id: file_b.id,
                owner_id: admin,
                filename: &format!("renamed-{m}.txt"),
                mime_type: "text/plain",
                data: b"tenant isolation test",
                status: FileStatus::Permanent,
                tenant_id: None,
                metadata: trovato_kernel::file::MetadataChoice::SiteDefault,
            })
            .await;
        let row: (String, Uuid) =
            sqlx::query_as("SELECT filename, tenant_id FROM file_managed WHERE id = $1")
                .bind(file_b.id)
                .fetch_one(&app.db)
                .await
                .expect("B's file row");
        if stored.is_err() || row != (format!("renamed-{m}.txt"), tenant_b) {
            failures.push(format!(
                "a store of B's file outside a site: ok {}, row {row:?}",
                stored.is_ok()
            ));
        }

        // A redirect row exported before redirects named a site (no
        // `tenant_id`) takes over the default site's row with its source and
        // language, as a row of a newer export does.
        let source = format!("/out-old-{m}");
        let seeded = Redirect::create(&app.db, &source, "/seeded", 301, "en")
            .await
            .expect("seeded redirect");
        let exported = Uuid::now_v7();
        let db = app.db.clone();
        let cleanup_source = source.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM redirect WHERE source = $1")
                .bind(cleanup_source)
                .execute(&db)
                .await;
        });
        let mut old_row = serde_json::Map::new();
        old_row.insert("id".into(), json!(exported));
        old_row.insert("source".into(), json!(source));
        old_row.insert("destination".into(), json!("/exported"));
        old_row.insert("status_code".into(), json!(301));
        old_row.insert("language".into(), json!("en"));
        old_row.insert("created".into(), json!(1_388_534_400));
        let saved = plugin_config::save_row(
            &app.db,
            &PluginRow {
                table: "redirect".to_string(),
                id: exported.to_string(),
                row: old_row,
            },
        )
        .await;
        let rows: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
            "SELECT id, destination, tenant_id FROM redirect WHERE source = $1 ORDER BY id",
        )
        .bind(&source)
        .fetch_all(&app.db)
        .await
        .expect("redirect rows");
        if let Err(e) = saved {
            failures.push(format!("an old export's redirect was refused: {e:#}"));
        } else if rows != vec![(exported, "/exported".to_string(), DEFAULT_TENANT_ID)] {
            failures.push(format!(
                "an old export's redirect left {rows:?} (seeded {})",
                seeded.id
            ));
        }

        // A non-admin editor on A (the write's file check runs for them,
        // not for administrators) naming B's file gets exactly what naming a
        // missing file gets: the item saves with no reference. Their own
        // upload on A is attached.
        let (_, tenant_a) = seed_site(app, "bg4e-out-a", admin).await;
        let file_b2 = file_on(app, tenant_b, admin, &format!("out-b2-{m}.txt")).await;
        let file_a = file_on(
            app,
            tenant_a,
            trovato_kernel::services::tenant_service::site_account_id(tenant_a, admin),
            &format!("out-a-{m}.txt"),
        )
        .await;
        let editor = UserContext::authenticated(
            trovato_kernel::services::tenant_service::site_account_id(tenant_a, admin),
            vec![
                "access content".to_string(),
                "publish content".to_string(),
                format!("create {ITEM_TYPE} content"),
                format!("edit own {ITEM_TYPE} content"),
            ],
        );
        let missing_url = format!("/files/2099/01/{}_missing.txt", Uuid::now_v7());
        for (what, note, want_refs) in [
            ("B's file", file_b2.url.clone(), 0_i64),
            ("a missing file", missing_url, 0),
            ("the editor's own file", file_a.url.clone(), 1),
        ] {
            let saved = tenant_scope::scope(
                scope_of(tenant_a),
                app.state.items().create(
                    CreateItem {
                        item_type: ITEM_TYPE.to_string(),
                        title: format!("editor-{m}"),
                        author_id: trovato_kernel::services::tenant_service::site_account_id(
                            tenant_a, admin,
                        ),
                        status: Some(1),
                        promote: Some(0),
                        sticky: Some(0),
                        fields: Some(json!({ "note": note })),
                        stage_id: Some(LIVE_STAGE_ID),
                        language: Some("en".to_string()),
                        log: None,
                    },
                    &editor,
                ),
            )
            .await;
            match saved {
                Ok(item) => {
                    let refs: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM item_reference WHERE source_id = $1",
                    )
                    .bind(item.id)
                    .fetch_one(&app.db)
                    .await
                    .expect("count refs");
                    if refs != want_refs {
                        failures.push(format!(
                            "an editor's item naming {what} holds {refs} reference(s), expected {want_refs}"
                        ));
                    }
                }
                Err(e) => failures.push(format!("an editor naming {what} was refused: {e:#}")),
            }
        }

        // A reference from A's published item to B's file (as one stored
        // before references named a site could be) never lists B's file to
        // someone else on B: only an item of the file's own site vouches.
        let vouching = item_on(app, tenant_a, &format!("vouch-{m}"), admin, json!({}))
            .await
            .expect("A's vouching item");
        let document: String = sqlx::query_scalar("SELECT media_type_ensure('document')")
            .fetch_one(&app.db)
            .await
            .expect("the document media type");
        let media_b2 = Uuid::now_v7();
        for sql in [
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
             item_group_id, tenant_id) \
             SELECT $1, $2, filename, '00000000-0000-0000-0000-000000000000', 1, 1, 1, jsonb_build_object('file', id), $1, \
             tenant_id FROM file_managed WHERE id = $3",
            "UPDATE file_managed SET media_id = $1 WHERE id = $3 AND $2 <> ''",
        ] {
            sqlx::query(sql)
                .bind(media_b2)
                .bind(&document)
                .bind(file_b2.id)
                .execute(&app.db)
                .await
                .expect("B's media item");
        }
        sqlx::query(
            "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
             source_live_published, tenant_id) VALUES ($1, $2, 'note', $4, TRUE, $3)",
        )
        .bind(media_b2)
        .bind(vouching)
        .bind(tenant_a)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("a cross-site reference");
        let someone = UserContext::authenticated(Uuid::now_v7(), vec!["access content".into()]);
        let listed = tenant_scope::scope(scope_of(tenant_b), async {
            let scope = trovato_kernel::file::MediaScope::VisibleTo(
                app.state
                    .items()
                    .media_viewer(&someone, &[LIVE_STAGE_ID])
                    .await,
            );
            app.state
                .files()
                .list_filtered_media(None, None, None, &scope, "newest", 1000, 0)
                .await
        })
        .await
        .expect("B's media listing");
        if listed.iter().any(|f| f.id == file_b2.id) {
            failures.push("A's item made B's file visible in B's media listing".to_string());
        }

        // Clearing A's item's aliases on A (an edit on its stage) removes A's
        // alias and leaves B's alias naming the same item path: B's row.
        let mut alias_ids = Vec::new();
        for (tenant, path) in [
            (tenant_a, format!("/a-clear-{m}")),
            (tenant_b, format!("/b-clear-{m}")),
        ] {
            let alias = tenant_scope::scope(
                scope_of(tenant),
                UrlAlias::create(
                    &app.db,
                    CreateUrlAlias {
                        source: format!("/item/{vouching}"),
                        alias: path,
                        language: Some("en".to_string()),
                        stage_id: Some(LIVE_STAGE_ID),
                    },
                ),
            )
            .await
            .expect("an alias to A's item");
            alias_ids.push(alias.id);
        }
        let item_a = tenant_scope::scope(scope_of(tenant_a), Item::find_by_id(&app.db, vouching))
            .await
            .expect("load A's item")
            .expect("A's item");
        tenant_scope::scope(
            scope_of(tenant_a),
            app.state.aliases().clear_for_item_on_its_stage(&item_a),
        )
        .await
        .expect("clear A's aliases");
        let left: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM url_alias WHERE id = ANY($1) ORDER BY tenant_id = $2",
        )
        .bind(&alias_ids)
        .bind(tenant_a)
        .fetch_all(&app.db)
        .await
        .expect("aliases left");
        if left != vec![alias_ids[1]] {
            failures.push(format!(
                "clearing A's item's aliases left {left:?}, expected only B's {}",
                alias_ids[1]
            ));
        }

        // The admin form refuses a source and language the site already
        // redirects as a form error, and stores nothing.
        let (_, admin_cookies) = admin_on(app, NETWORK_HOST).await;
        let form_page = app
            .request_with_cookies(
                Request::get("/admin/config/redirects/add")
                    .header(header::HOST, NETWORK_HOST)
                    .body(Body::empty())
                    .unwrap(),
                &admin_cookies,
            )
            .await;
        let form_html = text_of(form_page).await;
        let body = format!(
            "{}&source={}&destination=%2Fsecond&status_code=301&language=en",
            common::form_fields(&form_html, "redirect_form"),
            urlencoding::encode(&source),
        );
        let response = app
            .request_with_cookies(
                Request::post("/admin/config/redirects/add")
                    .header(header::HOST, NETWORK_HOST)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &admin_cookies,
            )
            .await;
        let status = response.status();
        let text = text_of(response).await;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM redirect WHERE source = $1")
            .bind(&source)
            .fetch_one(&app.db)
            .await
            .expect("count");
        if status != StatusCode::OK
            || !text.contains("A redirect from this path in this language already exists.")
            || count != 1
        {
            failures.push(format!(
                "a duplicate redirect source answered {status} with {count} row(s)"
            ));
        }

        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

// ---------------------------------------------------------------------------
// Part 4 (BG4f): caches, plugin storage, jobs and settings revisions per site.
// ---------------------------------------------------------------------------

/// A signed in user who is no administrator, removed when the test ends.
async fn plain_user(app: &TestApp) -> trovato_kernel::models::User {
    let id = Uuid::now_v7();
    let name = format!("bg4f_{}", &id.simple().to_string()[16..]);
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status) \
         VALUES ($1, $2, 'not a hash', $3, 1)",
    )
    .bind(id)
    .bind(&name)
    .bind(format!("{name}@tenant-isolation-test.invalid"))
    .execute(&app.db)
    .await
    .expect("create a plain user");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    trovato_kernel::models::User::find_by_id(&app.db, id)
        .await
        .expect("load the plain user")
        .expect("the plain user exists")
}

/// What a user's roles were found to grant on site A is never answered on
/// site B: the grant is withdrawn behind the cache's back (no invalidation),
/// so only a fresh load on B can see that it is gone.
#[test]
fn a_permission_cached_on_one_site_is_not_held_on_another() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_write().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4f-pa", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4f-pb", admin).await;
        let user = plain_user(app).await;
        let permission = format!("bg4f test permission {}", Uuid::now_v7().simple());
        common::grant_via_role(app, user.id, &[permission.as_str()]).await;
        tokio::time::sleep(trovato_kernel::cache::generation::SETTLE).await;

        let permissions = app.state.permissions();
        let on_a = tenant_scope::scope(scope_of(tenant_a), permissions.user_permissions(&user))
            .await
            .expect("permissions on A");
        // A direct statement: no invalidation, no generation bump.
        sqlx::query("DELETE FROM role_permissions WHERE permission = $1")
            .bind(&permission)
            .execute(&app.db)
            .await
            .expect("withdraw the grant");
        let on_b = tenant_scope::scope(scope_of(tenant_b), permissions.user_permissions(&user))
            .await
            .expect("permissions on B");
        permissions.invalidate_user(user.id);

        assert!(on_a.contains(&permission), "the grant was held on A");
        assert!(
            !on_b.contains(&permission),
            "B answered the permission A had cached"
        );
    });
}

/// Every in process cache warmed on site B answers B's entry only: the item,
/// a shared category's tag list and a gather's outbound alias, read again on
/// A, are A's own. (The navigation's menus are
/// `menu_links_and_tiles_render_per_site`'s row.)
#[test]
fn an_in_process_cache_warmed_on_one_site_never_serves_another() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_write().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4f-ca", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4f-cb", admin).await;
        let suffix = &Uuid::now_v7().simple().to_string()[20..];
        let mut leaks = Vec::new();

        // The item: loaded on B, then asked for on A.
        let item_b = item_on(
            app,
            tenant_b,
            &format!("bg4f item {suffix}"),
            admin,
            json!({}),
        )
        .await
        .expect("B's item");

        // A category each site has of one name, with a tag on B only.
        let category = format!("bg4f_shared_{suffix}");
        app.state
            .categories()
            .create_category(CreateCategory {
                id: category.clone(),
                label: category.clone(),
                description: None,
                hierarchy: Some(1),
                weight: None,
            })
            .await
            .expect("network category");
        for site in [tenant_a, tenant_b] {
            sqlx::query(
                "INSERT INTO category (id, label, hierarchy, tenant_id) VALUES ($1, $1, 1, $2)",
            )
            .bind(&category)
            .bind(site)
            .execute(&app.db)
            .await
            .expect("the site's own of the name");
        }
        {
            let db = app.db.clone();
            let category = category.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE category_id = $1")
                    .bind(&category)
                    .execute(&db)
                    .await;
                let _ = sqlx::query("DELETE FROM category WHERE id = $1")
                    .bind(&category)
                    .execute(&db)
                    .await;
            });
        }
        tenant_scope::scope(
            scope_of(tenant_b),
            app.state.categories().create_tag(CreateTag {
                category_id: category.clone(),
                label: format!("bg4f tag {suffix}"),
                description: None,
                slug: None,
                weight: None,
                parent_ids: None,
            }),
        )
        .await
        .expect("B's tag");

        // B's alias of a gather's default path.
        let query_id = format!("bg4f_gather_{suffix}");
        tenant_scope::scope(
            scope_of(tenant_b),
            UrlAlias::create(
                &app.db,
                CreateUrlAlias {
                    source: format!("/gather/{query_id}"),
                    alias: format!("/bg4f-b-{suffix}"),
                    language: None,
                    stage_id: Some(LIVE_STAGE_ID),
                },
            ),
        )
        .await
        .expect("B's gather alias");

        tokio::time::sleep(trovato_kernel::cache::generation::SETTLE).await;

        // Warm every cache on B.
        let on_b = tenant_scope::scope(scope_of(tenant_b), async {
            (
                app.state
                    .items()
                    .load(item_b)
                    .await
                    .ok()
                    .flatten()
                    .is_some(),
                app.state
                    .categories()
                    .list_tags(&category)
                    .await
                    .expect("B's tags")
                    .len(),
                app.state
                    .gather()
                    .outbound_alias_for_gather(&query_id)
                    .await,
            )
        })
        .await;
        assert!(on_b.0, "B's item loads on B");
        assert_eq!(on_b.1, 1, "B's tag is listed on B");
        assert!(on_b.2.is_some(), "B's gather alias resolves on B");

        // Read again on A: nothing of B's.
        let on_a = tenant_scope::scope(scope_of(tenant_a), async {
            (
                app.state
                    .items()
                    .load(item_b)
                    .await
                    .ok()
                    .flatten()
                    .is_some(),
                app.state
                    .categories()
                    .list_tags(&category)
                    .await
                    .expect("A's tags")
                    .len(),
                app.state
                    .gather()
                    .outbound_alias_for_gather(&query_id)
                    .await,
            )
        })
        .await;
        if on_a.0 {
            leaks.push("the item cache served B's item on A".to_string());
        }
        if on_a.1 != 0 {
            leaks.push("the tag cache served B's tag list on A".to_string());
        }
        if on_a.2.is_some() {
            leaks.push(format!(
                "the gather alias cache served B's alias on A: {:?}",
                on_a.2
            ));
        }
        app.state.items().invalidate(item_b);
        app.state.gather().clear_outbound_alias_cache();
        assert!(leaks.is_empty(), "{leaks:#?}");
    });
}

/// A plugin's cache value and its variable, set while serving site B, are
/// not what the same plugin reads while serving site A, and the network's
/// own (default tenant) cache key is today's format.
///
/// The cache keys are the ones `cache-api` builds (the SDK has no binding
/// for it yet, so no plugin can call it); the variables go through a real
/// plugin's `variables.get` and `variables.set`, its `tap_cron` dispatched
/// once on each site.
#[test]
fn a_plugin_cache_value_and_variable_set_on_one_site_are_invisible_on_another() {
    use trovato_kernel::host::{scoped_plugin_cache_key, scoped_plugin_cache_tag};
    use trovato_kernel::models::SiteConfig;
    use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
    run_test(async {
        let host = host_app();
        ensure_item_type(host).await;
        let (admin, _) = admin_on(host, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(host, "bg4f-va", admin).await;
        let (_host_b, tenant_b) = seed_site(host, "bg4f-vb", admin).await;

        // The cache.
        let key = || scoped_plugin_cache_key("bg4f", "bin", "front");
        let tag = || scoped_plugin_cache_tag("bg4f", "items");
        assert_eq!(key(), "plugin:bg4f:bin:front", "no scope: today's key");
        let on_network = Scope {
            tenant: DEFAULT_TENANT_ID,
            network_host: true,
        };
        assert_eq!(
            tenant_scope::scope(on_network, async { key() }).await,
            "plugin:bg4f:bin:front",
            "the network host: today's key"
        );
        let cache = host.state.cache();
        let (key_b, tag_b) =
            tenant_scope::scope(scope_of(tenant_b), async { (key(), tag()) }).await;
        let (key_a, tag_a) =
            tenant_scope::scope(scope_of(tenant_a), async { (key(), tag()) }).await;
        cache.set(&key_b, "b's value", 60, &[&tag_b]).await;
        let seen_on_a = cache.get(&key_a).await;
        cache.invalidate_tag(&tag_a).await;
        let b_after_a_clear = cache.get(&key_b).await;
        cache.invalidate(&key_b).await;
        cache.invalidate_tag(&tag_b).await;
        assert_eq!(seen_on_a, None, "A read B's plugin cache value");
        assert_eq!(
            b_after_a_clear.as_deref(),
            Some("b's value"),
            "A's tag clear cleared B's entry"
        );

        // The variables: B's step is set on B only. Run on A, the plugin's
        // `variables.get` finds no step (A has none, nor has the network);
        // run on B it finds B's, does it, and stores its answer on B.
        let suffix = &Uuid::now_v7().simple().to_string()[20..];
        let title_b = format!("bg4f variable b {suffix}");
        let item_b = item_on(host, tenant_b, &title_b, admin, json!({}))
            .await
            .expect("B's item");
        let app = job_app();
        // The fixture's variables and queue are one set for every copy of
        // this binary on the database (the flake gate's second lane).
        common::hold_across_processes(&app.db, JOB_TURN_KEY).await;
        let step_key = format!("plugin.{JOB_PLUGIN}.step");
        let answer_key = format!("plugin.{JOB_PLUGIN}.cron_result");
        {
            let db = app.db.clone();
            let keys = vec![step_key.clone(), answer_key.clone()];
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM site_config WHERE key = ANY($1)")
                    .bind(&keys)
                    .execute(&db)
                    .await;
            });
        }
        let nonce = Uuid::now_v7().simple().to_string();
        let step = json!({ "nonce": nonce, "op": "get", "id": item_b.to_string() });
        SiteConfig::set_for_tenant(&app.db, &step_key, json!(step.to_string()), tenant_b)
            .await
            .expect("set B's step");
        let answer_on = |tenant: Uuid| {
            let db = app.db.clone();
            let answer_key = answer_key.clone();
            async move {
                let stored: Option<serde_json::Value> = sqlx::query_scalar(
                    "SELECT value FROM site_config WHERE key = $1 AND tenant_id = $2",
                )
                .bind(&answer_key)
                .bind(tenant)
                .fetch_optional(&db)
                .await
                .expect("read an answer");
                stored.and_then(|v| {
                    v.as_str()
                        .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
                })
            }
        };
        let cron = app.state.cron();
        let ran_on_a = tenant_scope::scope(
            scope_of(tenant_a),
            cron.dispatch_background_tap("tap_cron", JOB_PLUGIN, "{}"),
        )
        .await;
        let a_answer = answer_on(tenant_a).await;
        let ran_on_b = tenant_scope::scope(
            scope_of(tenant_b),
            cron.dispatch_background_tap("tap_cron", JOB_PLUGIN, "{}"),
        )
        .await;
        let b_answer = answer_on(tenant_b).await;
        let network_answer = answer_on(DEFAULT_TENANT_ID).await;

        assert!(
            ran_on_a.is_some() && ran_on_b.is_some(),
            "tap_cron was dispatched"
        );
        assert_eq!(a_answer, None, "A read B's step: {a_answer:?}");
        let b_answer = b_answer.expect("B's step was read and answered on B");
        assert_eq!(b_answer["nonce"], json!(nonce));
        assert_eq!(b_answer["title"], json!(title_b), "B's item, read on B");
        assert_eq!(network_answer, None, "the answer was stored on the network");
    });
}

/// The queue fixture, renamed so no other suite's steps or answers share its
/// variables, loaded into an app of its own (a disabled plugin is not loaded
/// at all, and the shared `host_app` is built once for the whole file).
const JOB_FIXTURE: &str = "test_item_background";
const JOB_PLUGIN: &str = "test_item_background_bg4f";

static JOB_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The job fixture's turn across every copy of this binary on the database
/// (the flake gate's second lane): its status row, variables and queue are
/// one set for all of them.
const JOB_TURN_KEY: &str = "tenant_isolation_test:job_plugin";

fn job_app() -> &'static TestApp {
    JOB_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let source = common::project_root().join("plugins").join(JOB_FIXTURE);
                let parent =
                    std::env::temp_dir().join(format!("trovato-bg4f-{}", Uuid::now_v7().simple()));
                let target = parent.join(JOB_PLUGIN);
                std::fs::create_dir_all(&target).expect("create the fixture directory");
                std::fs::copy(
                    source.join(format!("{JOB_FIXTURE}.wasm")),
                    target.join(format!("{JOB_PLUGIN}.wasm")),
                )
                .expect("copy the fixture module (build the plugins first)");
                let manifest =
                    std::fs::read_to_string(source.join(format!("{JOB_FIXTURE}.info.toml")))
                        .expect("read the fixture manifest")
                        .replace(
                            &format!("name = \"{JOB_FIXTURE}\""),
                            &format!("name = \"{JOB_PLUGIN}\""),
                        );
                std::fs::write(target.join(format!("{JOB_PLUGIN}.info.toml")), manifest)
                    .expect("write the fixture manifest");

                trovato_test_utils::env::load_dotenv();
                let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
                common::ensure_database_migrated(&url).await;
                let pool = sqlx::PgPool::connect(&url).await.expect("connect");
                // The status row written and removed below is one for every
                // copy of this binary on the database: another copy's start
                // would remove it before this app had read it.
                let mut turn = pool.acquire().await.expect("a connection for the turn");
                // Asked for, not waited for in a statement: its holder's start
                // waits for the migration lock, which another start may hold
                // while it builds the audit log's index.
                let key = common::key_of(&mut turn, JOB_TURN_KEY).await;
                common::wait_for_key(&mut turn, key).await;
                trovato_kernel::plugin::status::install_plugin(&pool, JOB_PLUGIN, "1.0.0")
                    .await
                    .expect("enable the fixture");
                let plugins = parent.clone();
                let app = TestApp::with_config(move |config| {
                    config.plugins_dirs = vec![plugins];
                    config.database_max_connections = 8;
                })
                .await;
                // Its name is this file's alone: nothing else had a row.
                sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                    .bind(JOB_PLUGIN)
                    .execute(&pool)
                    .await
                    .expect("remove the fixture status");
                sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                    .bind(JOB_TURN_KEY)
                    .execute(&mut *turn)
                    .await
                    .expect("give the job fixture's turn back");
                drop(turn);
                pool.close().await;
                std::fs::remove_dir_all(&parent).ok();
                app
            })
        })
        .join()
        .expect("job test app init thread panicked")
    })
}

/// A job enqueued while serving site A stores A's tenant (row and payload),
/// and its worker runs on A: it reads A's item, not B's, and what it writes
/// (its answer variable) is stored on A.
#[test]
fn a_job_enqueued_on_a_site_stores_it_and_runs_on_it() {
    run_test(async {
        let host = host_app();
        ensure_item_type(host).await;
        let (admin, _) = admin_on(host, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(host, "bg4f-ja", admin).await;
        let (_host_b, tenant_b) = seed_site(host, "bg4f-jb", admin).await;
        let suffix = &Uuid::now_v7().simple().to_string()[20..];
        let title_a = format!("bg4f job a {suffix}");
        let item_a = item_on(host, tenant_a, &title_a, admin, json!({}))
            .await
            .expect("A's item");
        let item_b = item_on(
            host,
            tenant_b,
            &format!("bg4f job b {suffix}"),
            admin,
            json!({}),
        )
        .await
        .expect("B's item");

        // Enqueued from A: the one insert every job goes through binds
        // `tenant_scope::job_tenant()` as the row's site, and inside A's scope
        // that is A. (The kernel's own embed job, which used to be the example
        // here, is the semantic plugin's queue job now; the plugin's jobs on a
        // site are covered by `semantic_embed_test`.)
        let queued_on =
            tenant_scope::scope(scope_of(tenant_a), async { tenant_scope::job_tenant() }).await;
        assert_eq!(queued_on, Some(tenant_a), "a job enqueued on A stores A");

        // Run on A: a worker on A finds A's item and not B's, and stores its
        // answer on A.
        let app = job_app();
        // The fixture's variables and queue are one set for every copy of
        // this binary on the database (the flake gate's second lane).
        common::hold_across_processes(&app.db, JOB_TURN_KEY).await;
        let queue = format!("bg4f_{suffix}");
        {
            let db = app.db.clone();
            let queue = queue.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM plugin_queue WHERE queue_name = $1")
                    .bind(&queue)
                    .execute(&db)
                    .await;
                let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                    .bind(format!("plugin.{JOB_PLUGIN}.queue_result"))
                    .execute(&db)
                    .await;
            });
        }
        let answer_key = format!("plugin.{JOB_PLUGIN}.queue_result");
        let mut answers = Vec::new();
        for item in [item_a, item_b] {
            let nonce = Uuid::now_v7().simple().to_string();
            let step = json!({ "nonce": nonce, "op": "get", "id": item.to_string() });
            sqlx::query(
                "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at, tenant_id) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(JOB_PLUGIN)
            .bind(&queue)
            .bind(&step)
            .bind(chrono::Utc::now().timestamp())
            .bind(tenant_a)
            .execute(&app.db)
            .await
            .expect("queue the step on A");
            let mut answer = None;
            for _ in 0..240 {
                app.state
                    .cron()
                    .drain_plugin_queues()
                    .await
                    .expect("drain the plugin queue");
                let stored: Option<serde_json::Value> = sqlx::query_scalar(
                    "SELECT value FROM site_config WHERE key = $1 AND tenant_id = $2",
                )
                .bind(&answer_key)
                .bind(tenant_a)
                .fetch_optional(&app.db)
                .await
                .expect("read A's answer");
                let parsed: Option<serde_json::Value> =
                    stored.and_then(|v| v.as_str().and_then(|t| serde_json::from_str(t).ok()));
                if let Some(found) = parsed.filter(|a| a["nonce"] == json!(nonce)) {
                    answer = Some(found);
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            answers.push(
                answer.unwrap_or_else(|| {
                    panic!("the worker never stored its answer for {item} on A")
                }),
            );
        }
        let on_network: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1 AND tenant_id = $2")
                .bind(&answer_key)
                .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                .fetch_optional(&app.db)
                .await
                .expect("read the network's answer");

        assert_eq!(answers[0]["title"], json!(title_a), "A's item, read on A");
        assert_eq!(
            answers[1]["title"],
            json!(""),
            "B's item, read on A: {}",
            answers[1]
        );
        assert_eq!(on_network, None, "the worker wrote on the network");
    });
}

/// A settings revision of site B is not listed while serving site A: not as
/// another stage's touch of the entity A's stage holds, which A's own other
/// stage is.
#[test]
fn a_settings_revision_of_one_site_is_not_listed_on_another() {
    run_test(async {
        let app = host_app();
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4f-ra", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4f-rb", admin).await;
        let stage_of =
            |tenant| tenant_scope::scope(scope_of(tenant), common::create_test_stage(app, "bg4f"));
        let (stage_a, second_a, stage_b) = (
            stage_of(tenant_a).await,
            stage_of(tenant_a).await,
            stage_of(tenant_b).await,
        );
        {
            let db = app.db.clone();
            defer_cleanup(move || async move {
                for stage in [stage_a, second_a, stage_b] {
                    let _ = sqlx::query("DELETE FROM config_stage_association WHERE stage_id = $1")
                        .bind(stage)
                        .execute(&db)
                        .await;
                    let _ = sqlx::query(
                        "DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'",
                    )
                    .bind(stage)
                    .execute(&db)
                    .await;
                }
            });
        }
        let entity = format!("bg4f_type_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let now = chrono::Utc::now().timestamp();
        for (tenant, stage) in [
            (tenant_a, stage_a),
            (tenant_a, second_a),
            (tenant_b, stage_b),
        ] {
            let revision = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO config_revision (id, entity_type, entity_id, data, created, tenant_id) \
                 VALUES ($1, 'item_type', $2, '{}', $3, $4)",
            )
            .bind(revision)
            .bind(&entity)
            .bind(now)
            .bind(tenant)
            .execute(&app.db)
            .await
            .expect("a settings revision");
            sqlx::query(
                "INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id) \
                 VALUES ($1, 'item_type', $2, $3)",
            )
            .bind(stage)
            .bind(&entity)
            .bind(revision)
            .execute(&app.db)
            .await
            .expect("stage the revision");
        }

        let on_a = tenant_scope::scope(scope_of(tenant_a), app.stage().detect_conflicts(stage_a))
            .await
            .expect("conflicts on A");
        let touched: Vec<_> = on_a
            .iter()
            .filter(|c| c.entity_id == entity)
            .map(|c| &c.conflict_type)
            .collect();
        assert_eq!(
            touched,
            [&ConflictType::CrossStage {
                other_stages: vec![second_a]
            }],
            "A's other stage is listed (the positive control), and B's is not"
        );
    });
}

/// A site's own host lists, requeues and deletes only that site's
/// dead-lettered jobs: B's dead job is not listed on A's host and survives
/// both actions from there, while B's own host lists it.
#[test]
fn a_site_host_sees_and_acts_on_its_own_dead_jobs_only() {
    run_test(async {
        let app = host_app();
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, _tenant_a) = seed_site(app, "bg4f-da", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4f-db", admin).await;
        let queue = format!("bg4f_dead_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let job: i64 = sqlx::query_scalar(
            "INSERT INTO plugin_queue \
                 (plugin_name, queue_name, payload, created_at, status, dead_at, dead_reason, tenant_id) \
             VALUES ('bg4f_probe', $1, '{}', 0, 'dead', 4102444800, 'bg4f', $2) RETURNING id",
        )
        .bind(&queue)
        .bind(tenant_b)
        .fetch_one(&app.db)
        .await
        .expect("B's dead job");
        {
            let db = app.db.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM plugin_queue WHERE id = $1")
                    .bind(job)
                    .execute(&db)
                    .await;
            });
        }
        let listed = |body: &str| {
            serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|page| page["data"].as_array().cloned())
                .unwrap_or_default()
                .iter()
                .any(|row| row["id"] == json!(job))
        };
        let path = "/api/v1/queue/dlq?per_page=500";

        let (_, cookies_a) = admin_on(app, &host_a).await;
        let (status, on_a) = send(app, &host_a, &cookies_a, Method::GET, path, None).await;
        assert_eq!(status, StatusCode::OK, "{on_a}");
        let requeue = send(
            app,
            &host_a,
            &cookies_a,
            Method::POST,
            &format!("/api/v1/queue/dlq/{job}/requeue"),
            None,
        )
        .await
        .0;
        let delete = send(
            app,
            &host_a,
            &cookies_a,
            Method::POST,
            &format!("/api/v1/queue/dlq/{job}/delete"),
            None,
        )
        .await
        .0;
        let still: Option<String> =
            sqlx::query_scalar("SELECT status FROM plugin_queue WHERE id = $1")
                .bind(job)
                .fetch_optional(&app.db)
                .await
                .expect("read B's job");
        let (_, cookies_b) = admin_on(app, &host_b).await;
        let (_, on_b) = send(app, &host_b, &cookies_b, Method::GET, path, None).await;

        assert!(!listed(&on_a), "A's host listed B's dead job");
        assert_eq!(requeue, StatusCode::NOT_FOUND, "A's host requeued B's job");
        assert_eq!(delete, StatusCode::NOT_FOUND, "A's host deleted B's job");
        assert_eq!(
            still.as_deref(),
            Some("dead"),
            "B's dead job was changed from A"
        );
        assert!(listed(&on_b), "B's own host lists its dead job: {on_b}");
    });
}

/// Count statements with the query listener, as in production. The
/// binary's one global subscriber: a scoped one can miss the first
/// statement of a callsite whose interest was cached before it existed.
fn count_statements() {
    use tracing_subscriber::layer::SubscriberExt;
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
        )
        .expect("the only subscriber in this binary");
    });
}

/// A site reading a setting it has not set itself (a plugin variable the
/// network set, say) costs the one statement a single site's read costs.
#[test]
fn a_site_reads_an_inherited_setting_in_one_statement() {
    use std::sync::Arc;
    use trovato_kernel::models::SiteConfig;
    use trovato_kernel::telemetry::RequestProfile;
    use trovato_kernel::telemetry::profile;
    count_statements();
    run_test(async {
        let app = host_app();
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4f-sa", admin).await;
        let key = format!(
            "plugin.bg4f_{}.inherited",
            &Uuid::now_v7().simple().to_string()[20..]
        );
        {
            let db = app.db.clone();
            let key = key.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                    .bind(&key)
                    .execute(&db)
                    .await;
            });
        }
        SiteConfig::set(&app.db, &key, json!("the network's"))
            .await
            .expect("network value");

        let read = |key: String| async move {
            let profile = Arc::new(RequestProfile::new(None, false));
            let value = profile::scope(
                profile.clone(),
                SiteConfig::get_for_tenant(&app.db, &key, tenant_a),
            )
            .await
            .expect("read on A");
            (value, profile.snapshot().queries)
        };
        let (inherited, inherited_queries) = read(key.clone()).await;
        let (absent, absent_queries) = read(format!("{key}.absent")).await;
        SiteConfig::set_for_tenant(&app.db, &key, json!("A's own"), tenant_a)
            .await
            .expect("A's value");
        let (own, own_queries) = read(key.clone()).await;

        assert_eq!(inherited, Some(json!("the network's")));
        assert_eq!(absent, None);
        assert_eq!(own, Some(json!("A's own")), "A's own value comes first");
        assert_eq!(
            (inherited_queries, absent_queries, own_queries),
            (1, 1, 1),
            "statements per read: inherited, absent, own"
        );
    });
}

/// Run queued import jobs, as a server does, until `id` has finished.
async fn finish_import_job(app: &TestApp, id: Uuid) -> trovato_kernel::import::job::Job {
    use trovato_kernel::import::job;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let current = job::load(&app.db, id).await.unwrap().expect("the job");
        if current.finished {
            return current;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "import job {id} never finished: {current:?}"
        );
        if job::run_next(&app.state, "tenant-isolation-test")
            .await
            .unwrap()
            .is_none()
        {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
}

/// An import job for site A (B458) runs in A's scope: it writes A's rows,
/// and a record naming B's item, comment, alias, a file path or tile machine
/// name B holds, or an account fails, with nothing written, B's rows as they
/// were and no id of B's the record did not name in the message.
#[test]
fn an_import_job_for_one_site_cannot_reach_another_sites_rows() {
    use trovato_kernel::import::job::{self, JobState};

    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "b458-job-a", admin).await;
        let (_, tenant_b) = seed_site(app, "b458-job-b", admin).await;
        let m = Uuid::now_v7().simple().to_string()[16..].to_string();
        let title_b = format!("B458 B's own {m}");
        let item_b = item_on(app, tenant_b, &title_b, admin, json!({}))
            .await
            .expect("B's item");
        let alias_b = tenant_scope::scope(
            scope_of(tenant_b),
            UrlAlias::create(
                &app.db,
                CreateUrlAlias {
                    source: format!("/item/{item_b}"),
                    alias: format!("/b458-b-own-{m}"),
                    language: Some("en".to_string()),
                    stage_id: Some(LIVE_STAGE_ID),
                },
            ),
        )
        .await
        .expect("B's alias");
        // A file and a tile of B's, whose path and machine name a record for
        // A then claims.
        let file_b = file_on(app, tenant_b, admin, "b458-b-file.txt").await;
        let (tile_b, tile_name_b) = (Uuid::now_v7(), format!("b458_b_tile_{m}"));
        tenant_scope::scope(
            scope_of(tenant_b),
            trovato_kernel::import::import(
                &app.state,
                format!(
                    "{}\n",
                    json!({"type": "tile", "id": tile_b, "machine_name": tile_name_b,
                           "label": "B458 B's tile", "region": "sidebar_first",
                           "config": {"body": "<p>B</p>", "format": "filtered_html"},
                           "created": 1_388_534_400, "changed": 1_388_534_400})
                )
                .as_bytes(),
                false,
            ),
        )
        .await
        .expect("B's tile");
        let mut failures = Vec::new();

        let run = |lines: Vec<serde_json::Value>| async move {
            let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
            let storage = app.state.files().storage().clone();
            let id = job::enqueue(
                &app.db,
                storage.as_ref(),
                tenant_a,
                "tenant-isolation.ndjson",
                text.as_bytes(),
                false,
            )
            .await
            .expect("queue");
            let db = app.db.clone();
            defer_cleanup(move || async move {
                let _ = storage.delete(&job::upload_uri(id)).await;
                let _ = sqlx::query("DELETE FROM import_job WHERE id = $1")
                    .bind(id)
                    .execute(&db)
                    .await;
            });
            finish_import_job(app, id).await
        };
        let item = |id: Uuid, title: &str| {
            json!({"type": "item", "id": id, "item_type": ITEM_TYPE, "title": title,
                   "author_id": trovato_kernel::services::tenant_service::site_account_id(tenant_a, admin), "created": 1_388_534_400, "changed": FUTURE + 1})
        };

        // A's own new item: stored on A, revision included.
        let item_a = Uuid::now_v7();
        let done = run(vec![item(item_a, &format!("B458 A's own {m}"))]).await;
        if done.state != JobState::Succeeded {
            failures.push(format!("A's own item: {done:?}"));
        }
        for sql in [
            "SELECT tenant_id FROM item WHERE id = $1",
            "SELECT tenant_id FROM item_revision WHERE item_id = $1 LIMIT 1",
        ] {
            let stored = stored_tenant(app, sql, item_a).await;
            if stored != Some(tenant_a) {
                failures.push(format!("{sql}: {stored:?}, expected A {tenant_a}"));
            }
        }

        // Records naming B's rows, or an account: each refused, nothing
        // written, and no id of B's that the record did not name given away.
        let refused = [
            (
                "B's item changed",
                vec![item(item_b, &format!("hijacked {m}"))],
                "another site",
                None,
            ),
            (
                "a comment on B's item",
                vec![
                    json!({"type": "comment", "id": Uuid::now_v7(), "item_id": item_b,
                            "author_id": trovato_kernel::services::tenant_service::site_account_id(tenant_a, admin), "subject": "x", "body": "<p>x</p>",
                            "created": 1_388_534_400, "changed": 1_388_534_400}),
                ],
                "another site",
                None,
            ),
            (
                "B's item deleted",
                vec![json!({"type": "delete", "kind": "item", "id": item_b})],
                "another site",
                None,
            ),
            (
                "B's alias deleted",
                vec![json!({"type": "delete", "kind": "alias", "id": alias_b.id})],
                "another site",
                None,
            ),
            (
                "B's file's path",
                vec![json!({"type": "file", "id": Uuid::now_v7(),
                            "owner_id": trovato_kernel::services::tenant_service::site_account_id(tenant_a, admin),
                            "path": file_b.uri.trim_start_matches("local://"),
                            "filename": "b458.txt", "mime_type": "text/plain",
                            "created": 1_388_534_400})],
                "another site",
                Some(file_b.id),
            ),
            (
                "B's tile's machine name",
                vec![
                    json!({"type": "tile", "id": Uuid::now_v7(), "machine_name": tile_name_b,
                            "label": "B458 A's tile", "region": "sidebar_first",
                            "config": {"body": "<p>A</p>", "format": "filtered_html"},
                            "created": 1_388_534_400, "changed": 1_388_534_400}),
                ],
                "another site",
                Some(tile_b),
            ),
            (
                // Accounts belong to one site: a job for A names none of B's.
                "an account of B's",
                vec![json!({"type": "user",
                            "id": trovato_kernel::services::tenant_service::site_account_id(tenant_b, admin),
                            "name": format!("b458_{m}"),
                            "mail": format!("b458_{m}@example.com"), "created": 1_388_534_400})],
                "belongs to the site",
                None,
            ),
        ];
        for (what, lines, says, hidden) in refused {
            let created = Uuid::now_v7();
            let mut lines = lines;
            lines.insert(0, item(created, &format!("B458 rolled back {m}")));
            let done = run(lines).await;
            let error = done.error.clone().unwrap_or_default();
            if done.state != JobState::Failed || !error.contains(says) {
                failures.push(format!(
                    "{what}: expected a refusal naming '{says}', got {done:?}"
                ));
            }
            if let Some(hidden) = hidden
                && error.contains(&hidden.to_string())
            {
                failures.push(format!(
                    "{what}: the refusal names B's row {hidden}: {error}"
                ));
            }
            if stored_tenant(app, "SELECT tenant_id FROM item WHERE id = $1", created)
                .await
                .is_some()
            {
                failures.push(format!("{what}: the job's earlier line was written"));
            }
        }
        let title_now: Option<String> = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(item_b)
            .fetch_optional(&app.db)
            .await
            .expect("B's item");
        if title_now.as_deref() != Some(title_b.as_str()) {
            failures.push(format!("B's item is now {title_now:?}"));
        }
        if stored_tenant(
            app,
            "SELECT tenant_id FROM url_alias WHERE id = $1",
            alias_b.id,
        )
        .await
            != Some(tenant_b)
        {
            failures.push("B's alias is gone".to_string());
        }
        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

// ---------------------------------------------------------------------------
// Part 5 (BG4g): each site's own address in its feeds, sitemap and links, and
// the routes a site adds while the server runs.

/// The base URL every absolute link on the site at `host` must name: the
/// host under the network `SITE_URL`'s scheme and explicit port, worked out
/// here rather than with the kernel's own helper.
fn address_of(app: &TestApp, host: &str) -> String {
    let site = url::Url::parse(&app.state.runtime().site_url).expect("SITE_URL parses");
    match site.port() {
        Some(port) => format!("{}://{host}:{port}", site.scheme()),
        None => format!("{}://{host}", site.scheme()),
    }
}

/// The network's own base URL, `SITE_URL`, which no site page may name.
fn network_address(app: &TestApp) -> String {
    app.state
        .runtime()
        .site_url
        .trim_end_matches('/')
        .to_string()
}

fn short_suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A gather over the fixture type, newest first, with a feed at `feed` and,
/// when given, a route at `route`.
fn listing_gather(
    query_id: &str,
    route: Option<&str>,
    feed: &str,
) -> trovato_kernel::gather::GatherQuery {
    let routes = route
        .map(|path| json!([{ "path": path, "params": [] }]))
        .unwrap_or_else(|| json!([]));
    serde_json::from_value(json!({
        "query_id": query_id,
        "label": "BG4g listing",
        "description": null,
        "definition": {
            "base_table": "item",
            "item_type": ITEM_TYPE,
            "sorts": [{ "field": "created", "direction": "desc" }],
        },
        "display": {
            "items_per_page": 50,
            "routes": routes,
            "feed": { "path": feed, "title": "BG4g feed", "items": 50 },
        },
        "plugin": "core",
    }))
    .expect("gather definition")
}

/// Remove the gather `query_id` when the test ends, wherever it was saved.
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

#[test]
fn a_sites_feeds_sitemap_and_links_name_its_own_address() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4g-a", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4g-b", admin).await;
        let suffix = short_suffix();
        let item_a = item_on(
            app,
            tenant_a,
            &format!("bg4g{suffix} on A"),
            admin,
            json!({}),
        )
        .await
        .expect("A's item");
        let item_b = item_on(
            app,
            tenant_b,
            &format!("bg4g{suffix} on B"),
            admin,
            json!({}),
        )
        .await
        .expect("B's item");
        let (_, cookies_a) = admin_on(app, &host_a).await;
        let (_, cookies_b) = admin_on(app, &host_b).await;

        // A catalogue gather with a feed, added while the app runs: every site
        // serves it, each listing its own items under its own address.
        let query_id = format!("bg4g_shared_{suffix}");
        let rss = format!("/rss/bg4g-shared-{suffix}.xml");
        let atom = trovato_kernel::routes::feed::atom_path(&rss).expect("an Atom path");
        app.state
            .gather()
            .ship_query(listing_gather(&query_id, None, &rss))
            .await
            .expect("ship the gather");
        delete_gather_later(app, &query_id);

        let network = network_address(app);
        let (base_a, base_b) = (address_of(app, &host_a), address_of(app, &host_b));
        let mut failures = Vec::new();
        for (host, cookies, base, own, other, other_base) in [
            (&host_a, &cookies_a, &base_a, item_a, item_b, &base_b),
            (&host_b, &cookies_b, &base_b, item_b, item_a, &base_a),
        ] {
            let mut pages = Vec::new();
            for (what, path) in [
                ("RSS feed", rss.clone()),
                ("Atom feed", atom.clone()),
                ("sitemap", "/sitemap.xml".to_string()),
            ] {
                let (status, body) = send(app, host, cookies, Method::GET, &path, None).await;
                // The sitemap is an index: read its item chunks too.
                let mut body = body;
                if what == "sitemap" && status == StatusCode::OK {
                    for chunk in common::sitemap_chunk_paths(&body.clone()) {
                        let (chunk_status, chunk_body) =
                            send(app, host, cookies, Method::GET, &chunk, None).await;
                        if chunk_status != StatusCode::OK {
                            failures.push(format!("{chunk} on {host}: {chunk_status}"));
                        }
                        body.push_str(&chunk_body);
                    }
                }
                if status != StatusCode::OK {
                    failures.push(format!("{what} on {host}: {status}"));
                }
                if !body.contains(&format!("{base}/item/{own}")) {
                    failures.push(format!("{what} on {host} does not link its item at {base}"));
                }
                pages.push((what, body));
            }
            let (_, robots) = send(app, host, cookies, Method::GET, "/robots.txt", None).await;
            if !robots.contains(&format!("Sitemap: {base}/sitemap.xml")) {
                failures.push(format!(
                    "robots.txt on {host} does not name {base}/sitemap.xml"
                ));
            }
            pages.push(("robots.txt", robots));
            let (status, page) = send(
                app,
                host,
                cookies,
                Method::GET,
                &format!("/item/{own}"),
                None,
            )
            .await;
            if status != StatusCode::OK
                || !page.contains(&format!(
                    "<link rel=\"canonical\" href=\"{base}/item/{own}\">"
                ))
            {
                failures.push(format!(
                    "the item page on {host} ({status}) has no canonical link at {base}"
                ));
            }
            pages.push(("item page", page));
            for (what, body) in &pages {
                if body.contains(&other.to_string()) {
                    failures.push(format!("{what} on {host} lists the other site's item"));
                }
                if body.contains(other_base.as_str()) {
                    failures.push(format!("{what} on {host} names the other site's address"));
                }
                if body.contains(&format!("{network}/")) {
                    failures.push(format!("{what} on {host} names the network's SITE_URL"));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

#[test]
fn a_site_without_a_primary_domain_names_its_first_domain() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (first, tenant) = seed_site(app, "bg4g-c", admin).await;
        // Sorts before the first domain by name, and was added after it: only
        // "oldest first" picks the first one.
        let second = format!("a-second-{}.{BASE_DOMAIN}", short_suffix());
        sqlx::query(
            "INSERT INTO tenant_domain (tenant_id, hostname, is_primary, created) \
             SELECT $1, $2, false, created + 10 FROM tenant_domain WHERE hostname = $3",
        )
        .bind(tenant)
        .bind(&second)
        .bind(&first)
        .execute(&app.db)
        .await
        .expect("add a second domain");

        let robots_on = |host: String| async move {
            app.state
                .tenant_domains()
                .reload_from_db(&app.db)
                .await
                .expect("reload the domains");
            let response = app
                .request(
                    Request::get("/robots.txt")
                        .header(header::HOST, &host)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            text_of(response).await
        };

        let mut failures = Vec::new();
        sqlx::query("UPDATE tenant_domain SET is_primary = false WHERE tenant_id = $1")
            .bind(tenant)
            .execute(&app.db)
            .await
            .expect("no primary domain");
        let robots = robots_on(second.clone()).await;
        if !robots.contains(&format!("Sitemap: {}/sitemap.xml", address_of(app, &first))) {
            failures.push(format!("with no primary domain, robots.txt says: {robots}"));
        }

        sqlx::query("UPDATE tenant_domain SET is_primary = true WHERE hostname = $1")
            .bind(&second)
            .execute(&app.db)
            .await
            .expect("make the second domain primary");
        let robots = robots_on(first.clone()).await;
        if !robots.contains(&format!(
            "Sitemap: {}/sitemap.xml",
            address_of(app, &second)
        )) {
            failures.push(format!(
                "with the second domain primary, robots.txt says: {robots}"
            ));
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

static SITE_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// A `host` mode app that serves the gathers' own routes, as `main.rs` does
/// (the shared fixture leaves them out unless it builds a whole site).
fn site_app() -> &'static TestApp {
    SITE_APP.get_or_init(|| {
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
        .expect("host-mode site app init thread panicked")
    })
}

#[test]
fn a_gather_route_and_feed_added_on_a_site_serve_there_at_once_and_nowhere_else() {
    run_test(async {
        let app = site_app();
        ensure_item_type(app).await;
        let (admin, network_cookies) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4g-ra", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4g-rb", admin).await;
        let suffix = short_suffix();
        let mark_a = format!("bg4gown{suffix}a");
        let mark_b = format!("bg4gown{suffix}b");
        item_on(app, tenant_a, &mark_a, admin, json!({}))
            .await
            .expect("A's item");
        item_on(app, tenant_b, &mark_b, admin, json!({}))
            .await
            .expect("B's item");
        let (_, cookies_a) = admin_on(app, &host_a).await;
        let (_, cookies_b) = admin_on(app, &host_b).await;

        let route = format!("/bg4g-route-{suffix}");
        let rss = format!("/rss/bg4g-own-{suffix}.xml");
        let atom = trovato_kernel::routes::feed::atom_path(&rss).expect("an Atom path");
        let mut failures = Vec::new();
        let (before, _) = send(app, &host_a, &cookies_a, Method::GET, &route, None).await;
        if before != StatusCode::NOT_FOUND {
            failures.push(format!("{route} on A before the gather: {before}"));
        }

        // Saved on A's host while the app runs: A's own gather.
        let query_a = format!("bg4g_own_{suffix}_a");
        delete_gather_later(app, &query_a);
        tenant_scope::scope(
            scope_of(tenant_a),
            app.state
                .gather()
                .register_query(listing_gather(&query_a, Some(&route), &rss)),
        )
        .await
        .expect("register A's gather");
        let owner: Option<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM site_gather_query WHERE query_id = $1")
                .bind(&query_a)
                .fetch_one(&app.db)
                .await
                .expect("A's gather row");
        if owner != Some(tenant_a) {
            failures.push(format!("A's gather is stored for {owner:?}"));
        }

        // At once, with no wait and no restart.
        let base_a = address_of(app, &host_a);
        for path in [&route, &rss, &atom] {
            let (status, body) = send(app, &host_a, &cookies_a, Method::GET, path, None).await;
            if status != StatusCode::OK || !body.contains(&mark_a) || body.contains(&mark_b) {
                failures.push(format!(
                    "{path} on A: {status}, lists A's item: {}, lists B's: {}",
                    body.contains(&mark_a),
                    body.contains(&mark_b)
                ));
            }
            if path != &route && !body.contains(&format!("{base_a}{path}")) {
                failures.push(format!("{path} on A does not name its address {base_a}"));
            }
        }
        for (host, cookies) in [
            (&host_b, &cookies_b),
            (&NETWORK_HOST.to_string(), &network_cookies),
        ] {
            for path in [&route, &rss, &atom, &format!("/gather/{query_a}")] {
                let (status, body) = send(app, host, cookies, Method::GET, path, None).await;
                if status != StatusCode::NOT_FOUND || body.contains(&mark_a) {
                    failures.push(format!("A's {path} on {host}: {status}, expected 404"));
                }
            }
        }

        // B's own feed never appears on A, and what A saves and deletes under
        // the id of B's gather is A's own.
        let query_b = format!("bg4g_own_{suffix}_b");
        let rss_b = format!("/rss/bg4g-own-{suffix}-b.xml");
        delete_gather_later(app, &query_b);
        tenant_scope::scope(
            scope_of(tenant_b),
            app.state
                .gather()
                .register_query(listing_gather(&query_b, None, &rss_b)),
        )
        .await
        .expect("register B's gather");
        let (status, body) = send(app, &host_b, &cookies_b, Method::GET, &rss_b, None).await;
        if status != StatusCode::OK || !body.contains(&mark_b) {
            failures.push(format!("B's feed on B: {status}"));
        }
        let (status, body) = send(app, &host_a, &cookies_a, Method::GET, &rss_b, None).await;
        if status != StatusCode::NOT_FOUND || body.contains(&mark_b) {
            failures.push(format!("B's feed on A: {status}, expected 404"));
        }
        let stolen = format!("/bg4g-stolen-{suffix}");
        tenant_scope::scope(
            scope_of(tenant_a),
            app.state
                .gather()
                .register_query(listing_gather(&query_b, Some(&stolen), &rss_b)),
        )
        .await
        .expect("A's own gather of the id B's has");
        for (host, cookies, serves) in [
            (&host_a, &cookies_a, StatusCode::OK),
            (&host_b, &cookies_b, StatusCode::NOT_FOUND),
        ] {
            let (status, body) = send(app, host, cookies, Method::GET, &stolen, None).await;
            if status != serves || body.contains(&mark_b) {
                failures.push(format!("{stolen} on {host}: {status}, expected {serves}"));
            }
        }
        for existed in [true, false] {
            let deleted = tenant_scope::scope(
                scope_of(tenant_a),
                app.state.gather().delete_query(&query_b),
            )
            .await;
            if !matches!(deleted, Ok(d) if d == existed) {
                failures.push(format!("A deleting its own gather answered {deleted:?}"));
            }
        }
        let display: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT display FROM site_gather_query WHERE query_id = $1 AND tenant_id = $2",
        )
        .bind(&query_b)
        .bind(tenant_b)
        .fetch_optional(&app.db)
        .await
        .expect("B's gather row");
        if display.is_none_or(|d| d.to_string().contains("bg4g-stolen")) {
            failures.push("B's gather was changed or removed from A".to_string());
        }
        let (status, _) = send(app, &host_b, &cookies_b, Method::GET, &rss_b, None).await;
        if status != StatusCode::OK {
            failures.push(format!("B's feed on B after A's attempts: {status}"));
        }
        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// A gather row written straight to `gather_query` after boot (what a CLI
/// `config import` or a direct insert does, BL-121) is routed by the next
/// reload, the periodic one every server runs, with no restart.
#[test]
fn a_gather_row_inserted_after_boot_is_routed_by_the_next_reload() {
    run_test(async {
        let app = site_app();
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4g-ins", admin).await;
        let suffix = short_suffix();
        let mark = format!("bg4gins{suffix}");
        item_on(app, tenant_a, &mark, admin, json!({}))
            .await
            .expect("A's item");
        let (_, cookies_a) = admin_on(app, &host_a).await;

        let query_id = format!("bg4g_inserted_{suffix}");
        let route = format!("/bg4g-inserted-{suffix}");
        let rss = format!("/rss/bg4g-inserted-{suffix}.xml");
        let query = listing_gather(&query_id, Some(&route), &rss);
        delete_gather_later(app, &query_id);
        sqlx::query(
            "INSERT INTO gather_query (query_id, label, description, definition, display, plugin, \
             created, changed) VALUES ($1, $2, NULL, $3, $4, 'core', 0, 0)",
        )
        .bind(&query_id)
        .bind(&query.label)
        .bind(serde_json::to_value(&query.definition).unwrap())
        .bind(serde_json::to_value(&query.display).unwrap())
        .execute(&app.db)
        .await
        .expect("insert the gather row");
        app.state
            .gather()
            .reload_from_db()
            .await
            .expect("the periodic reload");

        let mut failures = Vec::new();
        for path in [&route, &rss] {
            let (status, body) = send(app, &host_a, &cookies_a, Method::GET, path, None).await;
            if status != StatusCode::OK || !body.contains(&mark) {
                failures.push(format!("{path} after the reload: {status}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// A site's own gather whose routes collide (its route is the path of the
/// site's own feed) is left out of that site's router alone: the site's
/// other routes keep serving, another site's new route serves at once, and
/// the routes still build as they would at a restart.
#[test]
fn a_colliding_site_gather_never_stops_any_other_route() {
    run_test(async {
        let _turn = cache_turn_read().await;
        let app = site_app();
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4g-ca", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4g-cb", admin).await;
        let suffix = short_suffix();
        let mark_a = format!("bg4gcol{suffix}a");
        let mark_b = format!("bg4gcol{suffix}b");
        item_on(app, tenant_a, &mark_a, admin, json!({}))
            .await
            .expect("A's item");
        item_on(app, tenant_b, &mark_b, admin, json!({}))
            .await
            .expect("B's item");
        let (_, cookies_a) = admin_on(app, &host_a).await;
        let (_, cookies_b) = admin_on(app, &host_b).await;

        let route_a = format!("/bg4g-col-{suffix}");
        let rss_a = format!("/rss/bg4g-col-{suffix}.xml");
        let first = format!("bg4g_col_{suffix}_1");
        let second = format!("bg4g_col_{suffix}_2");
        delete_gather_later(app, &first);
        delete_gather_later(app, &second);
        for query in [
            listing_gather(&first, Some(&route_a), &rss_a),
            // Its route is the first gather's feed path.
            listing_gather(
                &second,
                Some(&rss_a),
                &format!("/rss/bg4g-col-{suffix}-2.xml"),
            ),
        ] {
            tenant_scope::scope(scope_of(tenant_a), app.state.gather().register_query(query))
                .await
                .expect("register A's gather");
        }

        let route_b = format!("/bg4g-col-{suffix}-b");
        let third = format!("bg4g_col_{suffix}_b");
        delete_gather_later(app, &third);
        tenant_scope::scope(
            scope_of(tenant_b),
            app.state.gather().register_query(listing_gather(
                &third,
                Some(&route_b),
                &format!("/rss/bg4g-col-{suffix}-b.xml"),
            )),
        )
        .await
        .expect("register B's gather");

        let mut failures = Vec::new();
        for (host, cookies, path, mark) in [
            (&host_a, &cookies_a, &route_a, &mark_a),
            (&host_a, &cookies_a, &rss_a, &mark_a),
            (&host_b, &cookies_b, &route_b, &mark_b),
        ] {
            let (status, body) = send(app, host, cookies, Method::GET, path, None).await;
            if status != StatusCode::OK || !body.contains(mark.as_str()) {
                failures.push(format!("{path} on {host}: {status}"));
            }
        }
        if let Err(e) =
            trovato_kernel::routes::live::LiveRoutes::install(&app.state, axum::Router::new(), true)
        {
            failures.push(format!("the routes no longer build, as at a restart: {e}"));
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// A page advertises (`<link rel="alternate">`) the feeds its own host
/// serves, from the moment they are added: a site's own feed on that site
/// only, never on another, and the set built at a restart is the same. A
/// live feed's requests are counted under its route template, not as
/// unmatched.
#[test]
fn a_sites_own_feed_is_advertised_on_that_site_only() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4g-fa", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4g-fb", admin).await;
        let suffix = short_suffix();
        let item_a = item_on(
            app,
            tenant_a,
            &format!("bg4gfeed{suffix}a"),
            admin,
            json!({}),
        )
        .await
        .expect("A's item");
        let item_b = item_on(
            app,
            tenant_b,
            &format!("bg4gfeed{suffix}b"),
            admin,
            json!({}),
        )
        .await
        .expect("B's item");
        let (_, cookies_a) = admin_on(app, &host_a).await;
        let (_, cookies_b) = admin_on(app, &host_b).await;

        let rss_a = format!("/rss/bg4g-adv-{suffix}-a.xml");
        let rss_b = format!("/rss/bg4g-adv-{suffix}-b.xml");
        for (tenant, query_id, rss) in [
            (tenant_a, format!("bg4g_adv_{suffix}_a"), &rss_a),
            (tenant_b, format!("bg4g_adv_{suffix}_b"), &rss_b),
        ] {
            delete_gather_later(app, &query_id);
            tenant_scope::scope(
                scope_of(tenant),
                app.state
                    .gather()
                    .register_query(listing_gather(&query_id, None, rss)),
            )
            .await
            .expect("register a site's feed");
        }

        let mut failures = Vec::new();
        for (host, cookies, item, own, other) in [
            (&host_a, &cookies_a, item_a, &rss_a, &rss_b),
            (&host_b, &cookies_b, item_b, &rss_b, &rss_a),
        ] {
            let (status, page) = send(
                app,
                host,
                cookies,
                Method::GET,
                &format!("/item/{item}"),
                None,
            )
            .await;
            // The template escapes `/` in an attribute.
            let advertises = |path: &str| {
                page.contains(&format!("href=\"{path}\""))
                    || page.contains(&format!("href=\"{}\"", path.replace('/', "&#x2F;")))
            };
            if status != StatusCode::OK || !advertises(own) {
                failures.push(format!(
                    "{host} ({status}) does not advertise its feed {own}"
                ));
            }
            if advertises(other) {
                failures.push(format!("{host} advertises the other site's feed {other}"));
            }
        }
        // What a restart builds from the stored gathers.
        let at_start =
            trovato_kernel::routes::live::FeedAudiences::from_gather(app.state.gather(), true);
        let paths = |tenant| -> Vec<String> {
            at_start
                .for_tenant(Some(tenant))
                .links
                .iter()
                .map(|l| l.path.clone())
                .collect()
        };
        if !paths(tenant_a).contains(&rss_a) || paths(tenant_a).contains(&rss_b) {
            failures.push(format!("at a restart A advertises {:?}", paths(tenant_a)));
        }

        let (status, _) = send(app, &host_a, &cookies_a, Method::GET, &rss_a, None).await;
        let metrics = app.state.metrics().encode();
        if status != StatusCode::OK || !metrics.contains(&format!("path=\"{rss_a}\"")) {
            failures.push(format!(
                "A's feed ({status}) is not counted under its route"
            ));
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

/// A path the catalogue's gather and a site's own both ask for (the catalogue's
/// arrived later, with a plugin: no save lets a site's own in) is the site's own
/// there, whichever query id sorts first, and the catalogue's everywhere else.
#[test]
fn a_shipped_gather_never_takes_over_a_sites_own_route() {
    run_test(async {
        let app = site_app();
        ensure_item_type(app).await;
        let (admin, network_cookies) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4g-ta", admin).await;
        let suffix = short_suffix();
        let older = format!("bg4gtake{suffix}older");
        let newer = format!("bg4gtake{suffix}newer");
        item_on(app, tenant_a, &older, admin, json!({}))
            .await
            .expect("A's older item");
        // `created` is in seconds: make the order unambiguous.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        item_on(app, tenant_a, &newer, admin, json!({}))
            .await
            .expect("A's newer item");
        let (_, cookies_a) = admin_on(app, &host_a).await;

        let route = format!("/bg4g-take-{suffix}");
        // The catalogue's, newest first, and sorting before the site's.
        let shared_id = format!("aa_bg4g_take_{suffix}");
        delete_gather_later(app, &shared_id);
        app.state
            .gather()
            .ship_query(listing_gather(
                &shared_id,
                Some(&route),
                &format!("/rss/bg4g-take-{suffix}-shared.xml"),
            ))
            .await
            .expect("ship the gather");
        // The site's own, oldest first, at the same route.
        let own_id = format!("zz_bg4g_take_{suffix}");
        delete_gather_later(app, &own_id);
        let mut own = listing_gather(
            &own_id,
            Some(&route),
            &format!("/rss/bg4g-take-{suffix}-own.xml"),
        );
        own.definition.sorts[0].direction = serde_json::from_value(json!("asc")).unwrap();
        tenant_scope::scope(scope_of(tenant_a), app.state.gather().register_query(own))
            .await
            .expect("register A's gather");

        let (status, body) = send(app, &host_a, &cookies_a, Method::GET, &route, None).await;
        let (at_newer, at_older) = (body.find(&newer), body.find(&older));
        assert!(
            status == StatusCode::OK && matches!((at_newer, at_older), (Some(n), Some(o)) if o < n),
            "{route} on A ({status}) is not A's own oldest first listing"
        );
        let (status, _) = send(
            app,
            NETWORK_HOST,
            &network_cookies,
            Method::GET,
            &route,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "the catalogue's on the main site");
    });
}

// =============================================================================
// Hosted tenancy part 6 (BG4h): search per site
// =============================================================================

/// The `total` of a JSON search page.
fn json_total(body: &str) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()?
        .get("total")?
        .as_u64()
}

/// A word only B's items hold is never found on A, as a whole word or as a
/// prefix, by the search page, the JSON search or the search service the AI
/// chat and the tools call; a word both sites hold is counted, and paged,
/// per site; a similarity search on A never ranks B's items; and no static
/// index is served on A, nor started by A's search page.
#[test]
fn search_on_one_site_finds_and_counts_only_that_sites_items() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4h-a", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4h-b", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        let (_, cookies_a) = admin_on(app, &host_a).await;
        let (_, cookies_b) = admin_on(app, &host_b).await;
        let marker = &b.marker;
        let prefix = &marker[..marker.len() - 4];

        // A word on two of A's items and three of B's.
        let shared = format!("bg4hboth{}", &Uuid::now_v7().simple().to_string()[20..]);
        // The searches below are counted on A and B; their rows go before
        // the sites do (the sites' deletion would take them too).
        let (state, db, words) = (app.state.clone(), app.db.clone(), marker.clone());
        let shared_word = shared.clone();
        defer_cleanup(move || async move {
            let _ = state.search().analytics().flush().await;
            let _ = sqlx::query(
                "DELETE FROM search_query_daily WHERE tenant_id IN ($1, $2) \
                 AND (query = $3 OR query LIKE $4 OR query LIKE $5)",
            )
            .bind(tenant_a)
            .bind(tenant_b)
            .bind(&shared_word)
            .bind(format!("{shared_word} %"))
            .bind(format!("{}%", &words[..words.len() - 4]))
            .execute(&db)
            .await;
        });
        let mut a_items = Vec::new();
        for n in 0..2 {
            a_items.push(
                item_on(app, tenant_a, &format!("{shared} a{n}"), admin, json!({}))
                    .await
                    .expect("A's item"),
            );
        }
        let mut b_items = vec![b.item];
        for n in 0..3 {
            b_items.push(
                item_on(app, tenant_b, &format!("{shared} b{n}"), admin, json!({}))
                    .await
                    .expect("B's item"),
            );
        }

        let mut failures = Vec::new();

        // Positive controls: B's own host finds B's word and counts B's
        // items, so their absence on A is the tenant filter at work.
        for q in [marker.as_str(), prefix] {
            let (status, body) = send(
                app,
                &host_b,
                &cookies_b,
                Method::GET,
                &format!("/api/v1/search?q={q}"),
                None,
            )
            .await;
            if status != StatusCode::OK || json_total(&body) != Some(1) {
                failures.push(format!(
                    "positive control: JSON search for {q} on B got {status}, total {:?}",
                    json_total(&body)
                ));
            }
        }
        let (_, body) = send(
            app,
            &host_b,
            &cookies_b,
            Method::GET,
            &format!("/search?q={prefix}"),
            None,
        )
        .await;
        if !body.contains(&b.item.to_string()) {
            failures.push("positive control: B's search page does not link B's item".to_string());
        }
        let (_, body) = send(
            app,
            &host_b,
            &cookies_b,
            Method::GET,
            &format!("/api/v1/search?q={shared}"),
            None,
        )
        .await;
        if json_total(&body) != Some(3) {
            failures.push(format!(
                "positive control: B counts {:?} of its 3 items",
                json_total(&body)
            ));
        }

        // Keyword and prefix: nothing of B on A. The page repeats the query,
        // so what must be absent is B's item: its id (in its link) and its
        // title.
        let b_item = b.item.to_string();
        let b_title = format!("{marker} item");
        for q in [marker.as_str(), prefix] {
            for path in [format!("/search?q={q}"), format!("/api/v1/search?q={q}")] {
                let (status, body) = send(app, &host_a, &cookies_a, Method::GET, &path, None).await;
                let found = body.contains(&b_item) || body.contains(&b_title);
                if status != StatusCode::OK || found {
                    failures.push(format!(
                        "{path} on A: {status}{}",
                        if found {
                            ", and B's item was found"
                        } else {
                            ""
                        }
                    ));
                }
                if path.starts_with("/api") && json_total(&body) != Some(0) {
                    failures.push(format!("{path} on A counts {:?}, not 0", json_total(&body)));
                }
            }
        }

        // Totals and pagers count A's items only.
        let (_, body) = send(
            app,
            &host_a,
            &cookies_a,
            Method::GET,
            &format!("/api/v1/search?q={shared}&per_page=1"),
            None,
        )
        .await;
        if json_total(&body) != Some(2) {
            failures.push(format!(
                "JSON search total on A is {:?}, not A's 2",
                json_total(&body)
            ));
        }
        let (_, body) = send(
            app,
            &host_a,
            &cookies_a,
            Method::GET,
            &format!("/search?q={shared}&limit=1"),
            None,
        )
        .await;
        if !body.contains("Page 1 of 2") || body.contains(&format!("{shared} b")) {
            failures.push("the search page on A does not page over A's 2 items only".to_string());
        }
        let (_, body) = send(
            app,
            &host_a,
            &cookies_a,
            Method::GET,
            &format!("/search?q={shared}&limit=1&page=3"),
            None,
        )
        .await;
        if body.contains(&format!("{shared} b")) {
            failures.push("page 3 of the search on A shows B's item".to_string());
        }

        // The search service itself, as the AI chat's retrieval and the
        // search tool call it inside A's request.
        let visibility = trovato_kernel::search::SearchVisibility::public(vec![LIVE_STAGE_ID]);
        for q in [marker.as_str(), prefix, shared.as_str()] {
            let results = tenant_scope::scope(
                scope_of(tenant_a),
                app.state.search().search_unrecorded(q, &visibility, 50, 0),
            )
            .await
            .expect("search on A");
            let foreign: Vec<_> = results
                .results
                .iter()
                .filter(|r| b_items.contains(&r.id))
                .collect();
            let expected = if q == shared { 2 } else { 0 };
            if !foreign.is_empty() || results.total != expected {
                failures.push(format!(
                    "the search service on A for {q}: total {}, {} of B's items",
                    results.total,
                    foreign.len()
                ));
            }
        }

        // Similarity: A's search never ranks B's items. The ranking is the
        // `trovato_semantic` plugin's, through the host call that applies the
        // site scope; the store only writes, and exists only where pgvector
        // is installed.
        if common::semantic::pgvector_available(&app.db).await {
            let model = format!("bg4h-test-{marker}");
            common::semantic::store_embedding(
                &app.db,
                a_items[0],
                "body",
                &model,
                &[1.0, 0.0, 0.0],
            )
            .await;
            for id in &b_items {
                common::semantic::store_embedding(&app.db, *id, "body", &model, &[1.0, 0.0, 0.0])
                    .await;
            }
            let on_a = tenant_scope::scope(
                scope_of(tenant_a),
                common::semantic::candidates(&app.db, &[1.0, 0.0, 0.0], &model, 50, false),
            )
            .await;
            let ids: Vec<Uuid> = on_a;
            if ids != vec![a_items[0]] {
                failures.push(format!(
                    "similarity search on A found {ids:?}, not only A's {}",
                    a_items[0]
                ));
            }
            let on_b = tenant_scope::scope(
                scope_of(tenant_b),
                common::semantic::candidates(&app.db, &[1.0, 0.0, 0.0], &model, 50, false),
            )
            .await;
            // The network host ranks its own items only, so other sites'
            // embeddings never crowd an ordinary gather's candidates out;
            // a network wide gather there asks for every site's.
            let network = Scope {
                tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                network_host: true,
            };
            let on_network = tenant_scope::scope(
                network,
                common::semantic::candidates(&app.db, &[1.0, 0.0, 0.0], &model, 50, false),
            )
            .await;
            if !on_network.is_empty() {
                failures.push(format!(
                    "similarity on the network host ranks {} site items",
                    on_network.len()
                ));
            }
            let every_site = tenant_scope::scope(
                network,
                common::semantic::candidates(&app.db, &[1.0, 0.0, 0.0], &model, 50, true),
            )
            .await;
            if every_site.len() != b_items.len() + 1 {
                failures.push(format!(
                    "network wide similarity found {} of every site's {}",
                    every_site.len(),
                    b_items.len() + 1
                ));
            }
            if on_b.len() != b_items.len() {
                failures.push(format!(
                    "positive control: similarity on B found {} of B's {}",
                    on_b.len(),
                    b_items.len()
                ));
            }
        } else {
            println!("pgvector unavailable: the similarity rows are skipped");
        }

        // The static index: one bundle for the whole install, so none of it
        // is served on A, even a file holding B's words that is on disk.
        let dir = app.state.runtime().pagefind_output_dir.clone();
        std::fs::create_dir_all(&dir).expect("pagefind dir");
        let file_name = format!("bg4h-{marker}.json");
        let file = dir.join(&file_name);
        std::fs::write(&file, format!("{{\"word\":\"{marker}\"}}")).expect("index file");
        let remove = file.clone();
        defer_cleanup(move || async move {
            let _ = std::fs::remove_file(&remove);
        });
        // By its own path and with a `.` segment. (The harness keeps the
        // index outside the static directory, so the other spellings that
        // reach it on a real site are the guard's unit tests in
        // `routes::static_files`.)
        let index_paths = [
            format!("/static/pagefind/{file_name}"),
            format!("/static/./pagefind/{file_name}"),
        ];
        for host in [host_a.as_str(), NETWORK_HOST] {
            for path in &index_paths {
                let (status, body) = send(app, host, &cookies_a, Method::GET, path, None).await;
                if status != StatusCode::NOT_FOUND || body.contains(marker.as_str()) {
                    failures.push(format!(
                        "the static index is served on {host} at {path}: {status}"
                    ));
                }
            }
        }
        let (_, body) = send(
            app,
            &host_a,
            &cookies_a,
            Method::GET,
            &format!("/search?q={shared}"),
            None,
        )
        .await;
        if body.contains("scolta.js") {
            failures.push("A's search page starts the browser index search".to_string());
        }

        assert!(
            failures.is_empty(),
            "{} search isolation row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// B's search statistics are counted on B and reported on B only, and an
/// assistant conversation started on B is neither found nor readable on A,
/// even by the person who started it.
#[test]
fn search_statistics_and_assistant_conversations_stay_on_their_site() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4h-sa", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4h-sb", admin).await;
        let marker = format!("bg4hstat{}", &Uuid::now_v7().simple().to_string()[20..]);
        let db = app.db.clone();
        let like = format!("{marker}%");
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM search_query_daily WHERE query LIKE $1")
                .bind(&like)
                .execute(&db)
                .await;
        });

        let mut failures = Vec::new();

        // Statistics: a search counted on B.
        let settings = trovato_kernel::search::SearchSettings::default();
        tenant_scope::scope(scope_of(tenant_b), async {
            let analytics = app.state.search().analytics();
            analytics.record(&settings, &marker, 0);
            analytics.count(&settings, trovato_kernel::search::analytics::Counter::Unmet);
        })
        .await;
        // And one on a site deleted before the flush: left out, never
        // failing the batch that holds B's.
        tenant_scope::scope(scope_of(Uuid::now_v7()), async {
            app.state
                .search()
                .analytics()
                .record(&settings, &format!("{marker} gone"), 1);
        })
        .await;
        app.state
            .search()
            .analytics()
            .flush()
            .await
            .expect("flush analytics");
        let stored: Result<Vec<(Uuid, i32)>, _> =
            sqlx::query_as("SELECT tenant_id, searches FROM search_query_daily WHERE query = $1")
                .bind(&marker)
                .fetch_all(&app.db)
                .await;
        match stored {
            Ok(rows) if rows == vec![(tenant_b, 1)] => {}
            other => failures.push(format!("B's search is stored as {other:?}")),
        }
        let unmet: Result<Vec<(Uuid,)>, _> = sqlx::query_as(
            "SELECT tenant_id FROM search_daily WHERE unmet > 0 AND tenant_id IN ($1, $2)",
        )
        .bind(tenant_a)
        .bind(tenant_b)
        .fetch_all(&app.db)
        .await;
        match unmet {
            Ok(rows) if rows == vec![(tenant_b,)] => {}
            other => failures.push(format!("B's day counter is stored as {other:?}")),
        }
        let (_admin_a, cookies_a) = admin_on(app, &host_a).await;
        // An account belongs to one site: B's conversation is B's administrator's.
        let (admin_b, cookies_b) = admin_on(app, &host_b).await;
        for (host, cookies, shown) in [(&host_b, &cookies_b, true), (&host_a, &cookies_a, false)] {
            let (status, body) = send(
                app,
                host,
                cookies,
                Method::GET,
                "/admin/reports/search",
                None,
            )
            .await;
            if status != StatusCode::OK || body.contains(&marker) != shown {
                failures.push(format!(
                    "the search report on {host} ({status}) {} B's query",
                    if shown { "does not show" } else { "shows" }
                ));
            }
        }

        // An assistant conversation B's administrator started on B.
        use trovato_kernel::models::assistant::Conversation;
        let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
            .bind(admin_b)
            .fetch_one(&app.db)
            .await
            .expect("admin name");
        let now = chrono::Utc::now().timestamp();
        let conversation = Conversation {
            id: Uuid::now_v7(),
            user_id: admin_b,
            plugin: "core".to_string(),
            scope: "bg4h_scope".to_string(),
            scope_id: None,
            title: format!("{marker} conversation"),
            status: "open".to_string(),
            snapshot: String::new(),
            links: json!([]),
            transcript: json!([]),
            message_count: 0,
            tokens_used: 0,
            created: now,
            changed: now,
        };
        tenant_scope::scope(
            scope_of(tenant_b),
            Conversation::create(&app.db, &conversation),
        )
        .await
        .expect("start the conversation on B");
        let db = app.db.clone();
        let id = conversation.id;
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM ai_conversation WHERE id = $1")
                .bind(id)
                .execute(&db)
                .await;
        });
        let cookies_owner_b = login_as(app, &host_b, &name).await;
        let path = format!("/api/v1/assistant/{id}");
        let (status, body) = send(app, &host_b, &cookies_owner_b, Method::GET, &path, None).await;
        if status != StatusCode::OK || !body.contains(&marker) {
            failures.push(format!("positive control: {path} on B got {status}"));
        }
        let (status, body) = send(app, &host_a, &cookies_a, Method::GET, &path, None).await;
        if status != StatusCode::NOT_FOUND || body.contains(&marker) {
            failures.push(format!("{path} on A got {status}"));
        }
        let on_a = tenant_scope::scope(scope_of(tenant_a), async {
            (
                Conversation::find_by_id(&app.db, id).await,
                Conversation::find_open(&app.db, admin_b, "bg4h_scope", None).await,
            )
        })
        .await;
        if !matches!(on_a, (Ok(None), Ok(None))) {
            failures.push(format!("B's conversation is found on A: {on_a:?}"));
        }
        // The proposals made on B, one in the conversation and one from a
        // tool call, are listed and shown on B only.
        let mut proposal_ids = Vec::new();
        for (conversation_id, summary) in [
            (Some(id), format!("{marker} in conversation")),
            (None, format!("{marker} from a tool call")),
        ] {
            let pid = Uuid::now_v7();
            proposal_ids.push(pid);
            if let Err(e) = sqlx::query(
                "INSERT INTO tool_proposal (id, tool, input, user_id, credential_kind, channel, \
                 summary, effect, created, expires, conversation_id, tenant_id) \
                 VALUES ($1, 'bg4h_tool', '{}', $2, 'session', 'assistant', $3, 'write', $4, \
                 $4 + 86400, $5, $6)",
            )
            .bind(pid)
            .bind(admin_b)
            .bind(&summary)
            .bind(now)
            .bind(conversation_id)
            .bind(tenant_b)
            .execute(&app.db)
            .await
            {
                failures.push(format!("a proposal cannot be stored on B: {e}"));
            }
        }
        let db = app.db.clone();
        let cleanup_ids = proposal_ids.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM tool_proposal WHERE id = ANY($1)")
                .bind(&cleanup_ids)
                .execute(&db)
                .await;
        });
        let (status, body) = send(
            app,
            &host_b,
            &cookies_owner_b,
            Method::GET,
            "/admin/proposals?tool=bg4h_tool",
            None,
        )
        .await;
        if status != StatusCode::OK || body.matches(marker.as_str()).count() < 2 {
            failures.push(format!(
                "positive control: the proposal list on B ({status}) does not show B's two"
            ));
        }
        let (status, body) = send(
            app,
            &host_a,
            &cookies_a,
            Method::GET,
            "/admin/proposals?tool=bg4h_tool",
            None,
        )
        .await;
        if !status.is_success() || body.contains(marker.as_str()) {
            failures.push(format!(
                "the proposal list on A ({status}) shows B's proposals"
            ));
        }
        for pid in &proposal_ids {
            let path = format!("/admin/proposals/{pid}");
            let (status, body) = send(app, &host_a, &cookies_a, Method::GET, &path, None).await;
            if status != StatusCode::NOT_FOUND || body.contains(marker.as_str()) {
                failures.push(format!("{path} on A got {status}"));
            }
        }

        // A's own conversation of the same scope opens beside B's.
        let own = Conversation {
            id: Uuid::now_v7(),
            title: "A's own".to_string(),
            ..conversation.clone()
        };
        let own_id = own.id;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM ai_conversation WHERE id = $1")
                .bind(own_id)
                .execute(&db)
                .await;
        });
        if let Err(e) =
            tenant_scope::scope(scope_of(tenant_a), Conversation::create(&app.db, &own)).await
        {
            failures.push(format!(
                "A cannot open its own conversation of the scope: {e:#}"
            ));
        }

        assert!(
            failures.is_empty(),
            "{} statistics or conversation isolation row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// Where the static index is off, its change queue is emptied rather than
/// left to grow with every item ever changed or deleted.
#[test]
fn the_static_index_queue_is_emptied_where_the_index_is_off() {
    run_test(async {
        let app = host_app();
        let ids: Vec<Uuid> = (0..3).map(|_| Uuid::now_v7()).collect();
        let db = app.db.clone();
        let cleanup = ids.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
                .bind(&cleanup)
                .execute(&db)
                .await;
        });
        // The discard empties the whole queue, so another copy of this test on
        // the same database (the flake gate runs two at once) would take these
        // rows into its own count. One copy at a time.
        let mut turn = app.db.acquire().await.expect("a connection for the turn");
        sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
            .bind("tenant_isolation_test static index discard")
            .execute(&mut *turn)
            .await
            .expect("take the discard's turn");
        // Rows as the delete trigger leaves them for items that are gone.
        for id in &ids {
            sqlx::query(
                "INSERT INTO search_index_queue (item_id, op, reason) VALUES ($1, 2, 'item') \
                 ON CONFLICT (item_id) DO NOTHING",
            )
            .bind(id)
            .execute(&app.db)
            .await
            .expect("queue a deleted item");
        }
        let discarded = trovato_kernel::cron::discard_static_index_queue(&app.db)
            .await
            .expect("empty the queue");
        assert!(discarded >= 3, "discarded {discarded}");
        let left: i64 =
            sqlx::query_scalar("SELECT count(*) FROM search_index_queue WHERE item_id = ANY($1)")
                .bind(&ids)
                .fetch_one(&app.db)
                .await
                .expect("count the queue");
        assert_eq!(left, 0);
        sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
            .bind("tenant_isolation_test static index discard")
            .execute(&mut *turn)
            .await
            .expect("give the discard's turn back");
    });
}

/// The queue is emptied around a row that another transaction is writing, which
/// stays for the next cycle. Waiting for it is a deadlock when that transaction
/// then asks for a row the discard has taken, as the delete of a site's items does.
#[test]
fn emptying_the_static_index_queue_waits_for_no_one() {
    run_test(async {
        let app = host_app();
        let ids: Vec<Uuid> = (0..3).map(|_| Uuid::now_v7()).collect();
        let (db, cleanup) = (app.db.clone(), ids.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
                .bind(&cleanup)
                .execute(&db)
                .await;
        });
        // One discard at a time, as in the test above. Of the transaction, so a
        // failure here gives the turn back.
        let mut turn = app.db.begin().await.expect("a transaction for the turn");
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind("tenant_isolation_test static index discard")
            .execute(&mut *turn)
            .await
            .expect("take the discard's turn");
        sqlx::query(
            "INSERT INTO search_index_queue (item_id, op, reason) \
             SELECT id, 2, 'item' FROM unnest($1::uuid[]) AS q(id)",
        )
        .bind(&ids)
        .execute(&app.db)
        .await
        .expect("queue three deleted items");
        let mut writing = app.db.begin().await.expect("another transaction");
        sqlx::query("UPDATE search_index_queue SET op = 1 WHERE item_id = $1")
            .bind(ids[1])
            .execute(&mut *writing)
            .await
            .expect("hold one of them");
        // The limit only ends a discard that waits for the row held here.
        tokio::time::timeout(
            std::time::Duration::from_secs(60),
            trovato_kernel::cron::discard_static_index_queue(&app.db),
        )
        .await
        .expect("the discard waited for a row another transaction holds")
        .expect("empty the queue");
        writing.commit().await.expect("finish the other write");
        let left: Vec<Uuid> =
            sqlx::query_scalar("SELECT item_id FROM search_index_queue WHERE item_id = ANY($1)")
                .bind(&ids)
                .fetch_all(&app.db)
                .await
                .expect("read the queue");
        assert_eq!(left, [ids[1]], "the one that was being written");
        turn.commit().await.expect("give the discard's turn back");
    });
}

/// A site deleted while the analytics flush runs never takes another site's
/// counts down with it: the flush either sees it gone or holds it until the
/// counts are written.
#[test]
fn a_site_deleted_during_a_flush_never_drops_another_sites_counts() {
    run_test(async {
        let app = host_app();
        let (kept, doomed) = (Uuid::now_v7(), Uuid::now_v7());
        for tenant in [kept, doomed] {
            let name = format!("bg4hflush{}", &tenant.simple().to_string()[16..]);
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(tenant)
                .bind(&name)
                .execute(&app.db)
                .await
                .expect("a bare tenant");
        }
        let db = app.db.clone();
        defer_cleanup(move || async move {
            // One site a statement: a batch delete takes two sites' `system`
            // roles in its own order, and an item type insert in another
            // process takes them in another, which deadlocks.
            for tenant in [kept, doomed] {
                let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
                    .bind(tenant)
                    .execute(&db)
                    .await;
            }
        });
        let query = format!("bg4hflush{}", Uuid::now_v7().simple());
        let settings = trovato_kernel::search::SearchSettings::default();
        let analytics = app.state.search().analytics();
        for tenant in [kept, doomed] {
            tenant_scope::scope(scope_of(tenant), async {
                analytics.record(&settings, &query, 1);
            })
            .await;
        }

        // The delete holds the site's row while the flush starts.
        let mut deleting = app.db.begin().await.expect("begin the delete");
        sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(doomed)
            .execute(&mut *deleting)
            .await
            .expect("delete the site");
        let state = app.state.clone();
        let flush = tokio::spawn(async move { state.search().analytics().flush().await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        deleting.commit().await.expect("commit the delete");
        flush
            .await
            .expect("the flush task")
            .expect("the flush succeeds");

        let stored: Vec<(Uuid, i32)> =
            sqlx::query_as("SELECT tenant_id, searches FROM search_query_daily WHERE query = $1")
                .bind(&query)
                .fetch_all(&app.db)
                .await
                .expect("read the counts");
        assert_eq!(stored, vec![(kept, 1)]);
    });
}

// ---------------------------------------------------------------------------
// Part 7 (BG4k): groups per site.
// ---------------------------------------------------------------------------

use trovato_kernel::group::{
    GroupContentType, GroupError, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};

/// A group type named `name` holding the fixture item type: outsiders (the
/// anonymous visitor and any signed in user) see its groups and content when
/// `visibility` is public, members always.
fn group_type_named(name: &str, visibility: GroupVisibility) -> GroupType {
    let mut t = GroupType::new(name, "BG4k group type", visibility);
    t.content_types = vec![GroupContentType {
        item_type: ITEM_TYPE.to_string(),
        cardinality: 2,
    }];
    let role = |name: &str, scope: RoleScope, site: &[&str]| GroupRole {
        name: name.into(),
        label: name.into(),
        scope,
        site_roles: site.iter().map(|s| s.to_string()).collect(),
        admin: false,
        permissions: vec!["view group".into(), "view content".into()],
    };
    t.roles = vec![
        role(
            "visitor",
            RoleScope::Outsider,
            &["anonymous", "authenticated"],
        ),
        role("member", RoleScope::Insider, &["authenticated"]),
    ];
    t
}

/// The turn of the tests that save a network group type: every site is given its
/// own copy of the item type it is made of, which a test that compares a whole
/// site before and after must not see arrive. Taken after [`cache_turn_read`].
static NETWORK_GROUP_TYPES: common::SiteLock =
    common::SiteLock::new("tenant_isolation:network_group_types");

/// A fresh group type name, its item type removed when the test ends (after
/// the sites seeded later, whose own types and groups go with them), and a
/// network type of that name, if one was saved, deleted first.
fn group_type_name(app: &TestApp, tag: &str) -> String {
    let name = format!("bg4k{tag}{}", &Uuid::now_v7().simple().to_string()[20..]);
    let (db, groups, cleanup_name) = (app.db.clone(), app.state.groups().clone(), name.clone());
    defer_cleanup(move || async move {
        let _ = groups.delete_type(&cleanup_name).await;
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&cleanup_name)
            .execute(&db)
            .await;
        for sql in [
            "DELETE FROM site_item_type WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&cleanup_name).execute(&db).await;
        }
    });
    name
}

fn group_error(e: &anyhow::Error) -> Option<GroupError> {
    e.downcast_ref::<GroupError>().cloned()
}

/// A group of `type_name` made on `tenant`'s site by the network admin.
async fn group_on(app: &TestApp, tenant: Uuid, type_name: &str, title: &str) -> Uuid {
    tenant_scope::scope(scope_of(tenant), async {
        app.state
            .groups()
            .create_group(type_name, title, 1, &admin_context())
            .await
            .expect("create a group")
            .id
    })
    .await
}

/// A type a site defines is unknown on every other site (listed, read or
/// used to create a group), while a network type is usable on both; a site
/// type never takes a network type's name, nor the network a site's.
#[test]
fn a_sites_own_group_type_is_unknown_on_another_site() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold().await;
        ensure_item_type(app).await;
        let own = group_type_name(app, "own");
        let network = group_type_name(app, "net");
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4k-ta", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4k-tb", admin).await;
        let groups = app.state.groups();

        // The network type is saved outside any site; A's own type on A.
        groups
            .save_type(&group_type_named(&network, GroupVisibility::Public))
            .await
            .expect("save the network type");
        tenant_scope::scope(
            scope_of(tenant_a),
            groups.save_type(&group_type_named(&own, GroupVisibility::Public)),
        )
        .await
        .expect("save A's own type");
        let stored: Vec<(String, Option<Uuid>)> = sqlx::query_as(
            "SELECT machine_name, tenant_id FROM group_type WHERE machine_name = ANY($1) \
             ORDER BY machine_name",
        )
        .bind(vec![own.clone(), network.clone()])
        .fetch_all(&app.db)
        .await
        .expect("stored types");
        let owner = |name: &str| stored.iter().find(|(n, _)| n == name).map(|(_, t)| *t);
        assert_eq!(
            owner(&own),
            Some(Some(tenant_a)),
            "A's type is stored as A's"
        );
        assert_eq!(owner(&network), Some(None), "the network type is no site's");

        let names = |tenant: Uuid| async move {
            tenant_scope::scope(scope_of(tenant), groups.list_types())
                .await
                .expect("list types")
                .into_iter()
                .map(|t| t.machine_name)
                .collect::<Vec<_>>()
        };
        let on_a = names(tenant_a).await;
        let on_b = names(tenant_b).await;
        assert!(on_a.contains(&own) && on_a.contains(&network), "{on_a:?}");
        assert!(on_b.contains(&network), "B sees the network type: {on_b:?}");
        assert!(!on_b.contains(&own), "B lists A's own type: {on_b:?}");
        let outside = groups.list_types().await.expect("list types");
        assert!(
            !outside.iter().any(|t| t.machine_name == own),
            "the network's own listing shows a site's type"
        );
        assert!(
            tenant_scope::scope(scope_of(tenant_b), groups.get_type(&own))
                .await
                .expect("get type")
                .is_none(),
            "B reads A's own type"
        );

        // Creating a group: A's type is unknown on B, as a missing one is.
        let refused = tenant_scope::scope(
            scope_of(tenant_b),
            groups.create_group(&own, "bg4k refused group", 1, &admin_context()),
        )
        .await
        .expect_err("a group of A's type on B");
        let missing = tenant_scope::scope(
            scope_of(tenant_b),
            groups.create_group("bg4k_no_such_type", "bg4k missing", 1, &admin_context()),
        )
        .await
        .expect_err("a group of no type");
        assert!(
            matches!(group_error(&refused), Some(GroupError::UnknownType(_)))
                && matches!(group_error(&missing), Some(GroupError::UnknownType(_))),
            "refused as {refused:#}, a missing type as {missing:#}"
        );
        group_on(app, tenant_a, &own, "bg4k A's own group").await;
        group_on(app, tenant_a, &network, "bg4k A's network group").await;
        group_on(app, tenant_b, &network, "bg4k B's network group").await;

        // Neither side may take the other's name.
        let shadow = tenant_scope::scope(
            scope_of(tenant_b),
            groups.save_type(&group_type_named(&network, GroupVisibility::Private)),
        )
        .await
        .expect_err("B shadowing the network type");
        assert!(
            matches!(group_error(&shadow), Some(GroupError::NetworkType(_))),
            "{shadow:#}"
        );
        let taken = groups
            .save_type(&group_type_named(&own, GroupVisibility::Private))
            .await
            .expect_err("the network taking A's name");
        assert!(
            matches!(group_error(&taken), Some(GroupError::SiteType(_))),
            "{taken:#}"
        );
        // A network type is seen on A too, so it may not hold A's groups as
        // its content.
        let holder = group_type_name(app, "hold");
        let mut nesting = group_type_named(&holder, GroupVisibility::Public);
        nesting.content_types.push(GroupContentType {
            item_type: own.clone(),
            cardinality: 1,
        });
        let nested = groups
            .save_type(&nesting)
            .await
            .expect_err("a network type holding A's groups");
        assert!(
            matches!(group_error(&nested), Some(GroupError::InvalidType(_))),
            "{nested:#}"
        );
        let deleted = tenant_scope::scope(scope_of(tenant_b), groups.delete_type(&network)).await;
        assert!(
            matches!(
                deleted.as_ref().map_err(group_error),
                Err(Some(GroupError::NetworkType(_)))
            ),
            "B deleting the network type: {deleted:?}"
        );
        let still: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM group_type WHERE machine_name = ANY($1)")
                .bind(vec![own.clone(), network.clone()])
                .fetch_one(&app.db)
                .await
                .expect("count types");
        assert_eq!(
            still, 2,
            "a refused save or delete changed the stored types"
        );

        // Deleting the name from outside any site, where no network type of
        // it exists, deletes nothing of A's.
        let reader = plain_user(app).await;
        app.put_account_on_tenant(reader.id, tenant_a).await;
        let own_group = group_on(app, tenant_a, &own, "bg4k A's own group, kept").await;
        tenant_scope::scope(
            scope_of(tenant_a),
            groups.add_member(own_group, reader.id, MemberState::Active),
        )
        .await
        .expect("a member of A's own group");
        assert!(
            !groups
                .delete_type(&own)
                .await
                .expect("delete outside a site"),
            "the network deleted A's own type"
        );
        let kept: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM group_relationship WHERE group_id = $1")
                .bind(own_group)
                .fetch_one(&app.db)
                .await
                .expect("count A's memberships");
        assert_eq!(
            kept, 1,
            "deleting the name outside a site removed A's memberships"
        );
    });
}

/// A network wide gather on the network host lists every site's items, but
/// never one a site's own group type governs: the rules it reads are the
/// network's types, so such a row is left out rather than shown.
#[test]
fn a_network_wide_gather_never_lists_a_sites_own_group_content() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold().await;
        ensure_item_type(app).await;
        let name = group_type_name(app, "nw");
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4k-nw", admin).await;
        let groups = app.state.groups();
        tenant_scope::scope(
            scope_of(tenant_a),
            groups.save_type(&group_type_named(&name, GroupVisibility::Private)),
        )
        .await
        .expect("A's own private type");
        let marker = format!("bg4knw{}", &Uuid::now_v7().simple().to_string()[20..]);
        let group = group_on(app, tenant_a, &name, &format!("{marker} group")).await;
        let private = item_on(
            app,
            tenant_a,
            &format!("{marker} private"),
            admin,
            json!({}),
        )
        .await
        .expect("A's private item");
        let open = item_on(app, tenant_a, &format!("{marker} open"), admin, json!({}))
            .await
            .expect("A's ungrouped item");
        tenant_scope::scope(scope_of(tenant_a), groups.add_content(group, private))
            .await
            .expect("A's item in A's private group");

        let definition: trovato_kernel::gather::QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "network_wide": true,
            "filters": [{
                "field": "title",
                "operator": "contains",
                "value": marker,
            }],
        }))
        .expect("definition");
        let display: trovato_kernel::gather::QueryDisplay =
            serde_json::from_value(json!({ "items_per_page": 50 })).expect("display");
        let viewer = plain_user(app).await;
        let outsider = UserContext::authenticated(viewer.id, vec!["access content".into()])
            .with_roles(vec!["authenticated".into()]);
        let ctx = trovato_kernel::gather::QueryContext {
            current_user_id: Some(outsider.id),
            viewer: Some(outsider.clone()),
            ..Default::default()
        };
        let network = Scope {
            tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
            network_host: true,
        };
        let listed: Vec<String> = tenant_scope::scope(
            network,
            app.state.gather().execute_definition(
                &definition,
                &display,
                1,
                std::collections::HashMap::new(),
                LIVE_STAGE_ID,
                &ctx,
            ),
        )
        .await
        .expect("the network wide gather runs")
        .items
        .iter()
        .filter_map(|row| row.get("id").and_then(|id| id.as_str()).map(String::from))
        .collect();
        assert!(
            listed.contains(&open.to_string()),
            "the network wide gather does not list A's ungrouped item: the row proves nothing"
        );
        assert!(
            !listed.contains(&private.to_string()) && !listed.contains(&group.to_string()),
            "the network host lists A's private group or its content: {listed:?}"
        );
    });
}

/// Two sites each own a type of one machine name with different config: each
/// site's groups follow its own type, in the item check, in a listing and in
/// the cached grants, which never answer one site from the other's entry.
#[test]
fn two_sites_owning_a_group_type_of_one_name_each_follow_their_own() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold().await;
        ensure_item_type(app).await;
        let name = group_type_name(app, "same");
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4k-sa", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4k-sb", admin).await;
        let groups = app.state.groups();
        // Private on A, public on B.
        for (tenant, visibility) in [
            (tenant_a, GroupVisibility::Private),
            (tenant_b, GroupVisibility::Public),
        ] {
            tenant_scope::scope(
                scope_of(tenant),
                groups.save_type(&group_type_named(&name, visibility)),
            )
            .await
            .expect("save the site's own type");
        }
        let group_a = group_on(app, tenant_a, &name, "bg4k same A").await;
        let group_b = group_on(app, tenant_b, &name, "bg4k same B").await;
        let item_a = item_on(app, tenant_a, "bg4k same A item", admin, json!({}))
            .await
            .expect("A's item");
        let item_b = item_on(app, tenant_b, "bg4k same B item", admin, json!({}))
            .await
            .expect("B's item");
        tenant_scope::scope(scope_of(tenant_a), groups.add_content(group_a, item_a))
            .await
            .expect("A's item in A's group");
        tenant_scope::scope(scope_of(tenant_b), groups.add_content(group_b, item_b))
            .await
            .expect("B's item in B's group");

        let viewer = plain_user(app).await;
        let outsider = UserContext::authenticated(viewer.id, vec!["access content".into()])
            .with_roles(vec!["authenticated".into()]);
        let decide = |tenant: Uuid, id: Uuid| {
            let outsider = outsider.clone();
            async move {
                tenant_scope::scope(scope_of(tenant), async {
                    let item = Item::find_by_id(&app.db, id)
                        .await
                        .expect("load item")
                        .expect("the item is on this site");
                    app.state
                        .items()
                        .check_access(&item, "view", &outsider)
                        .await
                        .expect("check access")
                })
                .await
            }
        };
        // B's entry first; A's rules must still be A's own. (The site in the
        // cache key is the next row's: these two configs differ, so their
        // entries differ by the type's hash as well.)
        assert!(
            decide(tenant_b, item_b).await,
            "B's public type shows B's item"
        );
        let rules = app.state.items().group_rules();
        tenant_scope::scope(
            scope_of(tenant_b),
            rules.fill_grants_paused("view", &outsider, async {}),
        )
        .await
        .expect("fill B's grants");
        assert!(
            !decide(tenant_a, item_a).await,
            "A's private type hides A's item"
        );
        let predicate = tenant_scope::scope(
            scope_of(tenant_a),
            rules.predicate("view", &outsider, Some(&[ITEM_TYPE.to_string()])),
        )
        .await
        .expect("A's predicate")
        .expect("A's type governs the fixture type");
        let listed: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM item WHERE id = ANY($1) AND {predicate}"
        )))
        .bind(vec![item_a, item_b])
        .fetch_all(&app.db)
        .await
        .expect("list through A's predicate");
        assert!(
            !listed.contains(&item_a),
            "A's predicate admits A's private item"
        );

        let cached = |tenant: Uuid| {
            let outsider = outsider.clone();
            let name = name.clone();
            async move {
                tenant_scope::scope(scope_of(tenant), async {
                    rules
                        .fill_grants_paused("view", &outsider, async {})
                        .await
                        .ok();
                    rules.cached_grants(&outsider, &name).await
                })
                .await
            }
        };
        let on_a = cached(tenant_a).await.expect("A's cached grants");
        let on_b = cached(tenant_b).await.expect("B's cached grants");
        let outsider_view = |g: &trovato_kernel::group::TypeGrants| {
            g.lists
                .iter()
                .any(|l| l.op == "view" && l.permission == "view content" && l.outsider)
        };
        assert!(
            outsider_view(&on_b),
            "B's public type grants outsiders: {on_b:?}"
        );
        assert!(
            !outsider_view(&on_a),
            "A answered from B's grants: {on_a:?}"
        );
    });
}

/// A group write refuses another site's group, item or type with the answer a
/// missing one gets, inside a site's request and outside any; a member from
/// anywhere joins, and the relationship is the group's site's; counts and
/// lists never cross.
#[test]
fn a_group_never_holds_another_sites_item_and_its_rows_stay_on_its_site() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold().await;
        ensure_item_type(app).await;
        let name = group_type_name(app, "rel");
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4k-ra", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4k-rb", admin).await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type_named(&name, GroupVisibility::Public))
            .await
            .expect("save the network type");
        let group_a = group_on(app, tenant_a, &name, "bg4k rel A").await;
        let item_a = item_on(app, tenant_a, "bg4k rel A item", admin, json!({}))
            .await
            .expect("A's item");
        let item_b = item_on(app, tenant_b, "bg4k rel B item", admin, json!({}))
            .await
            .expect("B's item");

        // B's item into A's group: refused as a missing item, on A's host
        // and from outside any site (the CLI, a network job).
        for scoped in [true, false] {
            let add = |id: Uuid| async move {
                if scoped {
                    tenant_scope::scope(scope_of(tenant_a), groups.add_content(group_a, id)).await
                } else {
                    groups.add_content(group_a, id).await
                }
            };
            let foreign = add(item_b).await.expect_err("B's item in A's group");
            let missing = add(Uuid::now_v7()).await.expect_err("a missing item");
            assert!(
                matches!(group_error(&foreign), Some(GroupError::NoItem(_)))
                    && matches!(group_error(&missing), Some(GroupError::NoItem(_))),
                "scoped {scoped}: refused as {foreign:#}, a missing item as {missing:#}"
            );
        }
        // A's group from B's host is no group, as a missing one is not.
        let foreign = tenant_scope::scope(scope_of(tenant_b), groups.add_content(group_a, item_b))
            .await
            .expect_err("A's group on B");
        let missing = tenant_scope::scope(
            scope_of(tenant_b),
            groups.add_content(Uuid::now_v7(), item_b),
        )
        .await
        .expect_err("a missing group");
        assert!(
            matches!(group_error(&foreign), Some(GroupError::NotAGroup(_)))
                && matches!(group_error(&missing), Some(GroupError::NotAGroup(_))),
            "refused as {foreign:#}, a missing group as {missing:#}"
        );
        tenant_scope::scope(scope_of(tenant_a), groups.add_content(group_a, item_a))
            .await
            .expect("A's item in A's group");

        // Whatever writes the row, the database holds it to the same rule:
        // B's item never lands in A's group, nor a relationship of A's
        // group on B.
        let direct = |item: Uuid, tenant: Uuid| {
            sqlx::query(
                "INSERT INTO group_relationship \
                 (id, group_id, kind, target_type, target_id, state, created, tenant_id) \
                 VALUES ($1, $2, 'content', 'item', $3, 'active', 0, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(group_a)
            .bind(item)
            .bind(tenant)
            .execute(&app.db)
        };
        for (item, tenant, what) in [
            (item_b, tenant_a, "B's item in A's group"),
            (item_b, tenant_b, "B's item in A's group, stored on B"),
            (item_a, tenant_b, "A's item in A's group, stored on B"),
        ] {
            let refused = direct(item, tenant).await.expect_err(what);
            assert_eq!(
                refused
                    .as_database_error()
                    .and_then(|e| e.code())
                    .as_deref(),
                Some("23514"),
                "{what}: {refused:#}"
            );
        }

        // A reader who is no member of A's site joins A's group, from A's
        // host and from outside any site: both relationships are A's.
        let reader = plain_user(app).await;
        let other = plain_user(app).await;
        app.put_account_on_tenant(reader.id, tenant_a).await;
        tenant_scope::scope(
            scope_of(tenant_a),
            groups.add_member(group_a, reader.id, MemberState::Active),
        )
        .await
        .expect("a reader joins A's group");
        groups
            .add_member(group_a, other.id, MemberState::Active)
            .await
            .expect("added from outside any site");
        let refused = tenant_scope::scope(
            scope_of(tenant_b),
            groups.add_member(group_a, other.id, MemberState::Pending),
        )
        .await
        .expect_err("B changing a membership of A's group");
        assert!(
            matches!(group_error(&refused), Some(GroupError::NotAGroup(_))),
            "{refused:#}"
        );
        let stored: Vec<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM group_relationship WHERE group_id = $1")
                .bind(group_a)
                .fetch_all(&app.db)
                .await
                .expect("A's relationships");
        assert_eq!(stored.len(), 3, "the content and two memberships");
        assert!(
            stored.iter().all(|t| *t == tenant_a),
            "a relationship of A's group is not A's: {stored:?}"
        );

        // Counts and lists: A's on A, nothing on B.
        let stats_a = tenant_scope::scope(scope_of(tenant_a), groups.stats(group_a))
            .await
            .expect("stats on A")
            .expect("A's group has counts");
        assert_eq!(
            (stats_a.member_count, stats_a.content_count),
            (2, 1),
            "A's counts include only A's rows"
        );
        assert!(
            tenant_scope::scope(scope_of(tenant_b), groups.stats(group_a))
                .await
                .expect("stats on B")
                .is_none(),
            "B reads A's group's counts"
        );
        assert!(
            tenant_scope::scope(scope_of(tenant_b), groups.groups_of_item(item_a))
                .await
                .expect("groups of A's item on B")
                .is_empty(),
            "B lists the groups of A's item"
        );
        let (on_b, total_b) = tenant_scope::scope(
            scope_of(tenant_b),
            groups.groups_of_user(reader.id, None, 50, 0),
        )
        .await
        .expect("the reader's groups on B");
        assert!(
            on_b.is_empty() && total_b == 0,
            "B lists A's group for its member"
        );
        let (on_a, total_a) = tenant_scope::scope(
            scope_of(tenant_a),
            groups.groups_of_user(reader.id, None, 50, 0),
        )
        .await
        .expect("the reader's groups on A");
        assert_eq!(
            (on_a.len(), total_a),
            (1, 1),
            "A lists its group for its member"
        );
        assert!(
            tenant_scope::scope(scope_of(tenant_b), groups.membership(group_a, reader.id))
                .await
                .expect("membership on B")
                .is_none(),
            "B reads a membership of A's group"
        );

        // The member's grants, filled on A first: B never answers from A's
        // entry, and B's are computed from B's groups alone.
        let member = UserContext::authenticated(reader.id, vec!["access content".into()])
            .with_roles(vec!["authenticated".into()]);
        let rules = app.state.items().group_rules();
        let grants = |tenant: Uuid| {
            let (member, name) = (member.clone(), name.clone());
            async move {
                tenant_scope::scope(scope_of(tenant), async {
                    rules
                        .fill_grants_paused("view", &member, async {})
                        .await
                        .expect("fill grants");
                    rules.cached_grants(&member, &name).await
                })
                .await
            }
        };
        let on_a = grants(tenant_a).await.expect("the member's grants on A");
        let on_b = grants(tenant_b).await.expect("the member's grants on B");
        assert!(on_a.member, "A's grants know its member: {on_a:?}");
        assert!(!on_b.member, "B answered from A's grants: {on_b:?}");
    });
}

// ---------------------------------------------------------------------------
// Part 8 (BG4i): site roles, group roles read on the current site, membership
// and disabling a site.
// ---------------------------------------------------------------------------

use trovato_kernel::services::site_roles;
use trovato_kernel::stage::ConflictType;

/// An account with [`PASSWORD`] that is no administrator, removed when the
/// test ends (its memberships and assignments go with it).
async fn account(app: &TestApp, tag: &str) -> trovato_kernel::models::User {
    let name = format!("bg4i_{tag}_{}", &Uuid::now_v7().simple().to_string()[20..]);
    app.create_test_user(
        &name,
        PASSWORD,
        &format!("{name}@tenant-isolation-test.invalid"),
    )
    .await;
    let user = trovato_kernel::models::User::find_by_name(&app.db, &name)
        .await
        .expect("load the account")
        .expect("the account exists");
    let (db, id) = (app.db.clone(), user.id);
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    user
}

/// The machine name of the site `tenant`.
async fn machine_name_of(app: &TestApp, tenant: Uuid) -> String {
    sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id = $1")
        .bind(tenant)
        .fetch_one(&app.db)
        .await
        .expect("the site's machine name")
}

/// `user` added to the site `tenant` holding `roles`, through the service
/// the CLI uses, with this server's permission cache cleared after.
async fn member_of(
    app: &TestApp,
    tenant: Uuid,
    user: &trovato_kernel::models::User,
    roles: &[&str],
) {
    let machine = machine_name_of(app, tenant).await;
    // An account belongs to one tenant: the member is the site's.
    app.put_account_on_tenant(user.id, tenant).await;
    site_roles::add_member(&app.db, &machine, &user.name, roles)
        .await
        .expect("add the member");
    app.state.permissions().invalidate_all();
}

/// `user`'s context as the real permission service builds it on `tenant`'s
/// site (`None`: outside any site, as a single site builds it).
async fn context_on(
    app: &TestApp,
    tenant: Option<Uuid>,
    user: &trovato_kernel::models::User,
) -> UserContext {
    let build = app.state.permissions().user_context(user);
    match tenant {
        Some(tenant) => tenant_scope::scope(scope_of(tenant), build).await,
        None => build.await,
    }
    .expect("build the user's context")
}

/// Whether `ctx` may `op` the item `id` of the site `tenant`.
async fn may(app: &TestApp, tenant: Uuid, id: Uuid, op: &str, ctx: &UserContext) -> bool {
    tenant_scope::scope(scope_of(tenant), async {
        let item = Item::find_by_id(&app.db, id)
            .await
            .expect("load the item")
            .expect("the item is on this site");
        app.state
            .items()
            .check_access(&item, op, ctx)
            .await
            .expect("check access")
    })
    .await
}

/// A site's owner, author and moderator hold their roles on their site and
/// nothing on another: an owner of A edits, deletes, moderates and manages
/// members on A and none of it on B; an author edits their own item on A and
/// not another author's; a moderator of A moderates A and not B; and outside
/// any site (a single site's request) none of it is held.
#[test]
fn a_site_role_grants_on_its_own_site_and_nowhere_else() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let owner = account(app, "owner").await;
        let author = account(app, "author").await;
        let other_author = account(app, "author2").await;
        let moderator = account(app, "mod").await;
        // Every account that authors an item is made before the sites, so
        // it is removed after them (cleanups run last first, and an item
        // holds its author).
        let b_author = account(app, "bauthor").await;
        let (host_a, tenant_a) = seed_site(app, "bg4i-ra", owner.id).await;
        let (host_b, tenant_b) = seed_site(app, "bg4i-rb", admin).await;
        member_of(app, tenant_a, &author, &[site_roles::AUTHOR]).await;
        member_of(app, tenant_a, &other_author, &[site_roles::AUTHOR]).await;
        member_of(app, tenant_a, &moderator, &[site_roles::MODERATOR]).await;
        // B's author too, so B has members of its own.
        member_of(app, tenant_b, &b_author, &[site_roles::AUTHOR]).await;

        let a_item = item_on(app, tenant_a, "bg4i A item", other_author.id, json!({}))
            .await
            .expect("A's item");
        let a_own = item_on(app, tenant_a, "bg4i A own item", author.id, json!({}))
            .await
            .expect("the author's item");
        let b_item = item_on(app, tenant_b, "bg4i B item", b_author.id, json!({}))
            .await
            .expect("B's item");

        let mut failures = Vec::new();
        let owner_a = context_on(app, Some(tenant_a), &owner).await;
        let owner_b = context_on(app, Some(tenant_b), &owner).await;
        let owner_site = context_on(app, None, &owner).await;
        for (what, held) in [
            (
                "owner edits A's item on A",
                may(app, tenant_a, a_item, "edit", &owner_a).await,
            ),
            (
                "owner deletes A's item on A",
                may(app, tenant_a, a_item, "delete", &owner_a).await,
            ),
            ("owner moderates on A", owner_a.can("administer comments")),
            (
                "owner manages A's members",
                owner_a.can("administer site members"),
            ),
            (
                "owner bypasses group rules on A",
                owner_a.can("bypass group access"),
            ),
        ] {
            if !held {
                failures.push(format!("not held: {what}"));
            }
        }
        for (what, held) in [
            (
                "owner of A edits B's item",
                may(app, tenant_b, b_item, "edit", &owner_b).await,
            ),
            (
                "owner of A deletes B's item",
                may(app, tenant_b, b_item, "delete", &owner_b).await,
            ),
            ("owner of A moderates B", owner_b.can("administer comments")),
            (
                "owner of A manages B's members",
                owner_b.can("administer site members"),
            ),
            (
                "owner of A bypasses group rules on B",
                owner_b.can("bypass group access"),
            ),
            (
                "owner of A edits any content outside a site",
                owner_site.can("edit any content"),
            ),
            (
                "owner of A moderates outside a site",
                owner_site.can("administer comments"),
            ),
        ] {
            if held {
                failures.push(format!("held: {what}"));
            }
        }
        if owner_b.roles().iter().any(|r| r == site_roles::OWNER) {
            failures.push(format!("A's owner role read on B: {:?}", owner_b.roles()));
        }

        let author_a = context_on(app, Some(tenant_a), &author).await;
        if !may(app, tenant_a, a_own, "edit", &author_a).await {
            failures.push("an author cannot edit their own item on A".into());
        }
        if may(app, tenant_a, a_item, "edit", &author_a).await {
            failures.push("an author edits another author's item on A".into());
        }
        if may(app, tenant_a, a_item, "delete", &author_a).await {
            failures.push("an author deletes another author's item on A".into());
        }

        let moderator_a = context_on(app, Some(tenant_a), &moderator).await;
        let moderator_b = context_on(app, Some(tenant_b), &moderator).await;
        if !moderator_a.can("administer comments") {
            failures.push("A's moderator cannot moderate A".into());
        }
        if moderator_b.can("administer comments") {
            failures.push("A's moderator moderates B".into());
        }

        // Over HTTP, signed in on each site's own host: A's owner opens A's
        // edit form and the comment queue there, and neither on B.
        let on_a = login_as(app, &host_a, &owner.name).await;
        let on_b = login_as(app, &host_b, &owner.name).await;
        let (status, _) = send(
            app,
            &host_a,
            &on_a,
            Method::GET,
            &format!("/item/{a_item}/edit"),
            None,
        )
        .await;
        if status != StatusCode::OK {
            failures.push(format!("owner's edit form on A answered {status}"));
        }
        let (status, body) = send(
            app,
            &host_b,
            &on_b,
            Method::GET,
            &format!("/item/{b_item}/edit"),
            None,
        )
        .await;
        if status == StatusCode::OK || body.contains("bg4i B item") {
            failures.push(format!("A's owner opened B's edit form: {status}"));
        }
        let (status, _) = send(
            app,
            &host_a,
            &on_a,
            Method::GET,
            "/admin/content/comments",
            None,
        )
        .await;
        if status != StatusCode::OK {
            failures.push(format!("owner's comment queue on A answered {status}"));
        }
        let (status, _) = send(
            app,
            &host_b,
            &on_b,
            Method::GET,
            "/admin/content/comments",
            None,
        )
        .await;
        if status == StatusCode::OK {
            failures.push("A's owner opened B's comment queue".into());
        }

        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// A role a site defines itself grants its permissions on that site alone,
/// is invisible to every other site, and never holds a network only
/// permission: refused when granted, and dropped when read even if a row
/// says otherwise. A site role is never assigned network wide, nor on
/// another site.
#[test]
fn a_sites_own_role_is_its_own_and_never_a_network_role() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        // Made before the sites, so removed after their items.
        let editor = account(app, "editor").await;
        let writer = account(app, "writer").await;
        let (_host_a, tenant_a) = seed_site(app, "bg4i-ea", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4i-eb", admin).await;
        let machine_a = machine_name_of(app, tenant_a).await;
        let machine_b = machine_name_of(app, tenant_b).await;
        // An author of B's own (an account belongs to one site, so not the editor).
        let author_b = account(app, "authorb").await;
        member_of(app, tenant_b, &author_b, &[site_roles::AUTHOR]).await;

        let role = site_roles::add_role(&app.db, &machine_a, "editor", &["edit any content"])
            .await
            .expect("A adds its own editor role");
        member_of(app, tenant_a, &editor, &["editor"]).await;
        member_of(app, tenant_a, &writer, &[site_roles::AUTHOR]).await;
        let a_item = item_on(app, tenant_a, "bg4i editor A", writer.id, json!({}))
            .await
            .expect("A's item");
        let b_item = item_on(app, tenant_b, "bg4i editor B", admin, json!({}))
            .await
            .expect("B's item");

        let mut failures = Vec::new();
        let on_a = context_on(app, Some(tenant_a), &editor).await;
        let on_b = context_on(app, Some(tenant_b), &editor).await;
        if !may(app, tenant_a, a_item, "edit", &on_a).await {
            failures.push("A's editor cannot edit on A".to_string());
        }
        if !on_a.roles().iter().any(|r| r == "editor") {
            failures.push(format!(
                "the editor role is not read on A: {:?}",
                on_a.roles()
            ));
        }
        if may(app, tenant_b, b_item, "edit", &on_b).await {
            failures.push("A's editor edits B's item".into());
        }
        if on_b.roles().iter().any(|r| r == "editor") {
            failures.push(format!("A's editor role read on B: {:?}", on_b.roles()));
        }
        // Invisible to B: not listed there, and not assignable there.
        let b_roles = site_roles::list_roles(&app.db, tenant_b)
            .await
            .expect("B's roles");
        if b_roles.iter().any(|r| r == "editor") {
            failures.push(format!("B lists A's role: {b_roles:?}"));
        }
        if site_roles::add_member(&app.db, &machine_b, &editor.name, &["editor"])
            .await
            .is_ok()
        {
            failures.push("B assigned A's editor role".into());
        }
        // Not a network role either.
        let network = trovato_kernel::models::Role::list(&app.db)
            .await
            .expect("network roles");
        if network.iter().any(|r| r.id == role) {
            failures.push("A's role is listed among the network's".into());
        }
        // Never assigned network wide, nor on another site, whatever writes the row.
        if trovato_kernel::models::Role::assign_to_user(&app.db, writer.id, role)
            .await
            .is_ok()
        {
            failures.push("A's role was assigned network wide".into());
        }
        if sqlx::query(
            "INSERT INTO user_tenant_role (user_id, tenant_id, role_id) VALUES ($1, $2, $3)",
        )
        .bind(editor.id)
        .bind(tenant_b)
        .bind(role)
        .execute(&app.db)
        .await
        .is_ok()
        {
            failures.push("A's role was assigned on B".into());
        }

        // Network only permissions: refused when granted ...
        for permission in [
            "administer site",
            "administer text formats",
            "use full_html",
            "administer themes",
            "administer users",
            "administer access rules",
        ] {
            if site_roles::add_role(&app.db, &machine_a, "editor", &[permission])
                .await
                .is_ok()
            {
                failures.push(format!("a site role was granted {permission}"));
            }
        }
        // ... its own stages' are not among them since BG57s9 ...
        if site_roles::add_role(&app.db, &machine_a, "stage_reader", &["use stages"])
            .await
            .is_err()
        {
            failures.push("a site role was refused use stages".into());
        }
        // ... and dropped when read, even when a row grants one.
        for permission in ["administer site", "use full_html", "administer users"] {
            sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
                .bind(role)
                .bind(permission)
                .execute(&app.db)
                .await
                .expect("grant behind the service's back");
        }
        app.state.permissions().invalidate_all();
        let on_a = context_on(app, Some(tenant_a), &editor).await;
        for permission in ["administer site", "use full_html", "administer users"] {
            if on_a.has_permission(permission) {
                failures.push(format!("a site role holds {permission} on its site"));
            }
        }
        assert!(!on_a.is_admin());

        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// A site assigns its own roles and nothing else, and nothing that writes
/// network roles can reach one of a site's: a network role is never
/// assigned on a site (by the service or by a raw row), a member holds at
/// least one role, a site role never takes over a network role holding its
/// storage name, a config import naming a site role's id is refused before
/// it moves anything, a permission of the network's (`run cron`) is never a
/// site permission, and the uncached permission loader reads the
/// same site assignments as the cached one.
#[test]
fn a_site_assigns_only_its_own_roles_and_keeps_the_networks() {
    run_test(async {
        use trovato_kernel::config_storage::ConfigEntity;
        use trovato_kernel::models::Role;

        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let writer = account(app, "nwriter").await;
        let (_host_a, tenant_a) = seed_site(app, "bg4i-na", admin).await;
        let machine_a = machine_name_of(app, tenant_a).await;
        member_of(app, tenant_a, &writer, &[site_roles::AUTHOR]).await;

        // Two network roles: one named like a network role, one holding the
        // storage name A's `editor` would take.
        let suffix = &Uuid::now_v7().simple().to_string()[20..];
        let network = Role::create(&app.db, &format!("bg4i_net_{suffix}"))
            .await
            .expect("a network role");
        let squatter = Role::create(&app.db, &format!("editor@{tenant_a}"))
            .await
            .expect("a network role holding A's storage name");
        Role::add_permission(&app.db, network.id, "access content")
            .await
            .expect("grant the network role");
        for id in [network.id, squatter.id] {
            let db = app.db.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM roles WHERE id = $1")
                    .bind(id)
                    .execute(&db)
                    .await;
            });
        }

        let mut failures = Vec::new();
        // A network role is never assigned on a site.
        if site_roles::add_member(&app.db, &machine_a, &writer.name, &[&network.name])
            .await
            .is_ok()
        {
            failures.push("a network role was assigned on A by name".to_string());
        }
        if sqlx::query(
            "INSERT INTO user_tenant_role (user_id, tenant_id, role_id) VALUES ($1, $2, $3)",
        )
        .bind(writer.id)
        .bind(tenant_a)
        .bind(network.id)
        .execute(&app.db)
        .await
        .is_ok()
        {
            failures.push("a raw row assigned a network role on A".into());
        }
        if site_roles::add_member(&app.db, &machine_a, &writer.name, &[])
            .await
            .is_ok()
        {
            failures.push("a member was added holding no role".into());
        }

        // A site role never takes over the network role holding its name.
        if site_roles::add_role(&app.db, &machine_a, "editor", &["edit any content"])
            .await
            .is_ok()
        {
            failures.push("A's editor was created over a network role".into());
        }
        let squatter_grants = Role::get_permissions(&app.db, squatter.id)
            .await
            .expect("the network role's grants");
        if !squatter_grants.is_empty() {
            failures.push(format!("the network role gained {squatter_grants:?}"));
        }
        let squatter_tenant: Option<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM roles WHERE id = $1")
                .bind(squatter.id)
                .fetch_one(&app.db)
                .await
                .expect("the network role");
        if squatter_tenant.is_some() {
            failures.push("the network role became A's".into());
        }

        // A permission of the network's is never a site permission.
        if site_roles::add_role(&app.db, &machine_a, site_roles::AUTHOR, &["run cron"])
            .await
            .is_ok()
        {
            failures.push("a site role was granted run cron".into());
        }

        // A config import naming a site role's id moves nothing onto it.
        let author_id: Uuid =
            sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id = $1 AND machine_name = $2")
                .bind(tenant_a)
                .bind(site_roles::AUTHOR)
                .fetch_one(&app.db)
                .await
                .expect("A's author role");
        let types = async || -> std::collections::HashSet<String> {
            sqlx::query_scalar("SELECT type FROM item_type UNION SELECT type FROM site_item_type")
                .fetch_all(&app.db)
                .await
                .expect("the content types")
                .into_iter()
                .collect()
        };
        let types_before = types().await;
        let mut author_before = Role::get_permissions(&app.db, author_id)
            .await
            .expect("A's author grants");
        let mut imported: Role = sqlx::query_as("SELECT * FROM roles WHERE id = $1")
            .bind(author_id)
            .fetch_one(&app.db)
            .await
            .expect("A's author row");
        imported.name.clone_from(&network.name);
        if app
            .state
            .config_storage()
            .save(&ConfigEntity::Role(imported))
            .await
            .is_ok()
        {
            failures.push("a config import saved over A's author role".into());
        }
        let mut author_after = Role::get_permissions(&app.db, author_id)
            .await
            .expect("A's author grants");
        // Every author role gains and loses the grants of a type that another test, or
        // the other copy of this target, makes or removes meanwhile: those are not
        // this import's doing.
        let types_after = types().await;
        let of_a_type_that_stayed = |grant: &String| {
            grant
                .strip_prefix("create ")
                .and_then(|rest| rest.strip_suffix(" content"))
                .is_none_or(|t| types_before.contains(t) && types_after.contains(t))
        };
        author_before.retain(of_a_type_that_stayed);
        author_after.retain(of_a_type_that_stayed);
        // The grants table has no order; the check is that the set is unchanged.
        author_before.sort();
        author_after.sort();
        if author_after != author_before {
            failures.push(format!(
                "A's author grants changed: {author_before:?} to {author_after:?}"
            ));
        }
        let network_grants = Role::get_permissions(&app.db, network.id)
            .await
            .expect("the network role's grants");
        if network_grants != ["access content"] {
            failures.push(format!(
                "the network role lost its grants: {network_grants:?}"
            ));
        }

        // The uncached loader reads what the cached one does, on A.
        app.state.permissions().invalidate_all();
        let (cached, uncached) = tenant_scope::scope(scope_of(tenant_a), async {
            let cached = app
                .state
                .permissions()
                .user_permissions(&writer)
                .await
                .expect("cached permissions");
            let uncached = app
                .state
                .permissions()
                .load_user_permissions(&writer)
                .await
                .expect("uncached permissions");
            (cached, uncached)
        })
        .await;
        if !uncached.contains("create page content") || cached != uncached {
            failures.push(format!(
                "the loaders disagree on A: cached {cached:?}, uncached {uncached:?}"
            ));
        }

        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// A group type on A whose insider role maps to the site role `author`
/// admits A's authors (an author of A, read on A) and not B's (an author of
/// B, read on A, a member of the same group); A's owner bypasses group rules
/// on A and not on B.
#[test]
fn group_roles_and_bypass_read_the_viewers_roles_on_the_current_site() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let name = group_type_name(app, "role");
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let owner = account(app, "gowner").await;
        let (_host_a, tenant_a) = seed_site(app, "bg4i-ga", owner.id).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4i-gb", admin).await;
        let a_author = account(app, "gaauthor").await;
        let b_author = account(app, "gbauthor").await;
        member_of(app, tenant_a, &a_author, &[site_roles::AUTHOR]).await;
        member_of(app, tenant_b, &b_author, &[site_roles::AUTHOR]).await;

        // A private type on each site; A's lets the members who are the
        // site's authors see.
        let groups = app.state.groups();
        let mut a_type = group_type_named(&name, GroupVisibility::Private);
        a_type.roles = vec![GroupRole {
            name: "reader".into(),
            label: "reader".into(),
            scope: RoleScope::Insider,
            site_roles: vec![site_roles::AUTHOR.to_string()],
            admin: false,
            permissions: vec!["view group".into(), "view content".into()],
        }];
        tenant_scope::scope(scope_of(tenant_a), groups.save_type(&a_type))
            .await
            .expect("A's type");
        let mut b_type = group_type_named(&name, GroupVisibility::Private);
        b_type.roles.clear();
        tenant_scope::scope(scope_of(tenant_b), groups.save_type(&b_type))
            .await
            .expect("B's type");
        let group_a = group_on(app, tenant_a, &name, "bg4i group A").await;
        let group_b = group_on(app, tenant_b, &name, "bg4i group B").await;
        let item_a = item_on(app, tenant_a, "bg4i grouped A", admin, json!({}))
            .await
            .expect("A's item");
        let item_b = item_on(app, tenant_b, "bg4i grouped B", admin, json!({}))
            .await
            .expect("B's item");
        tenant_scope::scope(scope_of(tenant_a), groups.add_content(group_a, item_a))
            .await
            .expect("A's item in A's group");
        tenant_scope::scope(scope_of(tenant_b), groups.add_content(group_b, item_b))
            .await
            .expect("B's item in B's group");

        // A's author is a member of A's group and holds the insider role that
        // lets them see; B's author is B's account, which cannot join A's group.
        for user in [&a_author] {
            tenant_scope::scope(
                scope_of(tenant_a),
                groups.add_member(group_a, user.id, MemberState::Active),
            )
            .await
            .expect("join A's group");
        }

        let mut failures = Vec::new();
        let a_author_on_a = context_on(app, Some(tenant_a), &a_author).await;
        let b_author_on_a = context_on(app, Some(tenant_a), &b_author).await;
        if !may(app, tenant_a, item_a, "view", &a_author_on_a).await {
            failures.push("A's type does not admit A's author".to_string());
        }
        if may(app, tenant_a, item_a, "view", &b_author_on_a).await {
            failures.push("A's type admits B's author".into());
        }
        let owner_on_a = context_on(app, Some(tenant_a), &owner).await;
        let owner_on_b = context_on(app, Some(tenant_b), &owner).await;
        if !may(app, tenant_a, item_a, "view", &owner_on_a).await {
            failures.push("A's owner does not bypass group rules on A".into());
        }
        if may(app, tenant_b, item_b, "view", &owner_on_b).await {
            failures.push("A's owner bypasses group rules on B".into());
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// Membership reveals nothing about the network's accounts: adding an
/// unknown name and a known non member's name give the same answer from
/// the same statements, a site's member list holds its own members only, and
/// a site role never lists or searches the network's accounts, even when a
/// row grants it the permission that would.
#[test]
fn membership_never_reveals_the_networks_accounts() {
    // The add's answer with the normalised text of every statement it ran, in
    // order. Nested here, not a helper of the file, so the flake gate selects
    // this test and not every test of the target.
    async fn statements_of_add(
        app: &TestApp,
        machine: &str,
        name: &str,
        roles: &[&str],
    ) -> (Result<(), String>, Vec<String>) {
        use std::sync::Arc;
        use trovato_kernel::telemetry::{RequestProfile, profile};
        let profile = Arc::new(RequestProfile::new(None, true));
        let answer = profile::scope(
            profile.clone(),
            site_roles::add_member(&app.db, machine, name, roles),
        )
        .await
        .map_err(|e| e.to_string());
        (answer, profile.snapshot().statements)
    }
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let owner = account(app, "mowner").await;
        let (host_a, tenant_a) = seed_site(app, "bg4i-ma", owner.id).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4i-mb", admin).await;
        let machine_a = machine_name_of(app, tenant_a).await;
        let b_member = account(app, "bmember").await;
        member_of(app, tenant_b, &b_member, &[site_roles::AUTHOR]).await;
        let stranger = account(app, "stranger").await;

        let mut failures = Vec::new();
        // The same answer, from the same work: each statement the add runs
        // for a known name, it runs for an unknown one, in the same order.
        // The statements are counted, not timed: a clock comparison of two
        // paths that do the same work measures the machine, not the product.
        count_statements();
        for round in 0..5 {
            // An account of A, which the add resolves and writes rows for.
            let someone = account(app, &format!("known{round}")).await;
            app.put_account_on_tenant(someone.id, tenant_a).await;
            let (a, known) =
                statements_of_add(app, &machine_a, &someone.name, &[site_roles::AUTHOR]).await;
            let nobody = format!("bg4i_nobody_{}", Uuid::now_v7().simple());
            let (b, unknown) =
                statements_of_add(app, &machine_a, &nobody, &[site_roles::AUTHOR]).await;
            // The paths differ in what they write: the known account
            // holds the role (the unknown name has no account to hold one).
            let held: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM user_tenant_role WHERE user_id = $1 AND tenant_id = $2",
            )
            .bind(someone.id)
            .bind(tenant_a)
            .fetch_one(&app.db)
            .await
            .expect("count the known account's roles");
            if held != 1 {
                failures.push(format!("the known account holds {held} roles, not 1"));
            }
            if format!("{a:?}") != format!("{b:?}") {
                failures.push(format!("known {a:?} and unknown {b:?} answer differently"));
            }
            if known.is_empty() {
                failures.push("the add ran no statements: nothing was observed".into());
            }
            if known != unknown {
                failures.push(format!(
                    "a known name ran {known:#?}, an unknown one {unknown:#?}"
                ));
            }
        }

        // The comparison tells different work apart: an add refused before it
        // looks at any account runs fewer statements than one that resolves a name.
        let (_, resolved) =
            statements_of_add(app, &machine_a, "bg4i_nobody", &[site_roles::AUTHOR]).await;
        let (refused, early) =
            statements_of_add(app, &machine_a, "bg4i_nobody", &["no_such_role"]).await;
        if refused.is_ok() || resolved == early || resolved.len() <= early.len() {
            failures.push("the statement comparison cannot tell different work apart".into());
        }

        // A's members are A's: never B's member, never a stranger.
        let members = site_roles::list_members(&app.db, tenant_a)
            .await
            .expect("A's members");
        for (who, user) in [("B's member", &b_member), ("a stranger", &stranger)] {
            if members
                .iter()
                .any(|m| m.user_id == user.id || m.mail == user.mail)
            {
                failures.push(format!("A lists {who}"));
            }
        }
        if !members
            .iter()
            .any(|m| m.user_id == owner.id && m.roles == vec![site_roles::OWNER.to_string()])
        {
            failures.push(format!("A's owner is not listed as its owner: {members:?}"));
        }

        // Deleting an account takes its roles on every site with it.
        let leaving = account(app, "leaving").await;
        app.put_account_on_tenant(leaving.id, tenant_a).await;
        site_roles::add_member(&app.db, &machine_a, &leaving.name, &[site_roles::AUTHOR])
            .await
            .expect("add the leaving member");
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(leaving.id)
            .execute(&app.db)
            .await
            .expect("delete the account");
        let left: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM user_tenant_role WHERE user_id = $1")
                .bind(leaving.id)
                .fetch_one(&app.db)
                .await
                .expect("count the deleted account's roles");
        if left != 0 {
            failures.push(format!("a deleted account kept {left} site roles"));
        }

        // The network's accounts stay the network's on A's host, whose People
        // list is of A's accounts only,
        // even when A's owner role is given the permission behind the
        // service's back.
        let owner_role: Uuid = sqlx::query_scalar(
            "SELECT id FROM roles WHERE tenant_id = $1 AND machine_name = 'owner'",
        )
        .bind(tenant_a)
        .fetch_one(&app.db)
        .await
        .expect("A's owner role");
        for permission in ["administer users", "access user profiles"] {
            sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
                .bind(owner_role)
                .bind(permission)
                .execute(&app.db)
                .await
                .expect("grant behind the service's back");
        }
        app.state.permissions().invalidate_all();
        let cookies = login_as(app, &host_a, &owner.name).await;
        for path in [
            "/admin/people".to_string(),
            format!("/admin/people?q={}", stranger.name),
            format!("/user/{}", stranger.id),
        ] {
            let (status, body) = send(app, &host_a, &cookies, Method::GET, &path, None).await;
            // The owner's own People list is open to them (BG138): it lists
            // A's accounts, and a search for the stranger finds nobody. It
            // shows the words searched for in its filter, so the stranger is
            // looked for by the address.
            let people = path.starts_with("/admin/people");
            if (status == StatusCode::OK) != people
                || body.contains(&stranger.mail)
                || body.contains(&stranger.id.to_string())
                || (!people && body.contains(&stranger.name))
            {
                failures.push(format!("A's owner read {path}: {status}"));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// Wait until this server's domain directory holds `tenant` as `disabled`
/// (or not), which the generation bump of `site_roles::set_enabled` brings
/// within a poll.
async fn wait_for_disabled(app: &TestApp, tenant: Uuid, disabled: bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().is_disabled(tenant) != disabled {
        assert!(
            std::time::Instant::now() < deadline,
            "{tenant} never became disabled = {disabled}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A disabled site answers 503 "not available" (never 410) to anonymous
/// visitors on every path and to signed in non members, while its own
/// owner signs in and reads its content, until their account is blocked;
/// other sites and the network host
/// are untouched; enabling it again restores everything, with no restart.
#[test]
fn a_disabled_site_answers_503_to_all_but_its_members() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let owner = account(app, "downer").await;
        let stranger = account(app, "dstranger").await;
        let (host_a, tenant_a) = seed_site(app, "bg4i-da", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4i-db", owner.id).await;
        let machine_b = machine_name_of(app, tenant_b).await;
        let item_b = item_on(app, tenant_b, "bg4i disabled B", owner.id, json!({}))
            .await
            .expect("B's item");
        let item_a = item_on(app, tenant_a, "bg4i enabled A", admin, json!({}))
            .await
            .expect("A's item");
        let stranger_cookies = login_as(app, &host_b, &stranger.name).await;
        let reenable = (app.db.clone(), machine_b.clone());
        defer_cleanup(move || async move {
            let _ = site_roles::set_enabled(&reenable.0, &reenable.1, true).await;
        });

        assert!(
            site_roles::set_enabled(&app.db, &machine_b, false)
                .await
                .expect("disable B")
        );
        // The service's generation bump reaches this server, as it reaches
        // every other one: no reload by hand.
        wait_for_disabled(app, tenant_b, true).await;

        let paths = [
            "/".to_string(),
            format!("/item/{item_b}"),
            format!("/item/{item_b}/edit"),
            "/rss.xml".to_string(),
            "/sitemap.xml".to_string(),
            "/search?q=disabled".to_string(),
            "/api/v1/search?q=disabled".to_string(),
            "/user/register".to_string(),
            "/user/password".to_string(),
            "/admin".to_string(),
            "/admin/content".to_string(),
            "/no/such/path".to_string(),
            "/files/nothing.txt".to_string(),
        ];
        let mut failures = Vec::new();
        for path in &paths {
            for (who, cookies) in [
                ("anonymous", ""),
                ("a non member", stranger_cookies.as_str()),
            ] {
                let response = app
                    .request_with_cookies(
                        Request::get(path.as_str())
                            .header(header::HOST, &host_b)
                            .body(Body::empty())
                            .unwrap(),
                        cookies,
                    )
                    .await;
                let status = response.status();
                let body = text_of(response).await;
                if status != StatusCode::SERVICE_UNAVAILABLE
                    || !body.contains("not available")
                    || body.contains("bg4i disabled B")
                {
                    failures.push(format!("{who} on {path}: {status}"));
                }
            }
        }

        // B's owner signs in on B's own host and reads B's content.
        let owner_cookies = login_as(app, &host_b, &owner.name).await;
        let (status, body) = send(
            app,
            &host_b,
            &owner_cookies,
            Method::GET,
            &format!("/item/{item_b}"),
            None,
        )
        .await;
        if status != StatusCode::OK || !body.contains("bg4i disabled B") {
            failures.push(format!("B's owner could not read B's item: {status}"));
        }
        // A and the network host are untouched.
        let (status, _) = send(
            app,
            &host_a,
            "",
            Method::GET,
            &format!("/item/{item_a}"),
            None,
        )
        .await;
        if status != StatusCode::OK {
            failures.push(format!("A answered {status} while B was disabled"));
        }
        let (status, _) = send(app, NETWORK_HOST, "", Method::GET, "/", None).await;
        if status == StatusCode::SERVICE_UNAVAILABLE {
            failures.push("the network host answered 503".into());
        }

        // A member blocked since signing in is no one: refused like anyone,
        // on the session they already hold.
        sqlx::query("UPDATE users SET status = 0 WHERE id = $1")
            .bind(owner.id)
            .execute(&app.db)
            .await
            .expect("block B's owner");
        app.state.users().invalidate(owner.id);
        let (status, body) = send(
            app,
            &host_b,
            &owner_cookies,
            Method::GET,
            &format!("/item/{item_b}"),
            None,
        )
        .await;
        if status != StatusCode::SERVICE_UNAVAILABLE || body.contains("bg4i disabled B") {
            failures.push(format!("B's blocked owner read B's item: {status}"));
        }

        // Enabled again: everything is back for everyone.
        assert!(
            site_roles::set_enabled(&app.db, &machine_b, true)
                .await
                .expect("enable B")
        );
        wait_for_disabled(app, tenant_b, false).await;
        let (status, body) = send(
            app,
            &host_b,
            "",
            Method::GET,
            &format!("/item/{item_b}"),
            None,
        )
        .await;
        if status != StatusCode::OK || !body.contains("bg4i disabled B") {
            failures.push(format!(
                "re-enabled B answered {status} to an anonymous visitor"
            ));
        }
        let (status, _) = send(app, &host_b, &stranger_cookies, Method::GET, "/", None).await;
        if status == StatusCode::SERVICE_UNAVAILABLE {
            failures.push("re-enabled B still refused a non member".into());
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

// =============================================================================
// Part 9 (BG4l): a site's own item types, gathers and text formats
// =============================================================================

use trovato_kernel::content::CreateContentTypeError;
use trovato_kernel::content::text_format::{self, FilterKind, TextFormat};

/// A machine name no other run uses, at most 32 bytes (an item type's limit).
fn bg4l_name(tag: &str) -> String {
    format!("bg4l_{tag}_{}", short_suffix())
}

fn field_json(name: &str) -> serde_json::Value {
    json!({ "fields": [{
        "field_name": name,
        "field_type": { "Text": { "max_length": null } },
        "label": name,
        "required": false,
        "cardinality": 1,
    }] })
}

/// Put a type of the network's in place for the test, and remove it after.
async fn network_type(app: &TestApp, name: &str, field: &str) {
    app.state
        .content_types()
        .replace(name, "BG4l network type", None, field_json(field))
        .await
        .expect("create the network type");
    let (db, registry, name) = (
        app.db.clone(),
        app.state.content_types().clone(),
        name.to_string(),
    );
    defer_cleanup(move || async move {
        // Items of the type first: a type that items use is not deleted.
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&name)
            .execute(&db)
            .await;
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&name)
            .execute(&db)
            .await;
        registry.invalidate(&name);
    });
}

/// `name` created as `tenant`'s own type.
async fn own_type(app: &TestApp, tenant: Uuid, name: &str, field: &str) {
    tenant_scope::scope(
        scope_of(tenant),
        app.state
            .content_types()
            .create(name, "BG4l site type", None, field_json(field)),
    )
    .await
    .expect("create the site's own type");
}

/// An item of `item_type` on `tenant`'s site.
async fn typed_item_on(
    app: &TestApp,
    tenant: Uuid,
    item_type: &str,
    author: Uuid,
) -> Result<Uuid, String> {
    let author = app.account_on(tenant, author).await;
    tenant_scope::scope(scope_of(tenant), async {
        app.state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.to_string(),
                    title: "bg4l item".to_string(),
                    author_id: author,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("bg4l".to_string()),
                },
                &admin_context(),
            )
            .await
            .map(|item| item.id)
            .map_err(|e| format!("{e:#}"))
    })
    .await
}

async fn has_type(app: &TestApp, tenant: Option<Uuid>, name: &str) -> bool {
    let lookup = async { app.state.content_types().get(name).is_some() };
    match tenant {
        Some(tenant) => tenant_scope::scope(scope_of(tenant), lookup).await,
        None => lookup.await,
    }
}

/// A type one site creates is unknown on another site and outside any: the
/// registry, the listing, the item write and the admin screens all answer as
/// for a missing type; the owning site's own role administers it.
#[test]
fn a_sites_own_item_type_is_unknown_on_another_site() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4l-ua", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4l-ub", admin).await;
        let name = bg4l_name("only_a");
        own_type(app, tenant_a, &name, "a_field").await;

        assert!(has_type(app, Some(tenant_a), &name).await, "A has its type");
        assert!(
            !has_type(app, Some(tenant_b), &name).await,
            "B has A's type"
        );
        assert!(
            !has_type(app, None, &name).await,
            "the network has A's type"
        );
        for (tenant, expected) in [(tenant_a, true), (tenant_b, false), (Uuid::nil(), false)] {
            let listed = tenant_scope::scope(scope_of(tenant), async {
                app.state
                    .content_types()
                    .list()
                    .iter()
                    .any(|t| t.machine_name == name)
            })
            .await;
            assert_eq!(listed, expected, "listing on {tenant}");
        }
        // The database answer agrees with the cache's.
        let on_b = tenant_scope::scope(scope_of(tenant_b), async {
            trovato_kernel::models::ItemType::find_by_type(&app.db, &name).await
        })
        .await
        .expect("find on B");
        assert!(on_b.is_none(), "B's database lookup finds A's type");

        // An item of the type: A's write works, B's is refused as a missing type.
        assert!(typed_item_on(app, tenant_a, &name, admin).await.is_ok());
        assert!(typed_item_on(app, tenant_b, &name, admin).await.is_err());
        let forced = tenant_scope::scope(scope_of(tenant_b), async {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, tenant_id, stage_id) \
                 VALUES ($1, $2, 'x', $3, 1, 1, 1, $4, $5)",
            )
            .bind(Uuid::now_v7())
            .bind(&name)
            .bind(admin)
            .bind(tenant_b)
            .bind(LIVE_STAGE_ID)
            .execute(&app.db)
            .await
        })
        .await;
        assert!(forced.is_err(), "the database stored B's item of A's type");

        // The admin screens: A's owner administers A's type; nobody sees it on B.
        let owner = account(app, "tyowner").await;
        let author = account(app, "tyauthor").await;
        member_of(app, tenant_a, &owner, &[site_roles::OWNER]).await;
        member_of(app, tenant_a, &author, &[site_roles::AUTHOR]).await;
        let owner_a = login_as(app, &host_a, &owner.name).await;
        let author_a = login_as(app, &host_a, &author.name).await;
        let fields = format!("/admin/structure/types/{name}/fields");
        assert_eq!(
            raw_get(app, &host_a, &owner_a, "/admin/structure/types")
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            raw_get(app, &host_a, &owner_a, &fields).await.0,
            StatusCode::OK
        );
        assert_eq!(
            raw_get(app, &host_a, &author_a, "/admin/structure/types")
                .await
                .0,
            StatusCode::FORBIDDEN,
            "an author administers no types"
        );
        // A network administrator on B: the type is not there.
        let (_, admin_b) = admin_on(app, &host_b).await;
        assert_eq!(
            raw_get(app, &host_b, &admin_b, &fields).await.0,
            StatusCode::NOT_FOUND
        );
        // A's owner holds nothing on B.
        let owner_on_b = login_as(app, &host_b, &owner.name).await;
        assert_eq!(
            raw_get(app, &host_b, &owner_on_b, "/admin/structure/types")
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    });
}

/// Two sites each own a type of one machine name with different fields; a
/// site's field edit stays on its site; a type shipped later under the name
/// leaves both as they are, and a name a site reads is not free to create.
#[test]
fn two_sites_may_each_own_an_item_type_of_one_name_whatever_is_shipped_under_it() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4l-sa", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4l-sb", admin).await;
        let name = bg4l_name("same");
        own_type(app, tenant_a, &name, "a_field").await;
        own_type(app, tenant_b, &name, "b_field").await;
        let fields_on = |tenant: Uuid| {
            let name = name.clone();
            async move {
                tenant_scope::scope(scope_of(tenant), async {
                    app.state
                        .content_types()
                        .get(&name)
                        .expect("the site's type")
                        .fields
                        .iter()
                        .map(|f| f.field_name.clone())
                        .collect::<Vec<_>>()
                })
                .await
            }
        };
        assert_eq!(fields_on(tenant_a).await, vec!["a_field".to_string()]);
        assert_eq!(fields_on(tenant_b).await, vec!["b_field".to_string()]);
        // A's edit never reaches B.
        tenant_scope::scope(
            scope_of(tenant_a),
            app.state
                .content_types()
                .add_field(&name, "a_more", "More", "text"),
        )
        .await
        .expect("A adds a field");
        assert_eq!(fields_on(tenant_a).await.len(), 2);
        assert_eq!(fields_on(tenant_b).await, vec!["b_field".to_string()]);
        // After a reload from the database the answers are the same.
        app.state
            .content_types()
            .reload_from_db()
            .await
            .expect("reload");
        assert_eq!(fields_on(tenant_a).await.len(), 2);
        assert_eq!(fields_on(tenant_b).await, vec!["b_field".to_string()]);

        // Nobody writes a second type of a name their site has: `page` is every
        // site's, and changing it is how a site makes it its own.
        let created = tenant_scope::scope(
            scope_of(tenant_a),
            app.state
                .content_types()
                .create("page", "Mine", None, json!({})),
        )
        .await;
        assert!(
            matches!(created, Err(CreateContentTypeError::AlreadyExists { .. })),
            "a site created a second page: {created:?}"
        );
        // A type shipped under a name sites have leaves theirs as they are, and
        // is what every other site reads.
        network_type(app, &name, "net_field").await;
        assert_eq!(fields_on(tenant_a).await.len(), 2);
        assert_eq!(fields_on(tenant_b).await, vec!["b_field".to_string()]);
        let (_host_c, tenant_c) = seed_site(app, "bg4l-sc", admin).await;
        assert_eq!(fields_on(tenant_c).await, vec!["net_field".to_string()]);
    });
}

/// A catalogue type works on every site; what a site changes is its own copy,
/// which it may delete again, and the shared row and every other site's stay
/// as they are.
#[test]
fn a_catalogue_item_type_serves_every_site_and_a_site_changes_its_own_copy() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4l-na", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4l-nb", admin).await;
        let name = bg4l_name("net");
        network_type(app, &name, "net_field").await;
        assert!(has_type(app, Some(tenant_a), &name).await);
        assert!(has_type(app, Some(tenant_b), &name).await);
        assert!(typed_item_on(app, tenant_a, &name, admin).await.is_ok());
        assert!(typed_item_on(app, tenant_b, &name, admin).await.is_ok());

        let registry = app.state.content_types();
        let fields = async |tenant: Uuid| {
            tenant_scope::scope(scope_of(tenant), async {
                registry.get(&name).expect("the type").fields.len()
            })
            .await
        };
        // A site without a copy has none to delete.
        let delete_on_a = async || {
            tenant_scope::scope(
                scope_of(tenant_a),
                trovato_kernel::models::ItemType::delete(&app.db, &name),
            )
            .await
        };
        assert!(
            !delete_on_a().await.expect("delete runs"),
            "a site deleted a catalogue type"
        );
        tenant_scope::scope(
            scope_of(tenant_a),
            registry.add_field(&name, "ours", "Ours", "text"),
        )
        .await
        .expect("A changes the type");
        assert_eq!(fields(tenant_a).await, 2, "A reads its copy");
        assert_eq!(fields(tenant_b).await, 1, "B reads the shipped type");
        let still = registry.get(&name).expect("the shared type");
        assert_eq!(still.label, "BG4l network type");
        assert_eq!(still.fields.len(), 1);

        let owner = account(app, "netowner").await;
        member_of(app, tenant_a, &owner, &[site_roles::OWNER]).await;
        let cookies = login_as(app, &host_a, &owner.name).await;
        for path in [
            format!("/admin/structure/types/{name}/fields"),
            format!("/admin/structure/types/{name}/edit"),
        ] {
            assert_eq!(
                raw_get(app, &host_a, &cookies, &path).await.0,
                StatusCode::OK,
                "{path}"
            );
        }
        // Items of the catalogue type stand in the way of deleting it, as before.
        let delete_used = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&name)
            .execute(&app.db)
            .await;
        assert!(delete_used.is_err(), "a type with items was deleted");
    });
}

/// A site's text format is its own and never unfiltered; its roles may hold
/// the format's permission, other sites' roles may not.
#[test]
fn a_sites_own_text_format_is_its_own_and_never_unfiltered() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4l-fa", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4l-fb", admin).await;
        let name = bg4l_name("fmt");
        let format = TextFormat {
            format: name.clone(),
            name: "A's format".to_string(),
            weight: 5,
            filter: FilterKind::Html,
            allowed_tags: vec!["p".to_string(), "em".to_string()],
            allowed_attributes: Default::default(),
            convert_newlines: false,
            convert_urls: false,
        };
        tenant_scope::scope(scope_of(tenant_a), async {
            assert!(text_format::validate(&format, None).is_empty());
            text_format::save(&app.db, &format).await.expect("save");
        })
        .await;
        text_format::changed(&app.db).await;
        let seen_name = name.clone();
        let seen = |tenant: Option<Uuid>| {
            let name = seen_name.clone();
            async move {
                let look = async { text_format::get(&name).is_some() };
                match tenant {
                    Some(t) => tenant_scope::scope(scope_of(t), look).await,
                    None => look.await,
                }
            }
        };
        assert!(seen(Some(tenant_a)).await, "A's format is on A");
        assert!(!seen(Some(tenant_b)).await, "A's format is on B");
        assert!(!seen(None).await, "A's format is on the network");

        // Never unfiltered, never a network name, whatever writes the row.
        let unfiltered = TextFormat {
            format: bg4l_name("raw"),
            filter: FilterKind::None,
            ..format.clone()
        };
        let problems = tenant_scope::scope(scope_of(tenant_a), async {
            text_format::validate(&unfiltered, None)
        })
        .await;
        assert!(
            problems.iter().any(|(field, _)| *field == "filter"),
            "{problems:?}"
        );
        let shadow = TextFormat {
            format: "filtered_html".to_string(),
            ..format.clone()
        };
        let problems = tenant_scope::scope(scope_of(tenant_a), async {
            text_format::validate(&shadow, None)
        })
        .await;
        assert!(
            problems.iter().any(|(field, _)| *field == "format"),
            "{problems:?}"
        );
        let raw = sqlx::query(
            "INSERT INTO site_text_format (tenant_id, format, name, filter, created, changed) \
             VALUES ($1, $2, 'raw', 'none', 1, 1)",
        )
        .bind(tenant_a)
        .bind(bg4l_name("rawdb"))
        .execute(&app.db)
        .await;
        assert!(
            raw.is_err(),
            "the database stored an unfiltered site format"
        );
        let raw = sqlx::query(
            "INSERT INTO site_text_format (tenant_id, format, name, filter, created, changed) \
             VALUES ($1, 'full_html', 'raw', 'html', 1, 1)",
        )
        .bind(tenant_a)
        .execute(&app.db)
        .await;
        assert!(
            raw.is_err(),
            "the database stored a site format named full_html"
        );

        // The format's permission is the site's roles' to hold, on that site only.
        let machine_a = machine_name_of(app, tenant_a).await;
        let machine_b = machine_name_of(app, tenant_b).await;
        let permission = format!("use {name}");
        site_roles::add_role(&app.db, &machine_a, "editors", &[permission.as_str()])
            .await
            .expect("A's role holds A's format permission");
        assert!(
            site_roles::add_role(&app.db, &machine_b, "editors", &[permission.as_str()])
                .await
                .is_err(),
            "B's role held A's format permission"
        );
        assert!(
            site_roles::add_role(&app.db, &machine_a, "bad", &["use full_html"])
                .await
                .is_err(),
            "a site role held use full_html"
        );

        // A site role never edits a network format; the owner edits its own.
        let owner = account(app, "fmtowner").await;
        member_of(app, tenant_a, &owner, &[site_roles::OWNER]).await;
        let cookies = login_as(app, &host_a, &owner.name).await;
        assert_eq!(
            raw_get(app, &host_a, &cookies, "/admin/config/formats")
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            raw_get(
                app,
                &host_a,
                &cookies,
                &format!("/admin/config/formats/{name}/edit")
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            raw_get(
                app,
                &host_a,
                &cookies,
                "/admin/config/formats/filtered_html/edit"
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        // The network's formats are untouched.
        let network = text_format::list_network(&app.db).await.expect("list");
        assert!(network.iter().all(|f| f.format != name));
        assert!(network.iter().any(|f| f.format == "filtered_html"));

        // Deleting the format removes the site's grant only.
        tenant_scope::scope(scope_of(tenant_a), text_format::delete(&app.db, &name))
            .await
            .expect("delete");
        text_format::changed(&app.db).await;
        assert!(!seen(Some(tenant_a)).await);
    });
}

/// Deleting a site deletes its own types and formats; the network's stay.
#[test]
fn deleting_a_site_removes_its_own_definitions() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host, tenant) = seed_site(app, "bg4l-del", admin).await;
        let type_name = bg4l_name("gone");
        own_type(app, tenant, &type_name, "f").await;
        let format = TextFormat {
            format: bg4l_name("gonef"),
            name: "Gone".to_string(),
            weight: 0,
            filter: FilterKind::Escape,
            allowed_tags: vec![],
            allowed_attributes: Default::default(),
            convert_newlines: false,
            convert_urls: false,
        };
        tenant_scope::scope(scope_of(tenant), text_format::save(&app.db, &format))
            .await
            .expect("save the site's format");
        sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(tenant)
            .execute(&app.db)
            .await
            .expect("delete the site");
        for table in ["site_item_type", "site_text_format"] {
            let left: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM {table} WHERE tenant_id = $1"
            )))
            .bind(tenant)
            .fetch_one(&app.db)
            .await
            .expect("count");
            assert_eq!(left, 0, "{table} kept the deleted site's rows");
        }
        let network_kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_type WHERE type IN ('page') AND type <> $1",
        )
        .bind(&type_name)
        .fetch_one(&app.db)
        .await
        .expect("count");
        assert_eq!(network_kept, 1, "the network's page type changed");
        app.state
            .content_types()
            .reload_from_db()
            .await
            .expect("reload");
        text_format::changed(&app.db).await;
        assert!(!has_type(app, Some(tenant), &type_name).await);
    });
}

/// A single site's definitions are the network's alone: nothing a site owns
/// shows outside a site scope, and the stored network rows are unchanged.
#[test]
fn a_single_site_sees_only_the_networks_definitions() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host, tenant) = seed_site(app, "bg4l-single", admin).await;
        let name = bg4l_name("single");
        own_type(app, tenant, &name, "f").await;
        let unscoped: Vec<String> = app
            .state
            .content_types()
            .list()
            .into_iter()
            .map(|t| t.machine_name)
            .collect();
        assert!(!unscoped.contains(&name));
        let stored = trovato_kernel::models::ItemType::list(&app.db)
            .await
            .expect("list");
        assert!(stored.iter().all(|t| t.type_name != name));
        let stored_formats = text_format::list(&app.db).await.expect("list");
        assert!(stored_formats.iter().any(|f| f.format == "filtered_html"));
        // The seeded owner role holds the site definition permissions; a
        // network role cannot be given them as a site permission elsewhere.
        for permission in [
            "administer site item types",
            "administer site gathers",
            "administer site text formats",
        ] {
            let held: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM role_permissions rp JOIN roles r ON r.id = rp.role_id \
                 WHERE r.tenant_id = $1 AND r.machine_name = 'owner' AND rp.permission = $2)",
            )
            .bind(tenant)
            .bind(permission)
            .fetch_one(&app.db)
            .await
            .expect("owner permission");
            assert!(held, "the owner role lacks {permission}");
        }
    });
}

/// A site role that edits a catalogue gather edits its own site's copy: the
/// catalogue's row, and what another site serves, stay as they were, and there is
/// nothing of the catalogue's a site can delete.
#[test]
fn a_site_role_edits_its_own_copy_of_a_shipped_gather() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4l-ga", admin).await;
        let (_, tenant_b) = seed_site(app, "bg4l-gb", admin).await;
        let id = bg4l_name("gshared");
        delete_gather_later(app, &id);
        let shared = listing_gather(&id, None, &format!("/bg4l-{}/feed", short_suffix()));
        let gathers = app.state.gather();
        gathers
            .ship_query(shared.clone())
            .await
            .expect("a shipped gather");

        let deleted = tenant_scope::scope(scope_of(tenant_a), gathers.delete_query(&id))
            .await
            .expect("delete runs");
        assert!(!deleted, "a site deleted a shipped gather");
        let mut mine = shared.clone();
        mine.label = "Changed by a site".to_string();
        tenant_scope::scope(scope_of(tenant_a), gathers.register_query(mine.clone()))
            .await
            .expect("the site's own copy");
        for (tenant, label) in [(tenant_a, &mine.label), (tenant_b, &shared.label)] {
            let served =
                tenant_scope::scope(scope_of(tenant), async { gathers.get_query(&id) }).await;
            assert_eq!(served.map(|q| q.label.clone()).as_ref(), Some(label));
        }
        let stored: String =
            sqlx::query_scalar("SELECT label FROM gather_query WHERE query_id = $1")
                .bind(&id)
                .fetch_one(&app.db)
                .await
                .expect("the shipped gather's row");
        assert_eq!(stored, shared.label);

        let owner = account(app, "gowner").await;
        member_of(app, tenant_a, &owner, &[site_roles::OWNER]).await;
        let cookies = login_as(app, &host_a, &owner.name).await;
        for path in [
            "/admin/gather".to_string(),
            format!("/admin/gather/{id}/edit"),
        ] {
            assert_eq!(
                raw_get(app, &host_a, &cookies, &path).await.0,
                StatusCode::OK,
                "{path}"
            );
        }
    });
}

/// A format named like a network permission never makes that permission a site
/// role's to hold, and a site's owner is offered the search weights of the types
/// the site has and of no other.
#[test]
fn a_site_format_named_like_a_network_permission_grants_nothing() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4l-pa", admin).await;
        let format = TextFormat {
            format: "ai".to_string(),
            name: "Named like a permission".to_string(),
            weight: 0,
            filter: FilterKind::Escape,
            allowed_tags: vec![],
            allowed_attributes: Default::default(),
            convert_newlines: false,
            convert_urls: false,
        };
        let problems = tenant_scope::scope(scope_of(tenant_a), async {
            text_format::validate(&format, None)
        })
        .await;
        assert!(
            problems.iter().any(|(field, _)| *field == "format"),
            "a site format named `ai` was accepted: {problems:?}"
        );
        // Even stored by hand, it is not granted by the kernel's `use ai`,
        // which a site may give its roles (B607).
        sqlx::query(
            "INSERT INTO site_text_format (tenant_id, format, name, filter, created, changed) \
             VALUES ($1, 'ai', 'x', 'escape', 1, 1)",
        )
        .bind(tenant_a)
        .execute(&app.db)
        .await
        .expect("store the format by hand");
        text_format::changed(&app.db).await;
        let machine = machine_name_of(app, tenant_a).await;
        site_roles::add_role(&app.db, &machine, "sneaky", &["use ai"])
            .await
            .expect("a site gives its own role `use ai`");
        let sneaky = account(app, "sneaky").await;
        member_of(app, tenant_a, &sneaky, &["sneaky"]).await;
        let held = tenant_scope::scope(scope_of(tenant_a), async {
            app.state
                .permissions()
                .load_user_permissions(&sneaky)
                .await
                .expect("the member's permissions")
        })
        .await;
        assert!(held.contains("use ai"), "{held:?}");
        let of_format = text_format::permission_for("ai").expect("a permission");
        assert!(
            !held.contains(of_format.as_str()),
            "`use ai` granted the format named `ai`: {held:?}"
        );
        sqlx::query("DELETE FROM site_text_format WHERE tenant_id = $1")
            .bind(tenant_a)
            .execute(&app.db)
            .await
            .expect("remove the hand stored format");
        text_format::changed(&app.db).await;

        // The search weights of a type the site has are its owner's to change
        // there (BG57 part S11); of one only the main site has they are not.
        let name = bg4l_name("srch");
        own_type(app, tenant_a, &name, "f").await;
        let others = bg4l_name("srchmain");
        let main = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        own_type(app, main, &others, "f").await;
        let (db, theirs) = (app.db.clone(), others.clone());
        defer_cleanup(move || async move {
            common::remove_type(&db, &theirs)
                .await
                .expect("remove the main site's type");
        });
        let owner = account(app, "srchowner").await;
        member_of(app, tenant_a, &owner, &[site_roles::OWNER]).await;
        let cookies = login_as(app, &host_a, &owner.name).await;
        for (name, expected) in [(&name, StatusCode::OK), (&others, StatusCode::NOT_FOUND)] {
            for page in ["search", "search/f/delete"] {
                let path = format!("/admin/structure/types/{name}/{page}");
                let (status, _) = raw_get(app, &host_a, &cookies, &path).await;
                assert_eq!(status, expected, "{path}");
            }
        }
    });
}

/// Search switches and a field weight saved on one site reindex and queue that
/// site's items of the type only: another site may own a type of the same name.
#[test]
fn a_reindex_of_a_site_type_leaves_another_sites_same_name_items_alone() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4l-ra", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4l-rb", admin).await;
        let name = bg4l_name("rix");
        own_type(app, tenant_a, &name, "f").await;
        own_type(app, tenant_b, &name, "f").await;
        let item_a = typed_item_on(app, tenant_a, &name, admin)
            .await
            .expect("A's item");
        let item_b = typed_item_on(app, tenant_b, &name, admin)
            .await
            .expect("B's item");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
                .bind(vec![item_a, item_b])
                .execute(&db)
                .await;
        });
        let queued = |id: Uuid| {
            let db = app.db.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM search_index_queue WHERE item_id = $1",
                )
                .bind(id)
                .fetch_one(&db)
                .await
                .expect("count the queue")
            }
        };
        sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
            .bind(vec![item_a, item_b])
            .execute(&app.db)
            .await
            .expect("clear the queue");

        tenant_scope::scope(scope_of(tenant_a), async {
            app.state
                .search()
                .reindex_own_type(&name)
                .await
                .expect("reindex on A");
        })
        .await;
        assert_eq!(queued(item_a).await, 1, "A's item was not queued");
        assert_eq!(queued(item_b).await, 0, "B's item was queued from A");

        // A format a site owns is known to a process that only loads it.
        let format = "bg4l_cli";
        sqlx::query(
            "INSERT INTO site_text_format (tenant_id, format, name, filter, created, changed) \
             VALUES ($1, $2, 'x', 'escape', 1, 1)",
        )
        .bind(tenant_a)
        .bind(format)
        .execute(&app.db)
        .await
        .expect("store the format");
        text_format::replace_site_owned(Default::default());
        assert!(!text_format::site_owns(tenant_a, format));
        text_format::reload(&app.db)
            .await
            .expect("load the formats");
        assert!(text_format::site_owns(tenant_a, format));
        sqlx::query("DELETE FROM site_text_format WHERE tenant_id = $1")
            .bind(tenant_a)
            .execute(&app.db)
            .await
            .expect("remove the format");
        text_format::changed(&app.db).await;

        // The database refuses a rename of a type that items use.
        let stranded =
            sqlx::query("UPDATE site_item_type SET type = $2 WHERE tenant_id = $1 AND type = $3")
                .bind(tenant_a)
                .bind(bg4l_name("moved"))
                .bind(&name)
                .execute(&app.db)
                .await;
        assert!(stranded.is_err(), "a used site type was renamed");
    });
}

/// `/` on `host`, anonymously: its status and page.
async fn front_page_on(app: &TestApp, host: &str) -> (StatusCode, String) {
    send(app, host, "", Method::GET, "/", None).await
}

#[test]
fn the_base_domain_apex_serves_the_network_front_page_once_added_to_the_default_site() {
    use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
    use trovato_kernel::services::tenant_service::add_domain;
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        // The apex is one hostname for every copy of this binary on the
        // database.
        common::hold_across_processes(&app.db, "tenant_isolation_test:base_domain_apex").await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg44-a", admin).await;
        let machine_a = machine_name_of(app, tenant_a).await;
        let title_a = format!("bg44 promoted on A {}", short_suffix());
        let item_a = item_on(app, tenant_a, &title_a, admin, json!({}))
            .await
            .expect("an item on A");
        sqlx::query("UPDATE item SET promote = 1 WHERE id = $1")
            .bind(item_a)
            .execute(&app.db)
            .await
            .expect("promote A's item");

        // The apex must be free, so the cleanup below removes only the row
        // this test adds.
        let (status, _) = front_page_on(app, BASE_DOMAIN).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "the apex before it is added");
        let taken: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tenant_domain WHERE hostname = $1)")
                .bind(BASE_DOMAIN)
                .fetch_one(&app.db)
                .await
                .expect("look for the apex");
        assert!(!taken, "the apex is already registered");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM tenant_domain WHERE hostname = $1")
                .bind(BASE_DOMAIN)
                .execute(&db)
                .await;
            trovato_kernel::cache::generation::bump(
                trovato_kernel::cache::generation::CacheKind::TenantDomains,
            );
        });
        add_domain(
            &app.db,
            "default",
            BASE_DOMAIN,
            Some(BASE_DOMAIN),
            Some(NETWORK_HOST),
        )
        .await
        .expect("the default site takes the apex");
        wait_for_route(app, BASE_DOMAIN, DEFAULT_TENANT_ID).await;

        let mut failures = Vec::new();
        // Another test may promote an item between the two reads (another
        // copy of this binary on the database, the flake gate's second lane,
        // does so often), so the pair is read again, a moment apart, until
        // it agrees or the tries run out.
        let mut pages = Vec::new();
        for _ in 0..50 {
            let network = front_page_on(app, NETWORK_HOST).await;
            let apex = front_page_on(app, BASE_DOMAIN).await;
            let agree = network == apex;
            pages = vec![network, apex];
            if agree {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        if pages[0].0 != StatusCode::OK || pages[0] != pages[1] {
            failures.push(format!(
                "the network host answered {} and the apex {}, with different pages: {}",
                pages[0].0,
                pages[1].0,
                pages[0].1 != pages[1].1
            ));
        }
        if pages[1].1.contains(&title_a) {
            failures.push("the apex listed site A's item".into());
        }
        let (status, body) = front_page_on(app, &host_a).await;
        if status != StatusCode::OK || !body.contains(&title_a) {
            failures.push(format!("A's own front page answered {status}"));
        }
        if let Some(address) = app.state.tenant_domains().address_of(DEFAULT_TENANT_ID) {
            failures.push(format!("the network's address became {address}"));
        }
        let (status, _) = front_page_on(app, &format!("bg44-nobody.{BASE_DOMAIN}")).await;
        if status != StatusCode::NOT_FOUND {
            failures.push(format!("an unknown host answered {status}"));
        }

        let custom = format!("bg44-{}.example", short_suffix());
        add_domain(
            &app.db,
            &machine_a,
            &custom,
            Some(BASE_DOMAIN),
            Some(NETWORK_HOST),
        )
        .await
        .expect("A takes a custom domain");

        // Each refused with nothing written; the error names the site that
        // holds a name already taken.
        for (site, hostname, says) in [
            (machine_a.as_str(), BASE_DOMAIN, "cannot be"),
            ("default", NETWORK_HOST, "cannot be"),
            (machine_a.as_str(), NETWORK_HOST, "cannot be"),
            ("default", custom.as_str(), machine_a.as_str()),
            ("default", BASE_DOMAIN, "default"),
        ] {
            match add_domain(
                &app.db,
                site,
                hostname,
                Some(BASE_DOMAIN),
                Some(NETWORK_HOST),
            )
            .await
            {
                Ok(_) => failures.push(format!("{site} took {hostname}")),
                Err(e) if !format!("{e:#}").contains(says) => {
                    failures.push(format!("{site} taking {hostname} was refused with: {e:#}"));
                }
                Err(_) => {}
            }
        }
        let rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tenant_domain WHERE hostname IN ($1, $2) OR tenant_id = $3",
        )
        .bind(BASE_DOMAIN)
        .bind(NETWORK_HOST)
        .bind(tenant_a)
        .fetch_one(&app.db)
        .await
        .expect("count the rows");
        if rows != 3 {
            failures.push(format!("a refusal wrote a row: {rows} rows, not 3"));
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

// ---------------------------------------------------------------------------
// Hosted tenancy part 10 (BG4m): plugins per site.
// ---------------------------------------------------------------------------

use trovato_kernel::plugin::site_plugins::{self, MemberRefusal, SitePolicy};

/// A catalogue plugin that serves routes (`test_plugin_api`, renamed so no
/// other suite shares its name, its policy or its per site rows).
const ROUTES_PLUGIN: &str = "bg4m_routes";
/// A catalogue plugin that alters forms (`test_form_taps`, renamed).
const FORMS_PLUGIN: &str = "bg4m_forms";
/// A public route `ROUTES_PLUGIN` serves, which reads no table.
const PLUGIN_ROUTE: &str = "/tpa/headers/none";
/// What `FORMS_PLUGIN` adds to the site search form.
const FORM_PROBE: &str = "b83b-probe";
/// A page no site serves: its page-not-found page carries the site search
/// form, the form `FORMS_PLUGIN` is seen altering. It used to be the sign in
/// form, which takes no plugin's alteration since B364.
const NOT_FOUND_PAGE: &str = "/bg4m-no-such-page";

/// The page-not-found page `NOT_FOUND_PAGE` on `host`, as a browser asks for it.
async fn not_found_on(app: &TestApp, host: &str) -> (StatusCode, String) {
    let response = app
        .request(
            Request::get(NOT_FOUND_PAGE)
                .header(header::HOST, host)
                .header(header::ACCEPT, "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

static PLUGINS_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The same two fixture plugins on a single site (default tenant
/// resolution), built with [`plugins_app`].
static SINGLE_SITE_PLUGINS_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Taken by every test of plugins per site: they share the two fixture
/// plugins' catalogue rows, which each test sets and removes.
static PLUGIN_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// [`PLUGIN_TURN`] across processes: the catalogue rows are the database's,
/// so another copy of this binary on the same database (the flake gate's
/// second lane) must wait its turn too.
const PLUGIN_TURN_KEY: &str = "tenant_isolation_test:plugin_turn";

/// Copy `source` into `parent` as the plugin `name`: its module, and its
/// manifest with the name changed, without migrations (no table of either is
/// read here) and without `tap_perm` (its permissions are the original's).
fn copy_fixture(parent: &std::path::Path, source: &str, name: &str) {
    let from = common::project_root().join("plugins").join(source);
    let target = parent.join(name);
    std::fs::create_dir_all(&target).expect("create the fixture directory");
    std::fs::copy(
        from.join(format!("{source}.wasm")),
        target.join(format!("{name}.wasm")),
    )
    .expect("copy the fixture module (build the plugins first)");
    let manifest = std::fs::read_to_string(from.join(format!("{source}.info.toml")))
        .expect("read the fixture manifest")
        .replace(
            &format!("name = \"{source}\""),
            &format!("name = \"{name}\""),
        )
        .replace("\"tap_perm\",", "")
        .replace("\"tap_admin_nav\"", "");
    let manifest = match manifest.find("[migrations]") {
        Some(start) => {
            let rest = &manifest[start + 1..];
            let end = rest
                .find("\n[")
                .map_or(manifest.len(), |i| start + 1 + i + 1);
            format!("{}{}", &manifest[..start], &manifest[end..])
        }
        None => manifest,
    };
    std::fs::write(target.join(format!("{name}.info.toml")), manifest)
        .expect("write the fixture manifest");
}

/// A `host` mode app whose only plugins are the two fixtures, both enabled
/// network wide.
fn plugins_app() -> &'static TestApp {
    PLUGINS_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let parent =
                    std::env::temp_dir().join(format!("trovato-bg4m-{}", Uuid::now_v7().simple()));
                copy_fixture(&parent, "test_plugin_api", ROUTES_PLUGIN);
                copy_fixture(&parent, "test_form_taps", FORMS_PLUGIN);

                trovato_test_utils::env::load_dotenv();
                let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
                common::ensure_database_migrated(&url).await;
                let pool = sqlx::PgPool::connect(&url).await.expect("connect");
                // The fixture statuses written and removed below are the
                // rows a test holding PLUGIN_TURN_KEY in another process
                // (the flake gate's other lane) is using: wait for its turn.
                let mut turn = pool.acquire().await.expect("a connection for the turn");
                // Asked for, as the job fixture's turn is.
                let key = common::key_of(&mut turn, PLUGIN_TURN_KEY).await;
                common::wait_for_key(&mut turn, key).await;
                for plugin in [ROUTES_PLUGIN, FORMS_PLUGIN] {
                    trovato_kernel::plugin::status::install_plugin(&pool, plugin, "1.0.0")
                        .await
                        .expect("enable the fixture");
                }
                let plugins = parent.clone();
                let app = TestApp::with_config(move |config| {
                    config.plugins_dirs = vec![plugins];
                    config.database_max_connections = 8;
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                })
                .await;
                let plugins = parent.clone();
                let single_site = TestApp::with_config(move |config| {
                    config.plugins_dirs = vec![plugins];
                    config.database_max_connections = 4;
                })
                .await;
                let _ = SINGLE_SITE_PLUGINS_APP.set(single_site);
                // The names are this file's alone; each test adds the rows it
                // needs and removes them.
                sqlx::query("DELETE FROM plugin_status WHERE name = ANY($1)")
                    .bind([ROUTES_PLUGIN, FORMS_PLUGIN])
                    .execute(&pool)
                    .await
                    .expect("remove the fixture statuses");
                sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                    .bind(PLUGIN_TURN_KEY)
                    .execute(&mut *turn)
                    .await
                    .expect("give the plugin turn back");
                drop(turn);
                pool.close().await;
                std::fs::remove_dir_all(&parent).ok();
                app
            })
        })
        .join()
        .expect("plugins test app init thread panicked")
    })
}

/// [`SINGLE_SITE_PLUGINS_APP`], built with [`plugins_app`].
fn single_site_plugins_app() -> &'static TestApp {
    plugins_app();
    SINGLE_SITE_PLUGINS_APP
        .get()
        .expect("built with the plugins app")
}

/// Put both fixture plugins in the catalogue under `policy` for the length
/// of the calling test, and remove every row of theirs afterwards.
async fn catalogue(app: &TestApp, policy: SitePolicy) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM plugin_tenant WHERE plugin = ANY($1)",
            "DELETE FROM plugin_site_policy WHERE plugin = ANY($1)",
            "DELETE FROM plugin_status WHERE name = ANY($1)",
        ] {
            let _ = sqlx::query(sql)
                .bind([ROUTES_PLUGIN, FORMS_PLUGIN])
                .execute(&db)
                .await;
        }
        let _ = site_plugins::reload(&db).await;
        // Another copy of this binary on the database (the flake gate's
        // second lane) holds a snapshot too: tell it the rows went.
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::SitePlugins,
        );
    });
    for plugin in [ROUTES_PLUGIN, FORMS_PLUGIN] {
        trovato_kernel::plugin::status::install_plugin(&app.db, plugin, "1.0.0")
            .await
            .expect("put the fixture in the catalogue");
        site_plugins::set_policy(&app.db, plugin, policy)
            .await
            .expect("set the fixture's policy");
    }
    // A policy equal to what a missing row means (required) changes nothing
    // and reloads nothing, so this process's snapshot could still hold what
    // another copy's test stored before its cleanup: read the rows now.
    site_plugins::reload(&app.db)
        .await
        .expect("reload the per site plugin snapshot");
}

/// The machine name of the site `tenant`.
async fn machine_of(app: &TestApp, tenant: Uuid) -> String {
    sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id = $1")
        .bind(tenant)
        .fetch_one(&app.db)
        .await
        .expect("the site's machine name")
}

/// An anonymous GET of `path` on `host`: status and body.
async fn get_on(app: &TestApp, host: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request(
            Request::get(path)
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

/// A response body without its `request_id`, which every response has its
/// own of.
fn without_request_id(body: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(mut value) => {
            if let Some(object) = value.as_object_mut() {
                object.remove("request_id");
            }
            value.to_string()
        }
        Err(_) => body.to_string(),
    }
}

/// What a site serves of the two fixture plugins: whether the plugin's route
/// answers, and whether its form alteration shows on the site search form. On a
/// site that does not run them the route must answer exactly what a path
/// nothing serves answers.
async fn plugins_on(app: &TestApp, host: &str) -> (bool, bool) {
    let (status, body) = get_on(app, host, PLUGIN_ROUTE).await;
    let route = if status == StatusCode::OK {
        true
    } else {
        let absent = get_on(app, host, "/tpa/bg4m-never-routed").await;
        assert_eq!(
            (status, without_request_id(&body)),
            (absent.0, without_request_id(&absent.1)),
            "a plugin the site does not run answered other than an absent route on {host}"
        );
        false
    };
    let (status, page) = not_found_on(app, host).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the page-not-found page on {host}"
    );
    (route, page.contains(FORM_PROBE))
}

/// The plugin's own handlers, contributions and gathers, as the current
/// scope sees them.
fn contributions_here(app: &TestApp) -> (bool, bool, bool) {
    let registry = app.state.tap_dispatcher().registry();
    (
        registry.has_tap("tap_page"),
        registry.has_tap("tap_form_alter"),
        app.state.is_plugin_enabled(ROUTES_PLUGIN),
    )
}

/// A `site_choice` plugin runs on the site that enabled it and nowhere else:
/// on B (not enabled) its route answers as an absent one, the sign in form
/// carries none of its elements, no tap of it is dispatched and no gather it
/// seeded answers. Enabling it on B works at once, with no restart;
/// disabling it on A stops it there at once and leaves what it stored on A.
#[test]
fn a_plugin_runs_only_on_the_sites_that_enable_it() {
    run_test(async {
        let app = plugins_app();
        common::hold_until_cleanup(PLUGIN_TURN.lock().await);
        common::hold_across_processes(&app.db, PLUGIN_TURN_KEY).await;
        let owner = plain_user(app).await;
        let (host_a, tenant_a) = seed_site(app, "bg4m-a", owner.id).await;
        let (host_b, tenant_b) = seed_site(app, "bg4m-b", owner.id).await;
        let (machine_a, machine_b) = (
            machine_of(app, tenant_a).await,
            machine_of(app, tenant_b).await,
        );
        catalogue(app, SitePolicy::SiteChoice).await;

        // A gather the routes plugin seeded.
        let query_id = format!("bg4m_gather_{}", &Uuid::now_v7().simple().to_string()[20..]);
        {
            let db = app.db.clone();
            let id = query_id.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
                    .bind(&id)
                    .execute(&db)
                    .await;
            });
        }
        sqlx::query(
            "INSERT INTO gather_query (query_id, label, definition, display, plugin, created, changed) \
             VALUES ($1, 'BG4m plugin gather', '{\"base_table\": \"item\"}'::jsonb, '{}'::jsonb, $2, 0, 0)",
        )
        .bind(&query_id)
        .bind(ROUTES_PLUGIN)
        .execute(&app.db)
        .await
        .expect("seed the plugin's gather");
        app.state
            .gather()
            .reload_from_db()
            .await
            .expect("reload gathers");
        let gather_on = |tenant: Uuid| {
            let id = query_id.clone();
            tenant_scope::scope(scope_of(tenant), async move {
                app.state.gather().get_query(&id).is_some()
            })
        };

        // Nothing enabled yet: a site choice plugin is off on both sites.
        assert_eq!(plugins_on(app, &host_a).await, (false, false), "off on A");
        assert!(
            !gather_on(tenant_a).await,
            "the plugin's gather answered on A"
        );

        site_plugins::set_for_site(&app.db, &machine_a, ROUTES_PLUGIN, true)
            .await
            .expect("enable the routes plugin on A");
        site_plugins::set_for_site(&app.db, &machine_a, FORMS_PLUGIN, true)
            .await
            .expect("enable the forms plugin on A");

        assert_eq!(plugins_on(app, &host_a).await, (true, true), "on A");
        assert_eq!(
            plugins_on(app, &host_b).await,
            (false, false),
            "absent on B"
        );
        let on_a = tenant_scope::scope(scope_of(tenant_a), async { contributions_here(app) }).await;
        let on_b = tenant_scope::scope(scope_of(tenant_b), async { contributions_here(app) }).await;
        assert_eq!(on_a, (true, true, true), "A's taps");
        assert_eq!(
            on_b,
            (false, false, false),
            "B dispatched a tap of a plugin it does not run"
        );
        assert!(gather_on(tenant_a).await, "the plugin's gather on A");
        assert!(
            !gather_on(tenant_b).await,
            "the plugin's gather answered on B"
        );

        // What the plugin stored on A while it ran there.
        let variable = format!("plugin.{ROUTES_PLUGIN}.bg4m");
        {
            let db = app.db.clone();
            let key = variable.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                    .bind(&key)
                    .execute(&db)
                    .await;
            });
        }
        trovato_kernel::models::SiteConfig::set_for_tenant(
            &app.db,
            &variable,
            json!("kept"),
            tenant_a,
        )
        .await
        .expect("store the plugin's variable on A");

        // Enabled on B without a restart.
        site_plugins::set_for_site(&app.db, &machine_b, ROUTES_PLUGIN, true)
            .await
            .expect("enable the routes plugin on B");
        site_plugins::set_for_site(&app.db, &machine_b, FORMS_PLUGIN, true)
            .await
            .expect("enable the forms plugin on B");
        assert_eq!(
            plugins_on(app, &host_b).await,
            (true, true),
            "on B once enabled"
        );

        // Disabled on A without a restart: it stops there, B keeps it, and
        // A's data stays.
        assert!(
            site_plugins::set_for_site(&app.db, &machine_a, ROUTES_PLUGIN, false)
                .await
                .expect("disable the routes plugin on A")
        );
        site_plugins::set_for_site(&app.db, &machine_a, FORMS_PLUGIN, false)
            .await
            .expect("disable the forms plugin on A");
        assert_eq!(
            plugins_on(app, &host_a).await,
            (false, false),
            "off on A again"
        );
        assert_eq!(plugins_on(app, &host_b).await, (true, true), "B kept it");
        let on_a = tenant_scope::scope(scope_of(tenant_a), async { contributions_here(app) }).await;
        assert_eq!(
            on_a,
            (false, false, false),
            "A still dispatched a disabled plugin"
        );
        let kept: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1 AND tenant_id = $2")
                .bind(&variable)
                .bind(tenant_a)
                .fetch_optional(&app.db)
                .await
                .expect("read A's variable");
        assert_eq!(
            kept,
            Some(json!("kept")),
            "disabling removed the plugin's data on A"
        );
    });
}

/// A required plugin runs on every site, and neither the operator's per site
/// switch nor a site's own owner can disable it on one.
#[test]
fn a_required_plugin_cannot_be_disabled_by_a_site() {
    run_test(async {
        let app = plugins_app();
        common::hold_until_cleanup(PLUGIN_TURN.lock().await);
        common::hold_across_processes(&app.db, PLUGIN_TURN_KEY).await;
        let owner = plain_user(app).await;
        let (host_a, tenant_a) = seed_site(app, "bg4m-ra", owner.id).await;
        let machine_a = machine_of(app, tenant_a).await;
        catalogue(app, SitePolicy::Required).await;
        let installed = app.state.network_enabled_plugins();

        let context = tenant_scope::scope(
            scope_of(tenant_a),
            trovato_kernel::routes::helpers::user_context_for(&app.state, &owner),
        )
        .await;
        assert!(
            context.can(site_plugins::ADMINISTER_SITE_PLUGINS),
            "the owner holds it"
        );
        let by_owner = tenant_scope::scope(
            scope_of(tenant_a),
            site_plugins::set_by_member(&app.db, &context, &installed, ROUTES_PLUGIN, false),
        )
        .await;
        assert_eq!(by_owner, Err(MemberRefusal::Required));
        assert!(
            site_plugins::set_for_site(&app.db, &machine_a, ROUTES_PLUGIN, false)
                .await
                .is_err(),
            "a required plugin was switched per site"
        );
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM plugin_tenant WHERE plugin = $1")
            .bind(ROUTES_PLUGIN)
            .fetch_one(&app.db)
            .await
            .expect("count rows");
        assert_eq!(rows, 0, "a refusal stored a row");
        assert_eq!(plugins_on(app, &host_a).await, (true, true), "still on A");
        let offered = site_plugins::offered_to(tenant_a, &installed);
        assert!(
            offered
                .iter()
                .any(|o| o.plugin == ROUTES_PLUGIN && o.enabled && !o.switchable),
            "a required plugin is listed as on and fixed: {offered:?}"
        );
    });
}

/// A network only plugin never runs on a site's own host and is never
/// offered to or enabled by a site; the network host runs it.
#[test]
fn a_network_only_plugin_is_never_offered_to_or_enabled_by_a_site() {
    run_test(async {
        let app = plugins_app();
        common::hold_until_cleanup(PLUGIN_TURN.lock().await);
        common::hold_across_processes(&app.db, PLUGIN_TURN_KEY).await;
        let owner = plain_user(app).await;
        let (host_a, tenant_a) = seed_site(app, "bg4m-na", owner.id).await;
        let machine_a = machine_of(app, tenant_a).await;
        catalogue(app, SitePolicy::NetworkOnly).await;
        let installed = app.state.network_enabled_plugins();

        assert!(
            site_plugins::set_for_site(&app.db, &machine_a, ROUTES_PLUGIN, true)
                .await
                .is_err(),
            "the operator enabled a network only plugin on a site"
        );
        let context = tenant_scope::scope(
            scope_of(tenant_a),
            trovato_kernel::routes::helpers::user_context_for(&app.state, &owner),
        )
        .await;
        let by_owner = tenant_scope::scope(
            scope_of(tenant_a),
            site_plugins::set_by_member(&app.db, &context, &installed, ROUTES_PLUGIN, true),
        )
        .await;
        assert_eq!(by_owner, Err(MemberRefusal::NotOffered));
        assert!(
            !site_plugins::offered_to(tenant_a, &installed)
                .iter()
                .any(|o| o.plugin == ROUTES_PLUGIN || o.plugin == FORMS_PLUGIN),
            "a network only plugin was offered"
        );
        assert_eq!(
            plugins_on(app, &host_a).await,
            (false, false),
            "it ran on A"
        );
        let (status, _) = get_on(app, NETWORK_HOST, PLUGIN_ROUTE).await;
        assert_eq!(status, StatusCode::OK, "the network host runs it");
    });
}

/// An operator assigned plugin runs only on the sites the operator enabled it
/// for; no site's own roles list, enable or disable it, not even on a site it
/// runs on; a site it is not assigned to answers as if it were absent.
#[test]
fn an_operator_assigned_plugin_runs_only_where_the_operator_put_it() {
    run_test(async {
        let app = plugins_app();
        common::hold_until_cleanup(PLUGIN_TURN.lock().await);
        common::hold_across_processes(&app.db, PLUGIN_TURN_KEY).await;
        // Each site's owner is an account of that site.
        let owner = plain_user(app).await;
        let owner_b = plain_user(app).await;
        let (host_a, tenant_a) = seed_site(app, "bg4m-oa", owner.id).await;
        let (host_b, tenant_b) = seed_site(app, "bg4m-ob", owner_b.id).await;
        let machine_a = machine_of(app, tenant_a).await;
        catalogue(app, SitePolicy::OperatorAssigned).await;
        let installed = app.state.network_enabled_plugins();
        let member = |tenant: Uuid, enabled: bool| {
            let installed = installed.clone();
            let owner = if tenant == tenant_b {
                owner_b.clone()
            } else {
                owner.clone()
            };
            tenant_scope::scope(scope_of(tenant), async move {
                let context =
                    trovato_kernel::routes::helpers::user_context_for(&app.state, &owner).await;
                site_plugins::set_by_member(&app.db, &context, &installed, ROUTES_PLUGIN, enabled)
                    .await
            })
        };

        assert_eq!(member(tenant_a, true).await, Err(MemberRefusal::NotOffered));
        assert!(!plugins_on(app, &host_a).await.0, "a site role assigned it");

        for plugin in [ROUTES_PLUGIN, FORMS_PLUGIN] {
            site_plugins::set_for_site(&app.db, &machine_a, plugin, true)
                .await
                .expect("the operator assigns it to A");
        }
        assert_eq!(plugins_on(app, &host_a).await, (true, true), "on A");
        assert_eq!(
            plugins_on(app, &host_b).await,
            (false, false),
            "absent on B"
        );
        assert_eq!(
            member(tenant_a, false).await,
            Err(MemberRefusal::NotOffered)
        );
        assert_eq!(member(tenant_b, true).await, Err(MemberRefusal::NotOffered));
        for tenant in [tenant_a, tenant_b] {
            assert!(
                !site_plugins::offered_to(tenant, &installed)
                    .iter()
                    .any(|o| o.plugin == ROUTES_PLUGIN),
                "an operator assigned plugin was listed to a site"
            );
        }
        assert_eq!(
            plugins_on(app, &host_a).await,
            (true, true),
            "A's owner switched it off"
        );
    });
}

/// A user who can sign in with [`PASSWORD`], removed afterwards.
async fn user_with_password(app: &TestApp) -> trovato_kernel::models::User {
    let name = format!("bg4m_{}", &Uuid::now_v7().simple().to_string()[16..]);
    app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    let user = trovato_kernel::models::User::find_by_name(&app.db, &name)
        .await
        .expect("load the user")
        .expect("the user exists");
    let (db, id) = (app.db.clone(), user.id);
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    user
}

/// A site's own role switches only what it is offered, and never reaches
/// plugin code: the network's plugin screens and the switch that enables a
/// plugin network wide refuse a site's owner on the site's own host, and
/// nothing changes. A role without the permission switches nothing.
#[test]
fn a_site_role_cannot_install_upgrade_or_remove_plugin_code() {
    run_test(async {
        let app = plugins_app();
        common::hold_until_cleanup(PLUGIN_TURN.lock().await);
        common::hold_across_processes(&app.db, PLUGIN_TURN_KEY).await;
        let owner = user_with_password(app).await;
        let author = plain_user(app).await;
        let (host_a, tenant_a) = seed_site(app, "bg4m-ca", owner.id).await;
        let machine_a = machine_of(app, tenant_a).await;
        trovato_kernel::services::site_roles::add_member(
            &app.db,
            &machine_a,
            &author.name,
            &[trovato_kernel::services::site_roles::AUTHOR],
        )
        .await
        .expect("add the author");
        catalogue(app, SitePolicy::SiteChoice).await;
        let installed = app.state.network_enabled_plugins();
        let switch = |user: trovato_kernel::models::User, enabled: bool| {
            let installed = installed.clone();
            tenant_scope::scope(scope_of(tenant_a), async move {
                let context =
                    trovato_kernel::routes::helpers::user_context_for(&app.state, &user).await;
                site_plugins::set_by_member(&app.db, &context, &installed, ROUTES_PLUGIN, enabled)
                    .await
            })
        };

        // The author holds no `administer site plugins`.
        assert_eq!(
            switch(author.clone(), true).await,
            Err(MemberRefusal::Denied)
        );
        // Off the site's host there is no site to switch it on.
        let context = trovato_kernel::routes::helpers::user_context_for(&app.state, &owner).await;
        assert_eq!(
            site_plugins::set_by_member(&app.db, &context, &installed, ROUTES_PLUGIN, true).await,
            Err(MemberRefusal::NotOnASite)
        );
        // The owner may: the switch is the site's.
        assert_eq!(switch(owner.clone(), true).await, Ok(true));
        assert!(plugins_on(app, &host_a).await.0, "the owner enabled it");
        assert_eq!(switch(owner.clone(), false).await, Ok(true));
        assert!(!plugins_on(app, &host_a).await.0, "the owner disabled it");

        // The plugin code is the operator's.
        let cookies = login_as(app, &host_a, &owner.name).await;
        let before: Vec<(String, i16, String)> = sqlx::query_as(
            "SELECT name, status, version FROM plugin_status WHERE name = ANY($1) ORDER BY name",
        )
        .bind([ROUTES_PLUGIN, FORMS_PLUGIN])
        .fetch_all(&app.db)
        .await
        .expect("read the catalogue");
        let (listing, _) = send(app, &host_a, &cookies, Method::GET, "/admin/plugins", None).await;
        let response = app
            .request_with_cookies(
                Request::post("/admin/plugins/toggle")
                    .header(header::HOST, &host_a)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("X-CSRF-Token", csrf(app, &host_a, &cookies).await)
                    .body(Body::from(format!("disable={ROUTES_PLUGIN}")))
                    .unwrap(),
                &cookies,
            )
            .await;
        let toggled = response.status();
        let after: Vec<(String, i16, String)> = sqlx::query_as(
            "SELECT name, status, version FROM plugin_status WHERE name = ANY($1) ORDER BY name",
        )
        .bind([ROUTES_PLUGIN, FORMS_PLUGIN])
        .fetch_all(&app.db)
        .await
        .expect("read the catalogue again");
        // The plugin list is an install page (BG102): on a site's host it is
        // the not found page, whoever asks.
        assert_eq!(
            listing,
            StatusCode::NOT_FOUND,
            "a site owner listed the catalogue"
        );
        assert_eq!(
            toggled,
            StatusCode::NOT_FOUND,
            "a site owner's network plugin switch"
        );
        assert_eq!(before, after, "a site owner changed the catalogue");
    });
}

/// Outside a `host` mode request (the CLI, a network wide job) every plugin
/// enabled network wide runs, whatever its policy and with no per site row:
/// plugin behaviour there is unchanged. On the network host a `required` or
/// `network_only` plugin runs with no row too, and a `site_choice` or
/// `operator_assigned` one only once enabled for the network's own site
/// (BG52b), as on any site.
#[test]
fn plugins_off_a_site_host_behave_as_before() {
    run_test(async {
        let app = plugins_app();
        common::hold_until_cleanup(PLUGIN_TURN.lock().await);
        common::hold_across_processes(&app.db, PLUGIN_TURN_KEY).await;
        let network = Scope {
            tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
            network_host: true,
        };
        for policy in SitePolicy::ALL {
            catalogue(app, policy).await;
            // No row from an earlier policy's turn.
            sqlx::query("DELETE FROM plugin_tenant WHERE plugin = ANY($1)")
                .bind([ROUTES_PLUGIN, FORMS_PLUGIN])
                .execute(&app.db)
                .await
                .expect("drop the per site rows");
            site_plugins::reload(&app.db)
                .await
                .expect("reload the plugins per site");
            assert_eq!(
                contributions_here(app),
                (true, true, true),
                "no scope, {policy}"
            );
            let on_network = tenant_scope::scope(network, async { contributions_here(app) }).await;
            let offered_per_site = matches!(
                policy,
                SitePolicy::SiteChoice | SitePolicy::OperatorAssigned
            );
            assert_eq!(
                on_network,
                if offered_per_site {
                    (false, false, false)
                } else {
                    (true, true, true)
                },
                "the network host with no row, {policy}"
            );
            if offered_per_site {
                for plugin in [ROUTES_PLUGIN, FORMS_PLUGIN] {
                    site_plugins::set_for_site(&app.db, "default", plugin, true)
                        .await
                        .expect("enable the fixture for the network's own site");
                }
                let on_network =
                    tenant_scope::scope(network, async { contributions_here(app) }).await;
                assert_eq!(
                    on_network,
                    (true, true, true),
                    "the network host once enabled there, {policy}"
                );
            }
            assert!(
                site_plugins::active_here(ROUTES_PLUGIN),
                "no scope, {policy}"
            );
        }
        let (status, _) = get_on(app, NETWORK_HOST, PLUGIN_ROUTE).await;
        assert_eq!(status, StatusCode::OK, "the network host serves the route");
    });
}

/// A plugin's site content row is stored on its item's site, whatever writes
/// it and without naming a site: a translation written by plain SQL for B's
/// item is B's, and one for A's item is A's.
#[test]
fn a_plugin_site_content_row_is_stored_on_its_items_site() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        common::ensure_plugin_tables(app, "trovato_content_translation");
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4m-ta", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4m-tb", admin).await;
        let item_a = item_on(app, tenant_a, "bg4m translated a", admin, json!({}))
            .await
            .expect("A's item");
        let item_b = item_on(app, tenant_b, "bg4m translated b", admin, json!({}))
            .await
            .expect("B's item");
        {
            let db = app.db.clone();
            defer_cleanup(move || async move {
                for item in [item_a, item_b] {
                    common::remove_translations(&db, item).await;
                }
            });
        }
        for item in [item_a, item_b] {
            common::translate(&app.db, item, "it", "Tradotto", serde_json::json!({})).await;
        }
        let stored = |item: Uuid| async move {
            stored_tenant(
                app,
                "SELECT tenant_id FROM item WHERE kind = 8 AND host_id = $1",
                item,
            )
            .await
        };
        assert_eq!(stored(item_a).await, Some(tenant_a), "A's translation");
        assert_eq!(stored(item_b).await, Some(tenant_b), "B's translation");
    });
}

/// A single site (default tenant resolution) runs every plugin enabled on it
/// whatever the stored policies say, with no per site row: its route
/// answers and its form alteration shows under every policy, as before.
#[test]
fn a_single_site_runs_every_plugin_whatever_its_policy() {
    run_test(async {
        let app = plugins_app();
        let single_site = single_site_plugins_app();
        common::hold_until_cleanup(PLUGIN_TURN.lock().await);
        common::hold_across_processes(&app.db, PLUGIN_TURN_KEY).await;
        for policy in SitePolicy::ALL {
            catalogue(app, policy).await;
            assert_eq!(
                site_plugins::policy_of(ROUTES_PLUGIN),
                policy,
                "the snapshot holds the policy"
            );
            let (status, _) = get_on(single_site, "localhost", PLUGIN_ROUTE).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "the route on a single site, {policy}"
            );
            let (status, page) = not_found_on(single_site, "localhost").await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "the page-not-found page, {policy}"
            );
            assert!(
                page.contains(FORM_PROBE),
                "the form alteration on a single site, {policy}"
            );
        }
    });
}

/// A row a site's owner stored while the plugin was `site_choice` does not
/// keep the plugin running on the site once the operator makes it
/// `operator_assigned`; the operator's own row then does. A change that
/// stores something queues a purge of every cached page, and one that
/// stores nothing new queues none.
#[test]
fn a_sites_own_enabling_does_not_assign_an_operator_assigned_plugin() {
    run_test(async {
        let app = plugins_app();
        common::hold_until_cleanup(PLUGIN_TURN.lock().await);
        common::hold_across_processes(&app.db, PLUGIN_TURN_KEY).await;
        let owner = plain_user(app).await;
        let (host_a, tenant_a) = seed_site(app, "bg4m-sa", owner.id).await;
        let machine_a = machine_of(app, tenant_a).await;
        catalogue(app, SitePolicy::SiteChoice).await;
        let installed = app.state.network_enabled_plugins();
        let member = |enabled: bool| {
            let installed = installed.clone();
            let owner = owner.clone();
            tenant_scope::scope(scope_of(tenant_a), async move {
                let context =
                    trovato_kernel::routes::helpers::user_context_for(&app.state, &owner).await;
                site_plugins::set_by_member(&app.db, &context, &installed, ROUTES_PLUGIN, enabled)
                    .await
            })
        };
        // Nothing else in this file drains: what is pending now is dropped,
        // and what is pending next is this test's.
        trovato_kernel::edge_cache::drain_now_with(app.state.tap_dispatcher(), &app.db).await;
        assert!(!trovato_kernel::edge_cache::everything_pending());

        assert_eq!(member(true).await, Ok(true), "the owner enables it");
        assert!(
            trovato_kernel::edge_cache::everything_pending(),
            "a change queued no edge cache purge"
        );
        trovato_kernel::edge_cache::drain_now_with(app.state.tap_dispatcher(), &app.db).await;
        assert_eq!(member(true).await, Ok(false), "already enabled");
        assert!(
            !trovato_kernel::edge_cache::everything_pending(),
            "a switch that stored nothing queued a purge"
        );
        assert!(
            plugins_on(app, &host_a).await.0,
            "on A by the owner's choice"
        );

        site_plugins::set_policy(&app.db, ROUTES_PLUGIN, SitePolicy::OperatorAssigned)
            .await
            .expect("the operator assigns it from now on");
        assert!(
            !plugins_on(app, &host_a).await.0,
            "the owner's own row assigned an operator assigned plugin"
        );
        assert!(
            site_plugins::set_for_site(&app.db, &machine_a, ROUTES_PLUGIN, true)
                .await
                .expect("the operator assigns it to A"),
            "the operator's row is a change"
        );
        assert!(plugins_on(app, &host_a).await.0, "on A by the operator");
    });
}

/// A site's switch decided on a policy the operator is replacing does not
/// land after the replacement: while the operator's policy change is
/// uncommitted the owner's switch waits, then decides on the new policy and
/// stores nothing.
#[test]
fn a_site_switch_waits_for_the_operators_policy_change() {
    run_test(async {
        let app = plugins_app();
        common::hold_until_cleanup(PLUGIN_TURN.lock().await);
        common::hold_across_processes(&app.db, PLUGIN_TURN_KEY).await;
        let owner = plain_user(app).await;
        let (_host_a, tenant_a) = seed_site(app, "bg4m-wa", owner.id).await;
        catalogue(app, SitePolicy::SiteChoice).await;
        let installed = app.state.network_enabled_plugins();
        let context = tenant_scope::scope(
            scope_of(tenant_a),
            trovato_kernel::routes::helpers::user_context_for(&app.state, &owner),
        )
        .await;

        // The operator's change, held uncommitted.
        let mut operator = app.db.begin().await.expect("begin the operator's change");
        sqlx::query("UPDATE plugin_site_policy SET policy = 'operator_assigned' WHERE plugin = $1")
            .bind(ROUTES_PLUGIN)
            .execute(&mut *operator)
            .await
            .expect("change the policy");
        let switch = tokio::spawn({
            let db = app.db.clone();
            let installed = installed.clone();
            let context = context.clone();
            tenant_scope::scope(scope_of(tenant_a), async move {
                site_plugins::set_by_member(&db, &context, &installed, ROUTES_PLUGIN, true).await
            })
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        operator
            .commit()
            .await
            .expect("commit the operator's change");
        let decided = switch.await.expect("the switch task");
        let _ = site_plugins::reload(&app.db).await;

        assert_eq!(
            decided,
            Err(MemberRefusal::NotOffered),
            "the switch decided on the policy the operator replaced"
        );
        let rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM plugin_tenant WHERE plugin = $1 AND tenant_id = $2",
        )
        .bind(ROUTES_PLUGIN)
        .bind(tenant_a)
        .fetch_one(&app.db)
        .await
        .expect("count A's rows");
        assert_eq!(rows, 0, "the stale switch stored a row");
    });
}

// ---------------------------------------------------------------------------
// Route coverage (hosted tenancy part 11, BG4j): every route the kernel and
// the loaded plugins register has a row in this file, or is on the network
// wide list below with the reason it needs none.

/// Routes that serve the network and never a site's data, so a site host
/// has nothing of another site to leak through them. Each says why.
const NETWORK_WIDE_ROUTES: &[(&str, &str)] = &[
    // WebAuthn related origin requests (B391): the relying party settings of
    // the one install (`SITE_URL`, `WEBAUTHN_RELATED_ORIGINS`), no content.
    (
        "/.well-known/webauthn",
        "the install's relying party origins, no site data",
    ),
    // Liveness and readiness probes: exempt from host resolution, they read
    // no content.
    ("/health", "a probe, exempt from host resolution"),
    ("/health/live", "a probe, exempt from host resolution"),
    ("/health/ready", "a probe, exempt from host resolution"),
    // The reverse proxy's certificate check, answered from the domain map
    // and reachable from loopback or with the shared secret only.
    (
        "/_tenant/domain-allowed",
        "the domain check endpoint, exempt from host resolution",
    ),
    // The installer answers only before the network is installed, and then
    // for the network as a whole.
    ("/install", "the network's installer"),
    ("/install/welcome", "the network's installer"),
    ("/install/admin", "the network's installer"),
    ("/install/site", "the network's installer"),
    ("/install/complete", "the network's installer"),
    // The network's operational endpoints: process metrics, the cron
    // trigger (secret keyed) and the mail provider's webhook (signature
    // keyed), whose answer carries nothing of any site's mail.
    ("/metrics", "process metrics of the network's server"),
    (
        "/cron/{key}",
        "the network's cron trigger, keyed by its secret",
    ),
    ("/cron/status", "the network's cron status"),
    (
        "/mail/webhook/mailgun",
        "the network's mail provider webhook",
    ),
    // The provider event intake (B484a): exempt from host resolution, served
    // on the network host when one is set; the endpoint, not the host, names
    // the site, and the answer is a status with no site data.
    (
        "/_in/{endpoint_id}",
        "the network's provider event intake, exempt from host resolution",
    ),
];

/// `.route(` arguments the source scan cannot read as a path, each with
/// where the routes it registers are listed instead. A new one fails the
/// coverage test until it is added here, so no route registered from a
/// variable slips past the scan.
const DYNAMIC_ROUTE_ARGS: &[(&str, &str, &str)] = &[
    // Plugin `api` menu entries: listed from the menu registry.
    ("routes/plugin_api.rs", "&entry.path", "plugin api entries"),
    // Gather feeds and gather route aliases: one row per gather in
    // `read_rows`.
    ("routes/feed.rs", "route_path", "gather rows"),
    ("routes/gather_routes.rs", "&route.path", "gather rows"),
    // Owned vocabulary routes: listed from the plugins that declare owners.
    (
        "routes/owned_vocabulary.rs",
        "&base",
        "owned vocabulary owners",
    ),
    // `ApiRoutes::route` and its builders: listed from `kernel_api()`.
    ("routes/api.rs", "Method::GET", "kernel_api()"),
    ("routes/api.rs", "Method::POST", "kernel_api()"),
    ("routes/api.rs", "Method::PUT", "kernel_api()"),
    ("routes/api.rs", "Method::DELETE", "kernel_api()"),
    ("routes/api.rs", "path", "kernel_api()"),
    (
        "routes/assistant.rs",
        "axum::http::Method::POST",
        "kernel_api()",
    ),
    (
        "routes/api_chat.rs",
        "axum::http::Method::POST",
        "kernel_api()",
    ),
    ("routes/api_search.rs", "Method::POST", "kernel_api()"),
    ("routes/file.rs", "axum::http::Method::POST", "kernel_api()"),
    // The account routes: listed from `account_routes()`.
    ("routes/account.rs", "route.path", "account_routes()"),
    // The admin shell's own constants and group landing pages: listed from
    // `admin_nav`.
    (
        "routes/admin_shell.rs",
        "admin_nav::PREFERENCES",
        "admin_nav",
    ),
    ("routes/admin_shell.rs", "admin_nav::SEARCH", "admin_nav"),
    (
        "routes/admin_shell.rs",
        "&g.group.landing_href()",
        "admin_nav",
    ),
    // Not a router: the mail slot's own `route` method.
    ("services/mail_slot.rs", "mail", "not a route"),
    (
        "routes/owned_vocabulary.rs",
        "&format!(\"{base}/{{vocabulary}}\")",
        "owned vocabulary owners",
    ),
    (
        "routes/owned_vocabulary.rs",
        "&format!(\"{base}/{{vocabulary}}/add\")",
        "owned vocabulary owners",
    ),
    (
        "routes/owned_vocabulary.rs",
        "&format!(\"{base}/{{vocabulary}}/terms/{{term}}/edit\")",
        "owned vocabulary owners",
    ),
    (
        "routes/owned_vocabulary.rs",
        "&format!(\"{base}/{{vocabulary}}/terms/{{term}}/delete\")",
        "owned vocabulary owners",
    ),
];

/// A route: its method and its path pattern.
type Route = (String, String);

/// The methods a method router chains at its top level, `get(a).post(b)`
/// or `axum::routing::get(a)`: the calls outside every parenthesis. Every
/// method axum's routing functions name is read (`options`, `head`, ...);
/// `any(..)` and `on(..)` answer every method and are read as `ANY`, which a
/// row of any method meets.
fn chained_methods(text: &str) -> Vec<String> {
    let mut methods = Vec::new();
    let mut depth = 0i32;
    for (i, c) in text.char_indices() {
        match c {
            '(' => {
                if depth == 0 {
                    let name: String = text[..i]
                        .chars()
                        .rev()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    if [
                        "get", "post", "put", "patch", "delete", "options", "head", "trace",
                        "connect",
                    ]
                    .contains(&name.as_str())
                    {
                        methods.push(name.to_uppercase());
                    } else if name == "any" || name == "on" {
                        methods.push("ANY".to_string());
                    }
                }
                depth += 1;
            }
            ')' => depth -= 1,
            _ => {}
        }
    }
    methods
}

/// The path arguments of every `.route_service(` call in `code`.
fn route_service_args(code: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut rest = code;
    while let Some(at) = rest.find(".route_service(") {
        rest = &rest[at + ".route_service(".len()..];
        args.push(rest[..argument_end(rest)].trim().to_string());
    }
    args
}

/// The scan reads every method a method router can register, so a method
/// added to a covered path needs its own row, and reports every mounted
/// service, so none is registered unseen.
#[test]
fn the_route_scan_reads_every_method_and_mounted_service() {
    assert_eq!(chained_methods("get(a).post(b)"), vec!["GET", "POST"]);
    assert_eq!(
        chained_methods("axum::routing::get(page).options(preflight)"),
        vec!["GET", "OPTIONS"]
    );
    assert_eq!(
        chained_methods("get(a).head(b).trace(c).put(d).patch(e).delete(f)"),
        vec!["GET", "HEAD", "TRACE", "PUT", "PATCH", "DELETE"]
    );
    assert_eq!(chained_methods("any(handler)"), vec!["ANY"]);
    assert_eq!(
        chained_methods("on(MethodFilter::GET, handler).route_layer(layer)"),
        vec!["ANY"]
    );
    // Calls inside a handler's arguments are not the router's.
    assert_eq!(
        chained_methods("post(move |s| delete(s.clone(), get(x)))"),
        vec!["POST"]
    );
    assert_eq!(
        route_service_args(
            "Router::new().route_service(\"/files/{*path}\", ServeDir::new(dir))\n\
             .route(\"/x\", get(x)).route_service(PATH, svc)"
        ),
        vec!["\"/files/{*path}\"", "PATH"]
    );
}

/// Where the argument starting `text` ends: the first `,` or `)` outside
/// every parenthesis.
fn argument_end(text: &str) -> usize {
    let mut depth = 0i32;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return i,
            ')' => depth -= 1,
            ',' if depth == 0 => return i,
            _ => {}
        }
    }
    text.len()
}

/// The routes every `.route(` call in the kernel's source registers, read
/// as `routes::admin_design_tests` reads them: the path a string literal, a
/// module constant, or a `format!` of constants, the methods those its
/// method router chains. The account tables' `AccountRoute` entries are
/// read the same way. Test modules and comments are skipped. Returns the
/// routes and the `.route(` arguments it could not read, each with its file
/// relative to `src/` and the methods it chains.
fn scanned_kernel_routes() -> (
    std::collections::BTreeSet<Route>,
    Vec<(String, String, Vec<String>)>,
) {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut routes = std::collections::BTreeSet::new();
    let mut unread = Vec::new();
    let mut dirs = vec![src.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("read a source dir") {
            let path = entry.expect("a source entry").path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.ends_with(".rs") || name == "tests.rs" || name.ends_with("_tests.rs") {
                continue;
            }
            let relative = path
                .strip_prefix(&src)
                .expect("under src")
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&path).expect("read a source file");
            // The file's test module, conventionally last, registers test
            // routers only.
            let text = match text.find("#[cfg(test)]\nmod ").or_else(|| {
                text.find("#[cfg(test)]\n#[allow(clippy::unwrap_used, clippy::expect_used)]\nmod ")
            }) {
                Some(at) => &text[..at],
                None => text.as_str(),
            };
            let code: String = text
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            let mut consts = std::collections::HashMap::new();
            for line in code.lines() {
                let line = line.trim();
                let line = line.strip_prefix("pub ").unwrap_or(line);
                let line = line.strip_prefix("pub(crate) ").unwrap_or(line);
                if let Some(rest) = line.strip_prefix("const ")
                    && let Some((name, value)) = rest.split_once(": &str = \"")
                    && let Some(value) = value.strip_suffix("\";")
                {
                    consts.insert(name.to_string(), value.to_string());
                }
            }
            let mut rest = code.as_str();
            while let Some(at) = rest.find(".route(") {
                rest = &rest[at + ".route(".len()..];
                let end = argument_end(rest);
                let arg = rest[..end].trim();
                let methods = if rest[end..].starts_with(',') {
                    let handler = &rest[end + 1..];
                    chained_methods(&handler[..argument_end(handler)])
                } else {
                    Vec::new()
                };
                let read =
                    if let Some(lit) = arg.strip_prefix('"').and_then(|a| a.strip_suffix('"')) {
                        Some(lit.to_string())
                    } else if let Some(value) = consts.get(arg) {
                        Some(value.clone())
                    } else if let Some(fmt) = arg
                        .strip_prefix("&format!(\"")
                        .and_then(|a| a.strip_suffix("\")"))
                    {
                        let mut s = fmt.to_string();
                        for (name, value) in &consts {
                            s = s.replace(&format!("{{{name}}}"), value);
                        }
                        let s = s.replace("{{", "\u{1}").replace("}}", "\u{2}");
                        (!s.contains('{')).then(|| s.replace('\u{1}', "{").replace('\u{2}', "}"))
                    } else {
                        None
                    };
                match read {
                    Some(path) if !methods.is_empty() => {
                        for method in methods {
                            routes.insert((method, path.clone()));
                        }
                    }
                    _ => unread.push((relative.clone(), arg.to_string(), methods)),
                }
            }
            // A service mounted at a path answers every method with code the
            // scan cannot read: each must be listed in DYNAMIC_ROUTE_ARGS.
            for arg in route_service_args(&code) {
                unread.push((relative.clone(), format!("route_service {arg}"), Vec::new()));
            }
            // The account tables: `AccountRoute { path: "..", .., methods: || get(a) }`.
            let mut rest = code.as_str();
            while let Some(at) = rest.find("AccountRoute {") {
                let declares = !rest[..at].trim_end().ends_with("struct")
                    && !rest[..at].trim_end().ends_with("impl");
                rest = &rest[at + "AccountRoute {".len()..];
                let entry = &rest[..rest.find("AccountRoute {").unwrap_or(rest.len())];
                if !declares {
                    continue;
                }
                let Some(path) = entry
                    .split_once("path: \"")
                    .and_then(|(_, after)| after.split_once('"'))
                    .map(|(path, _)| path.to_string())
                else {
                    continue;
                };
                let methods = entry
                    .split_once("methods:")
                    .map(|(_, after)| {
                        let after = after.trim_start().trim_start_matches("||");
                        chained_methods(&after[..argument_end(after)])
                    })
                    .unwrap_or_default();
                if methods.is_empty() {
                    unread.push((relative.clone(), format!("AccountRoute {path}"), Vec::new()));
                }
                for method in methods {
                    routes.insert((method, path.clone()));
                }
            }
        }
    }
    (routes, unread)
}

/// In-tree plugins that implement `tap_menu` but that ci-build-plugins.sh
/// does not build, so no test can load them, each with why it registers no
/// route.
const UNBUILT_PLUGINS: &[(&str, &str)] = &[(
    "goose",
    "its menu declares two pages (`/test-runs`, `/sites`), no `api` route",
)];

/// The routes of every plugin in the tree, enabled here or not: each
/// non-test plugin that implements `tap_menu` or declares an owned
/// vocabulary is loaded on its own runtime and asked for its menu, so a
/// plugin no test enables still has its routes listed.
async fn every_plugin_route_source() -> (
    Vec<trovato_kernel::menu::MenuDefinition>,
    Vec<trovato_kernel::content::owned_vocabulary::RegisteredOwner>,
) {
    let plugins = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    // The plugins the tests can load: the ones ci-build-plugins.sh builds.
    let script = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/ci-build-plugins.sh"),
    )
    .expect("scripts/ci-build-plugins.sh");
    let built: Vec<&str> = script
        .split_once("PLUGINS=(")
        .and_then(|(_, list)| list.split_once(')'))
        .map(|(list, _)| list.split_whitespace().collect())
        .expect("the PLUGINS list of ci-build-plugins.sh");
    let mut runtime =
        trovato_kernel::plugin::PluginRuntime::new(&trovato_kernel::plugin::PluginConfig {
            max_instances: 64,
            ..trovato_kernel::plugin::PluginConfig::default()
        })
        .expect("a plugin runtime");
    let mut dirs: Vec<_> = std::fs::read_dir(&plugins)
        .expect("the plugins directory")
        .map(|entry| entry.expect("a plugin entry").path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs {
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if name.starts_with("test_") {
            continue;
        }
        let Ok(info) = std::fs::read_to_string(dir.join(format!("{name}.info.toml"))) else {
            continue;
        };
        if !info.contains("tap_menu") && !info.contains("[[vocabulary_owners]]") {
            continue;
        }
        if !built.iter().any(|b| *b == name) {
            assert!(
                UNBUILT_PLUGINS.iter().any(|(n, _)| *n == name),
                "{name} may register routes but ci-build-plugins.sh does not build it: \
                 build it there, or list it in UNBUILT_PLUGINS with why it serves none"
            );
            // It cannot be loaded, so its source is read instead: a menu
            // entry is a route only when built with a route constructor
            // (`MenuRoute::route`, or the older `api` ones) or given a
            // handler type by hand, a plugin page is a `tap_page` export,
            // and an owned vocabulary is declared in its manifest.
            assert!(
                !info.contains("[[vocabulary_owners]]"),
                "{name} is not built but declares an owned vocabulary, whose routes no row covers"
            );
            let mut sources = vec![dir.join("src")];
            while let Some(path) = sources.pop() {
                if path.is_dir() {
                    sources.extend(
                        std::fs::read_dir(&path)
                            .expect("a plugin source dir")
                            .map(|entry| entry.expect("a plugin source entry").path()),
                    );
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let code = std::fs::read_to_string(&path).expect("a plugin source file");
                    assert!(
                        !code.contains("::api(")
                            && !code.contains("::route(")
                            && !code.contains("handler_type")
                            && !code.contains("tap_page"),
                        "{}: {name} is not built but declares an api route, which no row \
                         covers: build it in ci-build-plugins.sh",
                        path.display()
                    );
                }
            }
            continue;
        }
        runtime.load_plugin(&dir).unwrap_or_else(|e| {
            panic!("{name}: {e:#} (build the plugins first: ./scripts/ci-build-plugins.sh)")
        });
    }
    let runtime = std::sync::Arc::new(runtime);
    let registry = std::sync::Arc::new(trovato_kernel::tap::TapRegistry::from_plugins(&runtime));
    let dispatcher = trovato_kernel::tap::TapDispatcher::new(runtime.clone(), registry);
    let results = dispatcher
        .dispatch(
            "tap_menu",
            "{}",
            trovato_kernel::tap::RequestState::without_services(
                trovato_kernel::tap::UserContext::anonymous(),
            ),
        )
        .await;
    let menus = trovato_kernel::menu::MenuRegistry::from_tap_results(
        results
            .into_iter()
            .map(|r| (r.plugin_name, r.output))
            .collect(),
    );
    (
        menus.all().cloned().collect(),
        trovato_kernel::content::owned_vocabulary::owners_of(&runtime),
    )
}

/// Every route the host app registers: the kernel's scanned routes, its
/// API routes, its admin shell pages, the routes of every plugin in the
/// tree (their `api` entries and owned vocabularies), and every gather's
/// own routes and feeds. Each is its method and path pattern.
async fn registered_routes(app: &TestApp) -> (std::collections::BTreeSet<Route>, Vec<String>) {
    let (mut routes, unread) = scanned_kernel_routes();
    let mut problems = Vec::new();
    let (plugin_menus, plugin_owners) = every_plugin_route_source().await;
    let mut menus: Vec<_> = app.state.menu_registry().all().cloned().collect();
    menus.extend(plugin_menus);
    let mut owners =
        trovato_kernel::content::owned_vocabulary::owners_of(app.state.plugin_runtime());
    owners.extend(plugin_owners);
    for (file, arg, methods) in unread {
        if !DYNAMIC_ROUTE_ARGS
            .iter()
            .any(|(f, a, _)| *f == file && *a == arg)
        {
            problems.push(format!(
                "{file}: `.route({arg}, ..)` registers a route the scan cannot read; \
                 list where its routes come from in DYNAMIC_ROUTE_ARGS"
            ));
            continue;
        }
        // The arguments whose paths are known here, with the methods the
        // scan read from their method routers.
        let mut paths = Vec::new();
        match arg.as_str() {
            "admin_nav::PREFERENCES" => {
                paths.push(trovato_kernel::routes::admin_nav::PREFERENCES.to_string());
            }
            "admin_nav::SEARCH" => {
                paths.push(trovato_kernel::routes::admin_nav::SEARCH.to_string());
            }
            "&g.group.landing_href()" => {
                for group in trovato_kernel::routes::admin_nav::GROUPS {
                    paths.push(group.group.landing_href());
                }
            }
            _ if file == "routes/owned_vocabulary.rs" => {
                let suffix = arg
                    .strip_prefix("&format!(\"{base}")
                    .and_then(|a| a.strip_suffix("\")"))
                    .unwrap_or("")
                    .replace("{{", "{")
                    .replace("}}", "}");
                for owner in &owners {
                    paths.push(format!("{}{suffix}", owner.decl.path));
                }
            }
            _ => {}
        }
        for path in paths {
            for method in &methods {
                routes.insert((method.clone(), path.clone()));
            }
        }
    }
    let scanned: std::collections::BTreeSet<&str> =
        routes.iter().map(|(_, path)| path.as_str()).collect();
    for route in trovato_kernel::routes::account::account_routes() {
        if !scanned.contains(route.path) {
            problems.push(format!(
                "{}: an account route the scan of the account tables missed",
                route.path
            ));
        }
    }
    for doc in trovato_kernel::routes::api_v1::kernel_api().docs() {
        routes.insert((doc.method.to_uppercase(), doc.path));
    }
    let (served, _) = trovato_kernel::routes::plugin_api::served_api_entries(&menus);
    for entry in served {
        routes.insert((entry.method.to_uppercase(), entry.path));
    }
    // Every gather's own routes and feeds (`gather_routes`, `feed`).
    let queries = app.state.gather().list_queries();
    for query in &queries {
        for route in &query.display.routes {
            if route.path.starts_with('/') {
                routes.insert(("GET".to_string(), route.path.clone()));
            }
        }
    }
    for feed in trovato_kernel::routes::feed::plan_feeds(&queries).feeds() {
        if feed.served {
            routes.insert(("GET".to_string(), feed.path.clone()));
        }
        if feed.serves_atom
            && let Some(atom) = &feed.atom
        {
            routes.insert(("GET".to_string(), atom.clone()));
        }
    }
    (routes, problems)
}

/// How many static segments `pattern` has, when `path` matches it.
fn match_route(pattern: &str, path: &str) -> Option<usize> {
    let path = path.split('?').next().unwrap_or(path);
    let pattern_segments: Vec<&str> = pattern.split('/').collect();
    let path_segments: Vec<&str> = path.split('/').collect();
    let mut statics = 0;
    for (i, segment) in pattern_segments.iter().enumerate() {
        if segment.starts_with("{*") {
            return (path_segments.len() > i && !path_segments[i].is_empty()).then_some(statics);
        }
        let part = path_segments.get(i)?;
        if let (Some(open), Some(close)) = (segment.find('{'), segment.rfind('}')) {
            let (prefix, suffix) = (&segment[..open], &segment[close + 1..]);
            if !(part.len() > prefix.len() + suffix.len()
                && part.starts_with(prefix)
                && part.ends_with(suffix))
            {
                return None;
            }
            if !prefix.is_empty() || !suffix.is_empty() {
                statics += 1;
            }
        } else if segment == part {
            statics += 1;
        } else {
            return None;
        }
    }
    (pattern_segments.len() == path_segments.len()).then_some(statics)
}

/// One row per route that no row above covers (hosted tenancy part 11):
/// its method, and its path with B's ids where it takes them (`{item}`,
/// `{rev}`, `{comment}`, `{tag}`, `{category}`), the fixture type
/// (`{type}`), or an id nothing has (`{none}`). A `GET` row is asked by the
/// network administrator on A, any other by A's own owner, with an empty
/// JSON body: either way B must not show, and nothing may answer `5xx`.
const ROUTE_ROWS: &[(&str, &str)] = &[
    // The network administrator's site screens: on a site's host they are
    // the site's not found page, for everyone (`network_sites_admin_test`).
    ("GET", "/admin/network/sites"),
    ("GET", "/admin/network/sites/{site}"),
    ("GET", "/admin/network/overview"),
    ("GET", "/admin/network/plugins"),
    ("GET", "/admin/network/limits"),
    ("POST", "/admin/network/sites/{site}/domains"),
    ("POST", "/admin/network/sites/{site}/domains/primary"),
    ("POST", "/admin/network/sites/{site}/domains/remove"),
    ("POST", "/admin/network/sites/{site}/members"),
    ("POST", "/admin/network/sites/{site}/members/remove"),
    ("POST", "/admin/network/sites/{site}/status"),
    ("POST", "/admin/network/sites/{site}/plugins/assign"),
    ("POST", "/admin/network/sites/{site}/plugins/unassign"),
    ("GET", "/_theme/bg4j-missing"),
    ("GET", "/_theme/preview"),
    ("GET", "/_theme/preview.css"),
    ("GET", "/admin"),
    ("GET", "/admin/appearance"),
    ("GET", "/admin/appearance/customise"),
    ("GET", "/admin/appearance/customise/accent"),
    ("GET", "/admin/appearance/overview"),
    ("GET", "/admin/appearance/stock/screenshot"),
    ("GET", "/admin/config"),
    ("GET", "/admin/config/formats"),
    ("GET", "/admin/config/formats/add"),
    ("GET", "/admin/config/formats/plain_text/delete"),
    ("GET", "/admin/config/formats/plain_text/edit"),
    ("GET", "/admin/config/image-styles"),
    ("GET", "/admin/config/image-styles/add"),
    ("GET", "/admin/config/image-styles/preview"),
    ("GET", "/admin/config/image-styles/sets/add"),
    ("GET", "/admin/config/image-styles/sets/{none}/delete"),
    ("GET", "/admin/config/image-styles/sets/{none}/edit"),
    ("GET", "/admin/config/image-styles/{none}/delete"),
    ("GET", "/admin/config/image-styles/{none}/edit"),
    ("GET", "/admin/config/languages"),
    ("GET", "/admin/config/languages/add"),
    ("GET", "/admin/config/languages/it/delete"),
    ("GET", "/admin/config/languages/it/edit"),
    ("GET", "/admin/config/media"),
    ("GET", "/admin/config/overview"),
    ("GET", "/admin/config/pathauto"),
    ("POST", "/admin/config/pathauto/regenerate"),
    ("GET", "/admin/config/people/security"),
    ("GET", "/admin/config/performance"),
    ("GET", "/admin/config/plugins"),
    ("GET", "/admin/config/redirects"),
    ("GET", "/admin/config/redirects/add"),
    ("GET", "/admin/config/redirects/{none}/delete"),
    ("GET", "/admin/config/redirects/{none}/edit"),
    ("GET", "/admin/config/oauth"),
    ("GET", "/admin/config/oauth/{none}/revoke"),
    ("GET", "/admin/config/webhooks"),
    ("GET", "/admin/config/webhooks/add"),
    ("GET", "/admin/config/webhooks/{none}/delete"),
    ("GET", "/admin/config/webhooks/{none}/deliveries"),
    ("GET", "/admin/config/webhooks/{none}/edit"),
    ("GET", "/admin/config/search"),
    ("POST", "/admin/config/search/semantic/backfill"),
    ("GET", "/admin/config/search/semantic"),
    ("GET", "/admin/config/site"),
    ("POST", "/admin/config/site/maintenance"),
    ("POST", "/admin/config/site/test-email"),
    ("GET", "/admin/confirm"),
    ("GET", "/admin/content/add"),
    ("GET", "/admin/content/add/{type}"),
    ("POST", "/admin/content/bulk"),
    ("GET", "/admin/content/comments/settings"),
    ("POST", "/admin/content/comments/{comment}/approve"),
    ("GET", "/admin/content/comments/{comment}/delete"),
    ("POST", "/admin/content/comments/{comment}/spam"),
    ("POST", "/admin/content/comments/{comment}/unpublish"),
    ("GET", "/admin/content/files"),
    ("GET", "/admin/content/files/{none}"),
    ("GET", "/admin/content/files/{none}/delete"),
    ("GET", "/admin/content/overview"),
    ("GET", "/admin/content/stages"),
    ("GET", "/admin/content/stages/{none}"),
    ("GET", "/admin/content/stages/{none}/compare/item:{item}"),
    ("GET", "/admin/content/stages/{none}/discard/item:{item}"),
    ("GET", "/admin/content/stages/{none}/publishes/{none}"),
    (
        "GET",
        "/admin/content/stages/{none}/publishes/{none}/compare/{item}",
    ),
    ("GET", "/admin/content/stages/{none}/publishes/{none}/undo"),
    ("GET", "/admin/content/{item}/clone"),
    ("POST", "/admin/content/{item}/clone"),
    ("GET", "/admin/content/{item}/translate"),
    ("GET", "/admin/content/{item}/translate/it"),
    ("POST", "/admin/content/{item}/translate/it/delete"),
    ("GET", "/admin/content/{item}/translate/it/delete-for-good"),
    ("POST", "/admin/content/{item}/translate/it/delete-for-good"),
    ("POST", "/admin/content/{item}/translate/it/revert/{rev}"),
    ("GET", "/admin/content/{item}/translate/it/revisions"),
    (
        "GET",
        "/admin/content/{item}/translate/it/revisions/compare?from={rev}&to={rev}",
    ),
    ("GET", "/admin/content/{item}/translate/it/revisions/{rev}"),
    ("GET", "/admin/extend"),
    ("GET", "/admin/extend/overview"),
    ("GET", "/admin/gather"),
    ("GET", "/admin/gather/create"),
    ("POST", "/admin/gather/{none}/clone"),
    ("GET", "/admin/gather/{none}/delete"),
    ("GET", "/admin/gather/{none}/edit"),
    ("GET", "/admin/gather/{none}/restore"),
    ("POST", "/admin/gather/{none}/restore"),
    ("POST", "/admin/gather/{none}/save"),
    ("GET", "/admin/mail"),
    ("GET", "/admin/content/media"),
    ("GET", "/admin/media"),
    ("GET", "/media"),
    ("GET", "/admin/people"),
    ("GET", "/admin/people/add"),
    ("GET", "/admin/people/overview"),
    ("GET", "/admin/people/permissions"),
    ("GET", "/admin/people/roles"),
    ("GET", "/admin/people/roles/add"),
    ("GET", "/admin/people/roles/{none}/delete"),
    ("GET", "/admin/people/roles/{none}/edit"),
    ("GET", "/admin/people/rules"),
    ("GET", "/admin/people/rules/add"),
    ("POST", "/admin/people/rules/check"),
    ("GET", "/admin/people/rules/{none}/delete"),
    ("GET", "/admin/people/rules/{none}/edit"),
    ("GET", "/admin/people/who-can"),
    ("GET", "/admin/people/{none}/cancel"),
    ("GET", "/admin/people/{none}/delete"),
    ("GET", "/admin/people/{none}/edit"),
    ("GET", "/admin/plugins"),
    ("POST", "/admin/plugins/toggle"),
    ("GET", "/admin/plugins/{none}/settings"),
    ("POST", "/admin/plugins/{none}/settings"),
    ("GET", "/admin/preferences"),
    ("POST", "/admin/preferences/nav"),
    ("GET", "/admin/proposals"),
    ("GET", "/admin/proposals/{none}"),
    ("POST", "/admin/proposals/{none}/apply"),
    ("POST", "/admin/proposals/{none}/reject"),
    ("GET", "/admin/recovery"),
    ("GET", "/admin/reports"),
    ("GET", "/admin/reports/accessibility"),
    ("GET", "/admin/reports/cron"),
    ("POST", "/admin/reports/cron/queue-runner"),
    ("POST", "/admin/reports/cron/scheduler"),
    ("GET", "/admin/reports/log"),
    ("GET", "/admin/reports/page-not-found"),
    ("GET", "/admin/reports/page-not-found/settings"),
    ("POST", "/admin/reports/page-not-found/settings"),
    ("GET", "/admin/reports/mail"),
    ("GET", "/admin/reports/mail/suppressions"),
    ("POST", "/admin/reports/mail/suppressions/remove"),
    ("GET", "/admin/reports/mail/{none}"),
    ("POST", "/admin/reports/mail/{none}/cancel"),
    ("POST", "/admin/reports/mail/{none}/retry"),
    ("GET", "/admin/reports/overview"),
    ("GET", "/admin/reports/search"),
    ("GET", "/admin/reports/status"),
    ("GET", "/admin/reports/timers"),
    ("GET", "/admin/reports/timers/settings"),
    ("GET", "/admin/reports/timers/{none}/edit"),
    ("GET", "/admin/reports/timers/{none}/pause"),
    ("GET", "/admin/reports/tools"),
    ("GET", "/admin/search"),
    ("GET", "/admin/search/suggest"),
    ("GET", "/admin/stage/current"),
    ("POST", "/admin/stage/select"),
    ("POST", "/admin/stage/switch"),
    ("GET", "/admin/structure"),
    ("GET", "/admin/structure/aliases"),
    ("GET", "/admin/structure/aliases/add"),
    ("GET", "/admin/structure/aliases/{none}/delete"),
    ("GET", "/admin/structure/aliases/{none}/edit"),
    ("GET", "/admin/structure/categories/add"),
    ("GET", "/admin/structure/categories/{category}/tags/add"),
    ("GET", "/admin/structure/menus"),
    ("GET", "/admin/structure/menus/add"),
    ("GET", "/admin/structure/menus/main"),
    ("GET", "/admin/structure/menus/main/add"),
    ("GET", "/admin/structure/menus/main/delete"),
    ("GET", "/admin/structure/menus/main/edit"),
    (
        "GET",
        "/admin/structure/menus/account/override?path=%2Fuser",
    ),
    ("GET", "/admin/structure/menus/main/{none}/delete"),
    ("GET", "/admin/structure/menus/main/{none}/edit"),
    ("GET", "/admin/structure/overview"),
    ("GET", "/admin/structure/records"),
    ("GET", "/admin/structure/records/{type}"),
    ("GET", "/admin/structure/records/{type}/{none}"),
    ("GET", "/admin/structure/stages"),
    ("GET", "/admin/structure/stages/add"),
    ("GET", "/admin/structure/stages/{none}/delete"),
    ("GET", "/admin/structure/stages/{none}/edit"),
    ("GET", "/admin/structure/tiles"),
    ("GET", "/admin/structure/tiles/add"),
    ("GET", "/admin/structure/tiles/{none}/delete"),
    ("GET", "/admin/structure/tiles/{none}/edit"),
    ("GET", "/admin/structure/types"),
    ("GET", "/admin/structure/types/add"),
    ("GET", "/admin/structure/types/{type}/edit"),
    ("GET", "/admin/structure/types/{type}/restore"),
    ("GET", "/admin/structure/types/{type}/fields"),
    ("POST", "/admin/structure/types/{type}/fields/add"),
    ("GET", "/admin/structure/types/{type}/fields/body/delete"),
    ("GET", "/admin/structure/types/{type}/fields/body/edit"),
    ("GET", "/admin/structure/types/{type}/access"),
    ("GET", "/admin/structure/types/{type}/search"),
    ("POST", "/admin/structure/types/{type}/search/add"),
    ("POST", "/admin/structure/types/{type}/search/reindex"),
    ("GET", "/admin/structure/types/{type}/search/restore"),
    ("POST", "/admin/structure/types/{type}/search/restore"),
    ("GET", "/admin/structure/types/{type}/search/body/delete"),
    ("GET", "/admin/system/ai"),
    ("GET", "/admin/system/ai-assistant"),
    ("GET", "/admin/system/ai-budgets"),
    ("GET", "/admin/system/ai-budgets/user/{none}"),
    ("GET", "/admin/system/ai-chat"),
    ("GET", "/admin/system/ai-providers"),
    ("GET", "/admin/system/ai-providers/add"),
    ("POST", "/admin/system/ai-providers/defaults"),
    ("GET", "/admin/system/ai-providers/{none}/delete"),
    ("GET", "/admin/system/ai-providers/{none}/edit"),
    ("POST", "/admin/system/ai-providers/{none}/test"),
    ("POST", "/admin/system/ai/feature/bg4j-missing/on"),
    ("POST", "/admin/system/ai/off"),
    ("POST", "/admin/system/ai/off/confirm"),
    ("POST", "/admin/system/ai/on"),
    ("GET", "/admin/users/{none}/sessions"),
    ("POST", "/admin/users/{none}/sessions/{none}/revoke"),
    ("GET", "/ai/assistant/item"),
    ("GET", "/ai/assistant/item/{item}"),
    ("POST", "/api/v1/ai/assist"),
    ("GET", "/api/v1/assistant/{none}"),
    ("POST", "/api/v1/assistant/{none}/message"),
    ("POST", "/api/v1/assistant/{none}/proposals/{none}/apply"),
    ("POST", "/api/v1/assistant/{none}/proposals/{none}/discard"),
    ("POST", "/api/v1/assistant/{none}/reset"),
    ("POST", "/api/v1/batch"),
    ("GET", "/api/v1/batch/{none}"),
    ("POST", "/api/v1/batch/{none}/cancel"),
    ("POST", "/api/v1/block-editor/preview"),
    ("POST", "/api/v1/block-editor/upload"),
    ("POST", "/api/v1/category"),
    ("POST", "/api/v1/chat"),
    ("GET", "/api/v1/content-types"),
    ("POST", "/api/v1/gather/query"),
    ("POST", "/api/v1/gather/{none}/export"),
    ("GET", "/api/v1/gather-export/{none}/download"),
    ("POST", "/api/v1/lock/break"),
    ("POST", "/api/v1/lock/heartbeat"),
    ("POST", "/api/v1/lock/release"),
    ("GET", "/api/v1/media/browse"),
    ("GET", "/api/v1/openapi.json"),
    ("GET", "/api/v1/page-builder/components"),
    ("POST", "/api/v1/page-builder/preview"),
    ("GET", "/api/v1/query/core.all_items"),
    ("GET", "/api/v1/queue/dlq"),
    ("POST", "/api/v1/queue/dlq/{none}/delete"),
    ("POST", "/api/v1/queue/dlq/{none}/requeue"),
    ("POST", "/api/v1/redirect"),
    ("GET", "/api/v1/redirect/{none}"),
    ("GET", "/api/v1/redirects"),
    ("GET", "/api/v1/search"),
    ("POST", "/api/v1/search/expand"),
    ("POST", "/api/v1/search/followup"),
    ("POST", "/api/v1/search/log"),
    ("POST", "/api/v1/search/summarize"),
    ("GET", "/api/v1/stages"),
    ("POST", "/api/v1/stages/{none}/discard"),
    ("POST", "/api/v1/stages/{none}/publish"),
    ("GET", "/api/v1/stages/{none}/review"),
    ("GET", "/api/v1/stage-publishes/{none}/undo-review"),
    ("POST", "/api/v1/stage-publishes/{none}/undo"),
    ("POST", "/api/v1/tag"),
    ("GET", "/api/v1/tokens"),
    ("DELETE", "/api/v1/tokens/{none}"),
    ("GET", "/api/v1/tools"),
    ("GET", "/api/v1/tools/bg4j-missing"),
    ("GET", "/api/v1/votes/like/item/{item}"),
    ("POST", "/chat/completions"),
    ("POST", "/file/upload"),
    ("GET", "/file/upload-limit"),
    ("GET", "/file/{none}"),
    ("GET", "/files/styles/thumbnail/public/bg4j-missing.txt"),
    ("GET", "/files/public/bg4j-missing.txt"),
    ("GET", "/item/add/{type}"),
    ("GET", "/llms.txt"),
    ("POST", "/messages"),
    ("GET", "/.well-known/oauth-authorization-server"),
    ("GET", "/.well-known/oauth-protected-resource"),
    ("GET", "/.well-known/oauth-protected-resource/mcp"),
    ("GET", "/oauth/authorize"),
    ("POST", "/oauth/authorize"),
    ("POST", "/oauth/register"),
    ("POST", "/oauth/revoke"),
    ("POST", "/oauth/token"),
    ("GET", "/robots.txt"),
    ("GET", "/search"),
    ("GET", "/sitemap-items-1.xml"),
    ("GET", "/sitemap-pages.xml"),
    ("GET", "/sitemap.xml"),
    ("GET", "/static/public/bg4j-missing.txt"),
    ("POST", "/system/ajax"),
    ("GET", "/user"),
    ("GET", "/user/data-export"),
    ("GET", "/user/data-export.json"),
    ("GET", "/user/data-export/{none}/part/1"),
    ("GET", "/user/delete"),
    ("GET", "/user/delete/confirm"),
    ("POST", "/user/delete/passkey/finish"),
    ("POST", "/user/delete/passkey/start"),
    ("POST", "/user/delete/reauth"),
    ("GET", "/user/external/bg4j-missing/callback"),
    ("GET", "/user/external/bg4j-missing/start"),
    ("GET", "/user/connected-apps"),
    ("GET", "/user/linked-accounts"),
    ("GET", "/user/login"),
    ("POST", "/user/login/json"),
    ("GET", "/user/login/verify"),
    ("POST", "/user/login/verify"),
    ("POST", "/user/mail/resubscribe"),
    ("GET", "/user/mail/unsubscribe/bg4j-missing-token"),
    ("GET", "/user/passkeys"),
    ("POST", "/user/passkeys/{none}/rename"),
    ("POST", "/user/passkeys/{none}/revoke"),
    ("POST", "/user/password"),
    ("GET", "/user/password-reset"),
    ("GET", "/user/password-reset/bg4j-missing-token"),
    ("POST", "/user/password/remove"),
    ("GET", "/user/profile"),
    ("GET", "/user/recover"),
    ("POST", "/user/recover/choose"),
    ("POST", "/user/recover/reset"),
    ("POST", "/user/recover/start"),
    ("POST", "/user/recover/verify"),
    ("POST", "/user/recovery-codes/generate"),
    ("GET", "/user/register"),
    ("POST", "/user/register/json"),
    ("GET", "/user/sessions"),
    ("POST", "/user/sessions/revoke-others"),
    ("POST", "/user/sessions/{none}/rename"),
    ("POST", "/user/sessions/{none}/revoke"),
    ("GET", "/user/tokens"),
    ("GET", "/user/two-factor"),
    ("POST", "/user/two-factor/confirm"),
    ("POST", "/user/two-factor/remove"),
    ("POST", "/user/two-factor/setup"),
    ("GET", "/user/verify-email/bg4j-missing-token"),
    ("GET", "/user/verify/bg4j-missing-token"),
    ("POST", "/user/webauthn/login/finish"),
    ("POST", "/user/webauthn/login/start"),
    ("POST", "/user/webauthn/proof/start"),
    ("POST", "/user/webauthn/register/finish"),
    ("POST", "/user/webauthn/register/start"),
    ("GET", "/user/{none}"),
    ("GET", "/user/{none}/cancel"),
    ("GET", "/users/bg4j-missing"),
    // The form handlers of the pages above (coverage is keyed by method):
    // each posts its form with the session's token, so the handler is
    // reached. Asked by A's owner; with B's ids by the network
    // administrator too (`b_form_rows`).
    ("POST", "/admin/appearance"),
    ("POST", "/admin/appearance/customise"),
    ("POST", "/admin/appearance/images"),
    ("POST", "/admin/appearance/preview"),
    ("POST", "/admin/appearance/use"),
    ("POST", "/admin/config/formats/add"),
    ("POST", "/admin/config/formats/plain_text/delete"),
    ("POST", "/admin/config/formats/plain_text/edit"),
    ("POST", "/admin/config/image-styles/add"),
    ("POST", "/admin/config/image-styles/sets/add"),
    ("POST", "/admin/config/image-styles/sets/{none}/delete"),
    ("POST", "/admin/config/image-styles/sets/{none}/edit"),
    ("POST", "/admin/config/image-styles/{none}/delete"),
    ("POST", "/admin/config/image-styles/{none}/edit"),
    ("POST", "/admin/config/languages"),
    ("POST", "/admin/config/languages/add"),
    ("POST", "/admin/config/languages/it/delete"),
    ("POST", "/admin/config/languages/it/edit"),
    ("POST", "/admin/config/media"),
    ("POST", "/admin/config/pathauto"),
    ("POST", "/admin/config/people/security"),
    ("POST", "/admin/config/performance"),
    ("POST", "/admin/config/plugins/off"),
    ("POST", "/admin/config/plugins/on"),
    ("POST", "/admin/config/redirects/add"),
    ("POST", "/admin/config/redirects/{none}/delete"),
    ("POST", "/admin/config/redirects/{none}/edit"),
    ("POST", "/admin/config/oauth/registration"),
    ("POST", "/admin/config/oauth/{none}/revoke"),
    ("POST", "/admin/config/webhooks/add"),
    ("POST", "/admin/config/webhooks/{none}/delete"),
    (
        "POST",
        "/admin/config/webhooks/{none}/deliveries/{none}/redeliver",
    ),
    ("POST", "/admin/config/webhooks/{none}/edit"),
    ("POST", "/admin/config/webhooks/{none}/rotate"),
    ("POST", "/admin/config/webhooks/{none}/test"),
    ("POST", "/admin/config/search"),
    ("POST", "/admin/config/site"),
    ("POST", "/admin/content/add/{type}"),
    ("POST", "/admin/content/comments/settings"),
    ("POST", "/admin/content/comments/{comment}/delete"),
    ("POST", "/admin/content/comments/{comment}/edit"),
    ("POST", "/admin/content/files/{none}/delete"),
    ("POST", "/admin/content/{item}/delete"),
    ("POST", "/admin/content/{item}/edit"),
    ("POST", "/admin/content/{item}/translate/it"),
    ("POST", "/admin/gather/create"),
    ("POST", "/admin/gather/{none}/delete"),
    ("POST", "/admin/network/sites"),
    ("POST", "/admin/network/plugins"),
    ("POST", "/admin/people/add"),
    ("POST", "/admin/people/permissions"),
    ("POST", "/admin/people/roles/add"),
    ("POST", "/admin/people/roles/{none}/delete"),
    ("POST", "/admin/people/roles/{none}/edit"),
    ("POST", "/admin/people/rules/add"),
    ("POST", "/admin/people/rules/{none}/delete"),
    ("POST", "/admin/people/rules/{none}/edit"),
    ("POST", "/admin/people/{none}/cancel"),
    ("POST", "/admin/people/{none}/delete"),
    ("POST", "/admin/people/{none}/edit"),
    ("POST", "/admin/people/{none}/password-reset"),
    ("POST", "/admin/people/{none}/second-factor/reset"),
    ("POST", "/admin/people/{none}/unlock"),
    ("POST", "/admin/preferences"),
    ("POST", "/admin/recovery"),
    ("POST", "/admin/reports/cron"),
    ("POST", "/admin/reports/mail/suppressions"),
    ("POST", "/admin/reports/timers/settings"),
    ("POST", "/admin/reports/timers/{none}/edit"),
    ("POST", "/admin/reports/timers/{none}/cancel"),
    ("POST", "/admin/structure/aliases/add"),
    ("POST", "/admin/structure/aliases/{none}/delete"),
    ("POST", "/admin/structure/aliases/{none}/edit"),
    ("POST", "/admin/structure/categories/add"),
    ("POST", "/admin/structure/categories/{category}/delete"),
    ("POST", "/admin/structure/categories/{category}/edit"),
    ("POST", "/admin/structure/categories/{category}/tags/add"),
    ("POST", "/admin/structure/menus/add"),
    ("POST", "/admin/structure/menus/main/delete"),
    ("POST", "/admin/structure/menus/main/edit"),
    (
        "POST",
        "/admin/structure/menus/account/override?path=%2Fuser",
    ),
    ("POST", "/admin/structure/menus/main/add"),
    ("POST", "/admin/structure/menus/main/{none}/delete"),
    ("POST", "/admin/structure/menus/main/{none}/edit"),
    ("POST", "/admin/content/stages/{none}/confirm"),
    ("POST", "/admin/content/stages/{none}/discard/item:{item}"),
    ("POST", "/admin/content/stages/{none}/publish"),
    ("POST", "/admin/content/stages/{none}/publishes/{none}/undo"),
    ("POST", "/admin/structure/stages/add"),
    ("POST", "/admin/structure/stages/{none}/delete"),
    ("POST", "/admin/structure/stages/{none}/edit"),
    ("POST", "/admin/structure/tags/{tag}/delete"),
    ("POST", "/admin/structure/tags/{tag}/edit"),
    ("POST", "/admin/structure/tiles/add"),
    ("POST", "/admin/structure/tiles/{none}/delete"),
    ("POST", "/admin/structure/tiles/{none}/edit"),
    ("POST", "/admin/structure/types/add"),
    ("POST", "/admin/structure/types/{type}/edit"),
    ("POST", "/admin/structure/types/{type}/restore"),
    (
        "POST",
        "/admin/structure/types/{type}/fields/bg4j_missing/delete",
    ),
    (
        "POST",
        "/admin/structure/types/{type}/fields/bg4j_missing/edit",
    ),
    ("POST", "/admin/structure/types/{type}/access"),
    ("POST", "/admin/structure/types/{type}/search"),
    (
        "POST",
        "/admin/structure/types/{type}/search/bg4j_missing/delete",
    ),
    ("POST", "/admin/system/ai-assistant"),
    ("POST", "/admin/system/ai-budgets"),
    ("POST", "/admin/system/ai-budgets/user/{none}"),
    ("POST", "/admin/system/ai-chat"),
    ("POST", "/admin/system/ai-providers/add"),
    ("POST", "/admin/system/ai-providers/{none}/delete"),
    ("POST", "/admin/system/ai-providers/{none}/edit"),
    ("DELETE", "/api/v1/batch/{none}"),
    ("DELETE", "/api/v1/redirect/{none}"),
    ("PUT", "/api/v1/redirect/{none}"),
    ("POST", "/api/v1/tokens"),
    ("POST", "/mcp"),
    ("POST", "/item/add/{type}"),
    ("POST", "/user/data-export"),
    ("POST", "/user/connected-apps"),
    ("POST", "/user/linked-accounts"),
    ("POST", "/user/mail/unsubscribe/bg4j-missing"),
    ("POST", "/user/password-reset"),
    ("POST", "/user/password-reset/bg4j-missing"),
    ("POST", "/user/profile"),
    ("POST", "/user/recover"),
    ("POST", "/user/register"),
    ("POST", "/user/tokens"),
    ("POST", "/user/{none}/cancel"),
    // Routes of plugins the tests build but this app does not enable
    // (listed from `every_plugin_route_source`): here they answer as any
    // unserved path does, and the row stands for when a site enables them.
    ("GET", "/admin/config/content/doc-ingest"),
    ("POST", "/admin/config/content/doc-ingest"),
    ("POST", "/admin/config/content/doc-ingest/{none}/convert"),
    ("POST", "/admin/config/content/doc-ingest/{none}/remove"),
    ("POST", "/admin/config/content/doc-ingest/{none}/toggle"),
    ("GET", "/admin/config/external-login"),
    ("GET", "/admin/config/external-login/bg4j-missing"),
    ("POST", "/admin/config/external-login/bg4j-missing"),
    ("GET", "/admin/structure/books"),
    ("POST", "/admin/structure/books/create"),
    ("GET", "/admin/structure/books/{item}"),
    ("POST", "/admin/structure/books/{item}/place"),
    ("GET", "/admin/structure/books/{item}/remove"),
    ("POST", "/admin/structure/books/{item}/remove"),
    ("GET", "/admin/structure/group-types"),
    ("POST", "/admin/structure/group-types/add"),
    ("GET", "/admin/structure/group-types/bg4j-missing"),
    ("POST", "/admin/structure/group-types/bg4j-missing"),
    ("GET", "/admin/structure/group-types/bg4j-missing/roles"),
    ("POST", "/admin/structure/group-types/bg4j-missing/roles"),
    ("POST", "/api/v1/tools/bg4j-missing"),
    ("PUT", "/api/v1/votes/up/item/{item}"),
    ("DELETE", "/api/v1/votes/up/item/{item}"),
    ("GET", "/contact"),
    ("POST", "/contact"),
    ("GET", "/group/{none}"),
    ("POST", "/group/{none}/action"),
    ("POST", "/group/{none}/add-member"),
    ("GET", "/group/{none}/content"),
    ("POST", "/group/{none}/create"),
    ("POST", "/group/{none}/invite"),
    ("GET", "/group/{none}/members"),
    ("GET", "/groups"),
    ("GET", "/my-groups"),
];

/// Rows that end or change the session, sent last by A's owner
/// (`site_owner_rows`), in this order.
const SESSION_ROUTE_ROWS: &[(&str, &str)] = &[
    ("POST", "/user/login"),
    ("POST", "/user/delete/confirm"),
    ("POST", "/user/logout"),
    ("GET", "/user/logout"),
];

/// A route row's template with B's ids (or the placeholders) in it.
fn route_path(b: &SiteB, template: &str) -> String {
    template
        .replace("{item}", &b.item.to_string())
        .replace("{rev}", &b.first_revision.to_string())
        .replace("{comment}", &b.comment.to_string())
        .replace("{tag}", &b.tag.to_string())
        .replace("{category}", &b.category)
        .replace("{type}", ITEM_TYPE)
        .replace("{site}", "bg4j-placeholder-site")
        .replace("{none}", "0195c0de-0000-7000-8000-00000000b4a1")
}

/// One route row: a read with no body; a write to a JSON API with an
/// empty JSON body, any other write as its form posts it, with the
/// session's token and no other field.
fn route_row(b: &SiteB, method: &str, template: &str) -> Row {
    let path = route_path(b, template);
    let method = Method::from_bytes(method.as_bytes()).expect("a method");
    let description = format!("route row {method} {template}");
    let reads = method == Method::GET;
    if template.starts_with("/admin/network/") {
        // Not found on a site's host, for everyone (`network_sites_admin_test`).
        if reads {
            row(&description, method, path, Expect::NotFound)
        } else {
            row_form(
                &description,
                method,
                path,
                "_token={token}",
                Expect::Refused,
            )
        }
    } else if template.starts_with("/oauth/") {
        let expect = Expect::NoLeakOrNotRunHere;
        if reads {
            row(&description, method, path, expect)
        } else {
            row_form(&description, method, path, "_token={token}", expect)
        }
    } else if reads {
        row(&description, method, path, Expect::NoLeak)
    } else if template.starts_with("/api/") {
        row_with(&description, method, path, json!({}), Expect::NoLeak)
    } else {
        row_form(&description, method, path, "_token={token}", Expect::NoLeak)
    }
}

/// The [`ROUTE_ROWS`] whose method is `GET` (`reads`) or is not.
fn route_rows(b: &SiteB, reads: bool) -> Vec<Row> {
    ROUTE_ROWS
        .iter()
        .filter(|(method, _)| (*method == "GET") == reads)
        .map(|(method, template)| route_row(b, method, template))
        .collect()
}

/// The kernel forms that act on one of B's things by its id in the path,
/// each with the page on A that renders the same form for A's own thing
/// (`{own_comment}`, `{own_category}`), the form's id, and the fields a
/// real submission adds.
const B_FORMS: &[(&str, &str, &str, &str)] = &[
    (
        "/admin/content/comments/{comment}/approve",
        "/admin/content/comments",
        "comment_actions_form",
        "",
    ),
    (
        "/admin/content/comments/{comment}/spam",
        "/admin/content/comments",
        "comment_actions_form",
        "",
    ),
    (
        "/admin/content/comments/{comment}/unpublish",
        "/admin/content/comments",
        "comment_actions_form",
        "",
    ),
    (
        "/admin/content/comments/{comment}/delete",
        "/admin/content/comments/{own_comment}/delete",
        "comment_delete_form",
        "",
    ),
    (
        "/admin/content/comments/{comment}/edit",
        "/admin/content/comments/{own_comment}/edit",
        "comment_edit_form",
        "body=bg4j+written+from+A&status=0",
    ),
    (
        "/admin/structure/categories/{category}/delete",
        "/admin/structure/categories/{own_category}/delete",
        "category_delete_form",
        "",
    ),
    (
        "/admin/structure/categories/{category}/edit",
        "/admin/structure/categories/{own_category}/edit",
        "category_form",
        "label=bg4j+written+from+A",
    ),
];

/// The [`B_FORMS`], asked by the network administrator on A with the form
/// A renders for its own thing (`own`): a holder of every permission, with
/// a valid token and build id, so only the site filter stands between the
/// handler and B. Each must find nothing (`404`) and leave B as it was
/// (`b_is_intact`); the same form posted to A's own comment is taken. The other form posts naming B's ids look the thing up
/// before their form is checked, and answer `404` with a token alone.
fn b_form_rows(b: &SiteB, own: &SiteB) -> Vec<Row> {
    let mut rows: Vec<Row> = B_FORMS
        .iter()
        .map(|(target, page, form_id, fields)| Row {
            body: Some(RowBody::RenderedForm {
                page: page
                    .replace("{own_comment}", &own.comment.to_string())
                    .replace("{own_category}", &own.category),
                form_id: form_id.to_string(),
                fields: fields.to_string(),
            }),
            ..row(
                &format!("form {form_id} posted to {target} (network administrator)"),
                Method::POST,
                route_path(b, target),
                Expect::NotFound,
            )
        })
        .collect();
    rows.extend(
        ROUTE_ROWS
            .iter()
            .filter(|(method, template)| {
                *method != "GET"
                    && !template.starts_with("/api/")
                    && !B_FORMS.iter().any(|(target, ..)| target == template)
                    && ["{item}", "{rev}", "{comment}", "{tag}", "{category}"]
                        .iter()
                        .any(|id| template.contains(id))
            })
            .map(|(method, template)| {
                let mut row = route_row(b, method, template);
                row.description = format!("{} (network administrator)", row.description);
                row
            }),
    );
    rows
}

/// A site B of placeholder ids: enough to build the rows' paths.
fn placeholder_b() -> SiteB {
    SiteB {
        marker: "bg4jplaceholder".to_string(),
        item: Uuid::nil(),
        first_revision: Uuid::nil(),
        second_revision: Uuid::nil(),
        comment: Uuid::nil(),
        category: "placeholder".to_string(),
        shared_category: "placeholder_shared".to_string(),
        tag: Uuid::nil(),
        shared_tag: Uuid::nil(),
    }
}

#[test]
fn every_route_has_an_isolation_row_or_is_network_wide() {
    run_test(async {
        // Alone: another test's gather registers routes while the list is read.
        let _turn = cache_turn_write().await;
        let app = host_app();
        let (routes, mut problems) = registered_routes(app).await;
        assert!(
            routes.len() > 300,
            "the route listing found too few routes ({}): {routes:?}",
            routes.len()
        );
        let b = placeholder_b();
        let rows: Vec<(String, String)> = read_rows(app, &b)
            .into_iter()
            .chain(site_owner_rows(&b))
            .map(|row| (row.method.to_string(), row.path))
            .collect();
        // Each row covers the one route the router would pick for it: of
        // the routes with its method, the matching pattern with the most
        // static segments.
        let mut covered = std::collections::BTreeSet::new();
        for (method, path) in &rows {
            if let Some((_, route)) = routes
                .iter()
                .filter(|(m, _)| m == method || m == "ANY")
                .filter_map(|route| match_route(&route.1, path).map(|s| (s, route)))
                .max_by_key(|(statics, _)| *statics)
            {
                covered.insert(route.clone());
            }
        }
        let network_wide: std::collections::BTreeSet<&str> =
            NETWORK_WIDE_ROUTES.iter().map(|(path, _)| *path).collect();
        let missing: Vec<&Route> = routes
            .iter()
            .filter(|route| !covered.contains(*route) && !network_wide.contains(route.1.as_str()))
            .collect();
        for (method, path) in &missing {
            problems.push(format!(
                "{method} {path}: no isolation row, and not network wide"
            ));
        }
        println!(
            "route coverage: {} routes, {} covered by {} rows, {} network wide",
            routes.len(),
            covered.len(),
            rows.len(),
            network_wide.len()
        );
        assert!(
            problems.is_empty(),
            "{} route problem(s):\n{}",
            problems.len(),
            problems.join("\n")
        );
    });
}

/// Writes and pages a site's own owner may try on site A against B's ids,
/// judged with the owner's session: a site role must never reach B, and
/// never a network action.
fn site_owner_rows(b: &SiteB) -> Vec<Row> {
    let mut rows = route_rows(b, false);
    // A site role is refused every network page and every write on B: only
    // the account's own preferences and pages answer it, and the form that
    // adds an item to A, which an owner may use for every type A has.
    for row in &mut rows {
        let own = row.path.starts_with("/admin/preferences")
            || row.path.starts_with("/admin/content/add/");
        if row.path.starts_with("/admin/") && !own && matches!(row.expect, Expect::NoLeak) {
            row.expect = Expect::Refused;
        }
        // An owner works in their own site's stages and Live: a stage the site does
        // not have is refused.
        if row.path == "/admin/stage/select" {
            row.body = Some(RowBody::Form(route_path(
                b,
                "_token={token}&stage_id={none}",
            )));
        }
    }
    // Last, as they change or end the session the rows before them use.
    rows.extend(
        SESSION_ROUTE_ROWS
            .iter()
            .map(|(method, template)| route_row(b, method, template)),
    );
    rows
}

// ---------------------------------------------------------------------------
// Host mode at scale (hosted tenancy part 11, BG4j): 1,000 sites cost no
// statement per request, and a write on one site leaves the others' cached
// entries in use. The figures it prints are the design doc's measured ones.

const SCALE_NETWORK_HOST: &str = "network.bg4j-scale.invalid";
const SCALE_BASE_DOMAIN: &str = "bg4j-scale.invalid";
const SCALE_SITES: usize = 1_000;

static SCALE_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static SCALE_DEFAULT_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// An app of its own, so the metrics it reads are its requests alone, on a
/// Redis database of its own ([`scale_redis_db`]). Built only in a process
/// measuring alone ([`scale_measurement`]).
fn scale_app(host: bool) -> &'static TestApp {
    let cell = if host { &SCALE_APP } else { &SCALE_DEFAULT_APP };
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async move {
                // A start reads which plugins are enabled, then what is known of
                // those it could not load. A test beside this one (another copy of
                // this program in the flake gate) that removes its fixture's row
                // between the two leaves an enabled plugin nothing is known of,
                // and this app would hide every field from visitors for good: its
                // item pages would not look for what refers to the item, and the
                // other app's would. Such a start is made again.
                for _ in 0..20 {
                    let app = TestApp::with_config(|config| {
                        // The timing layer keeps each statement's text.
                        config.runtime.profile_fingerprints = true;
                        // No other test's generation bump reaches these apps.
                        config.redis_url = scale_redis_url();
                        if host {
                            config.runtime.tenant_resolution = TenantResolution::Host;
                            config.runtime.network_host = Some(SCALE_NETWORK_HOST.to_string());
                            config.runtime.base_domain = Some(SCALE_BASE_DOMAIN.to_string());
                        }
                    })
                    .await;
                    if !app.state.items().field_guard_missing() {
                        return app;
                    }
                }
                panic!("an enabled plugin that may guard fields is missing at every start");
            })
        })
        .join()
        .expect("scale test app init thread panicked")
    })
}

/// The value of the metric line starting with `prefix` (name and labels).
fn metric(app: &TestApp, prefix: &str) -> f64 {
    app.state
        .metrics()
        .encode()
        .lines()
        .find_map(|line| line.strip_prefix(prefix)?.trim().parse().ok())
        .unwrap_or(0.0)
}

/// An anonymous GET of `path` on `host`: its status and the statements it
/// ran, as the timing layer left them on the response.
async fn anonymous_get_profiled(
    app: &TestApp,
    host: &str,
    path: &str,
) -> (StatusCode, Vec<String>) {
    let response = app
        .request(
            Request::get(path)
                .header(header::HOST, host)
                .header("x-forwarded-for", "198.51.100.77")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    let statements = response
        .extensions()
        .get::<trovato_kernel::telemetry::RequestProfileSnapshot>()
        .map(|snapshot| snapshot.statements.clone())
        .unwrap_or_default();
    let _ = text_of(response).await;
    (status, statements)
}

/// The status of an anonymous GET of `path` on `host`.
async fn anonymous_get(app: &TestApp, host: &str, path: &str) -> StatusCode {
    anonymous_get_profiled(app, host, path).await.0
}

/// The statements of a warm anonymous request: `path` asked once to warm
/// the caches, then `times` more, each of which must carry its profile.
/// Returns the statements of the count most of them ran, and every sample's
/// statements in the order they ran.
async fn warm_statements(
    app: &TestApp,
    host: &str,
    path: &str,
    times: usize,
) -> (Vec<String>, Vec<Vec<String>>) {
    assert_eq!(
        anonymous_get(app, host, path).await,
        StatusCode::OK,
        "{host}{path}"
    );
    let mut samples: Vec<Vec<String>> = Vec::with_capacity(times);
    for _ in 0..times {
        let (status, statements) = anonymous_get_profiled(app, host, path).await;
        assert_eq!(status, StatusCode::OK, "{host}{path}");
        // No profile is no measurement: the check would pass on nothing.
        assert!(
            !statements.is_empty(),
            "{host}{path}: the request carried no statement profile"
        );
        samples.push(statements);
    }
    // A background poll can land in a request or two: the count most
    // requests run is the page's, so a statement on most requests shows.
    let mut counts: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
    for sample in &samples {
        *counts.entry(sample.len()).or_default() += 1;
    }
    let (usual, _) = counts
        .iter()
        .max_by_key(|(len, n)| (**n, std::cmp::Reverse(**len)))
        .expect("at least one sample");
    let usual = samples
        .iter()
        .find(|sample| sample.len() == *usual)
        .expect("a sample of the usual length")
        .clone();
    (usual, samples)
}

/// The statements of `these` left over once each of `those` has taken away
/// one statement of the same text: what one request ran and the other did
/// not, so a failing comparison names its extra statement.
fn statements_missing_from(these: &[String], those: &[String]) -> Vec<String> {
    let mut left: Vec<&String> = those.iter().collect();
    these
        .iter()
        .filter(
            |statement| match left.iter().position(|other| other == statement) {
                Some(at) => {
                    left.swap_remove(at);
                    false
                }
                None => true,
            },
        )
        .cloned()
        .collect()
}

/// The item type of the measured posts, one per measuring process. Not the
/// fixture type the other tests share: the group tests hold network group
/// types over that one, which make every item page of it on every site read
/// its group facts while they last, and the last test of a process to use it
/// removes it, which a process measuring alone would do under the others.
static SCALE_ITEM_TYPE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// [`SCALE_ITEM_TYPE`]'s name, made on first use.
fn scale_item_type() -> &'static str {
    SCALE_ITEM_TYPE
        .get_or_init(|| format!("bg4j_scale_{}", &Uuid::now_v7().simple().to_string()[24..]))
}

/// [`scale_item_type`] stored and known to each of `apps`, removed when the
/// test ends, after the posts made later.
async fn ensure_scale_item_type(apps: &[&TestApp]) {
    let name = scale_item_type();
    let Some(first) = apps.first() else {
        return;
    };
    let db = first.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(name)
            .execute(&db)
            .await;
    });
    // A deadlock with another process's item type write (see
    // `ensure_item_type`) is retried.
    for attempt in 1.. {
        let seeded = sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, 'BG4j scale post', 'Thousand sites fixture type', true, 'Title', 'core', \
             '{}'::jsonb) ON CONFLICT (type) DO NOTHING",
        )
        .bind(name)
        .execute(&first.db)
        .await;
        match seeded {
            Ok(_) => break,
            Err(e) if ended_a_deadlock(&e) && attempt < 5 => continue,
            Err(e) => panic!("seed the scale item type: {e:?}"),
        }
    }
    for app in apps {
        app.state
            .content_types()
            .replace(
                name,
                "BG4j scale post",
                Some("Thousand sites fixture type"),
                json!({ "fields": [] }),
            )
            .await
            .ok();
    }
}

/// A published post of [`scale_item_type`] by `author` on `site`, or on the
/// single site (promoted, as [`create_item`] makes them) with `None`.
async fn scale_post(app: &TestApp, site: Option<Uuid>, title: &str, author: Uuid) -> Uuid {
    // An account belongs to one site, so a site's post names the author's
    // account there (removed with the site).
    let author = match site {
        Some(site) => app.account_on(site, author).await,
        None => author,
    };
    let context = admin_context();
    let create = app.state.items().create(
        CreateItem {
            item_type: scale_item_type().to_string(),
            title: title.to_string(),
            author_id: author,
            status: Some(1),
            promote: Some(i16::from(site.is_none())),
            sticky: Some(0),
            fields: Some(json!({})),
            stage_id: Some(LIVE_STAGE_ID),
            language: Some("en".to_string()),
            log: Some("tenant isolation test".to_string()),
        },
        &context,
    );
    match site {
        Some(site) => tenant_scope::scope(scope_of(site), create).await,
        None => create.await,
    }
    .expect("a scale post")
    .id
}

/// This process's resident memory in KiB.
fn resident_kib() -> u64 {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("run ps");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

/// Two reads of each post in `items` (on `hosts`, a fixed stride apart)
/// with a write before every tenth read, each in the post's own site
/// (`scopes`): the writes made and the item cache's hits and misses.
async fn mixed_load(
    app: &TestApp,
    hosts: &[String],
    items: &[Uuid],
    scopes: &[Option<Uuid>],
) -> (usize, f64, f64) {
    let hits = || metric(app, "cache_hits_total{cache=\"item\"}");
    let misses = || metric(app, "cache_misses_total{cache=\"item\"}");
    let (hits_before, misses_before) = (hits(), misses());
    let count = items.len();
    let mut writes = 0;
    for step in 0..(2 * count) {
        // A fixed stride visits every post, in an order unlike the seed's.
        let n = (step * 389) % count;
        if step % 10 == 0 {
            let context = admin_context();
            let write = app.state.items().update(
                items[n],
                trovato_kernel::models::UpdateItem {
                    title: Some(format!("bg4j scale post {n}, written {step}")),
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &context,
            );
            match scopes[n] {
                Some(site) => tenant_scope::scope(scope_of(site), write).await,
                None => write.await,
            }
            .expect("a write");
            writes += 1;
        }
        assert_eq!(
            anonymous_get(app, &hosts[n], &format!("/item/{}", items[n])).await,
            StatusCode::OK
        );
    }
    (writes, hits() - hits_before, misses() - misses_before)
}

/// A site's request on a network of 1,000 sites runs the statements a single
/// site's runs: none added by host mode, none added per site.
#[test]
fn a_thousand_sites_cost_no_statement_per_request() {
    count_statements();
    run_test(scale_measurement(
        "a_thousand_sites_cost_no_statement_per_request",
        SCALE_SITES,
        false,
        |_| {},
    ));
}

/// The thousand sites measurement counts its own requests' statements, not
/// what the tests beside it do. It runs here on ten sites (what it proves does
/// not depend on how many), and two neighbours run for as long as it does:
///
/// - one does what every item update, URL alias and menu write of the other
///   tests does (empty the process's config menu cache and bump the `Menus`
///   generation for every server) every 25 ms, more often than a sample
///   takes, so a clear that reached the measurement lands in every sample;
/// - one holds a public network group type over the fixture item type, as
///   the group tests of this file do for seconds at a time, which makes every
///   item page of that type on every site read its group facts.
///
/// Every sample of every warm page the measurement takes must have read its
/// menus from the cache, and every sample of a page showing only its own
/// posts no group facts. It failed
/// with every warm page reading `menu_link` while the measurement shared the
/// process and the Redis of the tests beside it, and with the pages of its
/// posts reading group facts while those posts were of the fixture item type
/// the group tests use (B575j).
#[test]
fn a_neighbours_cache_clears_never_reach_the_thousand_sites_measurement() {
    const NAME: &str = NEIGHBOUR_TEST;
    count_statements();
    run_test(async {
        /// Stops the neighbour however the measurement ends, a panic included.
        struct Stop(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Stop {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let stop = Stop(std::sync::Arc::default());
        // The neighbours run where the tests beside the measurement run,
        // never in a process measuring alone.
        let _turn = if measuring_alone(NAME) {
            None
        } else {
            let app = host_app();
            let turn = cache_turn_read().await;
            NETWORK_GROUP_TYPES.hold().await;
            ensure_item_type(app).await;
            let network_type = group_type_name(app, "b575j");
            app.state
                .groups()
                .save_type(&group_type_named(&network_type, GroupVisibility::Public))
                .await
                .expect("save the neighbour's network group type");
            Some(turn)
        };
        let neighbour = (!measuring_alone(NAME)).then(|| {
            let stop = stop.0.clone();
            tokio::spawn(async move {
                let mut clears = 0u64;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    trovato_kernel::menu::invalidate_config_menus();
                    clears += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
                clears
            })
        });
        // What it proves holds on any number of sites; ten keep it from
        // loading the database the tests beside it time their writes on.
        scale_measurement(NAME, 10, false, |pages| {
            for (page, sample, statements) in pages.every_sample() {
                assert!(
                    !statements
                        .iter()
                        .any(|statement| statement.contains(" from menu_link ")),
                    "the warm {page} read its menus again on sample {sample}, so a \
                     neighbour's cache clear reached the measurement: {statements:#?}"
                );
                // The single site's front page lists every promoted item of
                // the single site, the other tests' among them, so whether it
                // reads group facts is theirs to decide; every other page
                // shows only the measurement's own posts.
                if page == SINGLE_SITE_FRONT_PAGE {
                    continue;
                }
                assert!(
                    !statements
                        .iter()
                        .any(|statement| statement.contains(" from group_relationship ")),
                    "the warm {page} read group facts on sample {sample}, so a \
                     neighbour's group type reached the measurement: {statements:#?}"
                );
            }
        })
        .await;
        drop(stop);
        if let Some(neighbour) = neighbour {
            let clears = neighbour.await.expect("the neighbour ran");
            assert!(clears > 0, "the neighbour cleared nothing");
        }
    });
}

/// The design doc's measured figures (hosted tenancy part 11): the item
/// cache's hit rate with writes spread over 1,000 sites, against a single
/// site under the same load, and the memory each site costs. A benchmark,
/// run by hand as `scripts/bench.sh` is (it takes minutes and prints what it
/// measured); it asserts what the test above does.
#[test]
#[ignore = "a benchmark: cargo test --test tenant_isolation_test -- --ignored --nocapture"]
fn measure_a_thousand_sites() {
    count_statements();
    run_test(scale_measurement(BENCHMARK_TEST, SCALE_SITES, true, |_| {}));
}

/// [`ScaleStatements::WARM_PAGES`]'s name for the single site's front page.
const SINGLE_SITE_FRONT_PAGE: &str = "single site front page";

/// The warm statements [`scale_run`] compared.
struct ScaleStatements {
    /// Every sample of each page, in [`Self::WARM_PAGES`] order.
    samples: [Vec<Vec<String>>; 5],
}

impl ScaleStatements {
    /// The warm pages measured, by name.
    const WARM_PAGES: [&'static str; 5] = [
        "single site item page",
        SINGLE_SITE_FRONT_PAGE,
        "first site's item page",
        "first site's front page",
        "last site's item page",
    ];

    /// Every sample of every warm page measured, with the page's name and the
    /// sample's number: not only the count most samples ran, so a cache clear
    /// that reached a few samples shows as well as one that reached most.
    fn every_sample(&self) -> impl Iterator<Item = (&'static str, usize, &Vec<String>)> {
        Self::WARM_PAGES
            .into_iter()
            .zip(&self.samples)
            .flat_map(|(page, samples)| {
                samples
                    .iter()
                    .enumerate()
                    .map(move |(n, statements)| (page, n + 1, statements))
            })
    }
}

/// What a process measuring alone prints, with the test's name, once its
/// measurement and check have passed (see [`scale_measurement`]).
const MEASURED: &str = "scale measurement passed:";

/// The environment variable naming the test a process was started to
/// measure alone (see [`scale_measurement`]).
const MEASURE_ALONE_ENV: &str = "TROVATO_TEST_MEASURE_ALONE";

/// The test that measures beside a neighbour clearing caches.
const NEIGHBOUR_TEST: &str = "a_neighbours_cache_clears_never_reach_the_thousand_sites_measurement";

/// The benchmark that measures as the thousand sites test does.
const BENCHMARK_TEST: &str = "measure_a_thousand_sites";

/// The Redis database the measurement for the test `name` uses: not the one
/// the other tests share (their writes bump its cache generations), not the
/// generation tests' (12) and not the performance tests' (13). Each
/// measurement has its own, because they can run at once (the benchmark
/// beside the others under `--include-ignored`) and each empties its
/// database before and after it measures. `scripts/test-all.sh` keeps its
/// lanes below all of them.
fn scale_redis_db_for(name: &str) -> u32 {
    match name {
        NEIGHBOUR_TEST => 15,
        BENCHMARK_TEST => 11,
        _ => 14,
    }
}

/// [`scale_redis_db_for`] the test this process measures alone.
fn scale_redis_db() -> u32 {
    scale_redis_db_for(&std::env::var(MEASURE_ALONE_ENV).unwrap_or_default())
}

/// Measurements that can run at the same time never share a Redis database,
/// which each empties, nor take one the other tests of the suite use.
#[test]
fn every_scale_measurement_has_a_redis_database_of_its_own() {
    let measurements = [
        "a_thousand_sites_cost_no_statement_per_request",
        NEIGHBOUR_TEST,
        BENCHMARK_TEST,
    ];
    let databases: std::collections::BTreeSet<u32> = measurements
        .iter()
        .map(|name| scale_redis_db_for(name))
        .collect();
    assert_eq!(
        databases.len(),
        measurements.len(),
        "two measurements share a Redis database: {databases:?}"
    );
    for db in databases {
        // 12 and 13 are the generation and performance tests'; 1 to 10 the
        // lanes of `scripts/test-all.sh`; 0 the default.
        assert!(
            (11..=15).contains(&db) && db != 12 && db != 13,
            "Redis database {db} is another test's or a test lane's"
        );
    }
}

/// Set in the process [`a_suite_on_a_redis_database_the_measurements_empty_is_refused`]
/// starts, which builds the app of this file and nothing else.
const BUILD_APP_ONLY_ENV: &str = "TROVATO_TEST_BUILD_APP_ONLY";

/// A suite whose `REDIS_URL` names a database the measurements empty is
/// refused as its app is built, with the reason. It used to run,
/// and the measurement beside it deleted every session in it: the site owner
/// of `a_site_owner_on_site_a_reaches_neither_site_b_nor_the_network` was
/// refused `/user/profile` part way through its rows, as a visitor is
/// (B575bk).
#[test]
fn a_suite_on_a_redis_database_the_measurements_empty_is_refused() {
    if std::env::var_os(BUILD_APP_ONLY_ENV).is_some() {
        host_app();
        return;
    }
    let exact =
        name_in_this_binary("a_suite_on_a_redis_database_the_measurements_empty_is_refused");
    for measurement in [
        "a_thousand_sites_cost_no_statement_per_request",
        NEIGHBOUR_TEST,
        BENCHMARK_TEST,
    ] {
        let db = scale_redis_db_for(measurement);
        let output =
            std::process::Command::new(std::env::current_exe().expect("the test binary's path"))
                .args([exact.as_str(), "--exact", "--nocapture"])
                .env(BUILD_APP_ONLY_ENV, "1")
                .env("REDIS_URL", redis_url_on(db))
                .output()
                .expect("start a suite on the measurement's database");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success()
                && said.contains(&format!("REDIS_URL names Redis database {db},")),
            "a suite on Redis database {db}, which {measurement} empties, was not refused: {said}"
        );
    }
}

/// Every database kept for one test is refused, and no other is: a server may
/// have more than 16.
#[test]
fn a_suite_is_refused_on_exactly_the_reserved_redis_databases() {
    let refused: Vec<u32> = (0..=20)
        .filter(|db| {
            let url = format!("redis://127.0.0.1:6379/{db}");
            std::panic::catch_unwind(|| common::refuse_a_reserved_redis_database(&url)).is_err()
        })
        .collect();
    assert_eq!(refused, (6..=15).collect::<Vec<u32>>());
    // A URL that names no database is database 0.
    common::refuse_a_reserved_redis_database("redis://127.0.0.1:6379");
}

/// The name libtest knows the test `name` of this file by: in a CI shard
/// bundle the target is a module of the bundle, and its tests are named under
/// it.
fn name_in_this_binary(name: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, target)) => format!("{target}::{name}"),
        None => name.to_string(),
    }
}

/// `REDIS_URL` with the database number replaced by [`scale_redis_db`].
fn scale_redis_url() -> String {
    redis_url_on(scale_redis_db())
}

/// `REDIS_URL` with the database number replaced by `db`.
fn redis_url_on(db: u32) -> String {
    let base = trovato_test_utils::env::redis_url();
    let (base, query) = base
        .split_once('?')
        .map_or((base.as_str(), None), |(b, q)| (b, Some(q)));
    let after_scheme = base.find("://").map_or(0, |p| p + 3);
    let host_part = match base[after_scheme..].find('/') {
        Some(p) => &base[..after_scheme + p],
        None => base,
    };
    match query {
        Some(q) => format!("{host_part}/{db}?{q}"),
        None => format!("{host_part}/{db}"),
    }
}

/// Empty the measured apps' Redis database ([`scale_redis_db`]): its generation counters, epoch and whatever the
/// measured apps cached.
async fn flush_scale_redis() {
    let client = redis::Client::open(scale_redis_url()).expect("the scale Redis URL");
    let mut conn = client
        .get_multiplexed_async_connection()
        .await
        .expect("the scale Redis");
    let _: () = redis::cmd("FLUSHDB")
        .query_async(&mut conn)
        .await
        .expect("empty the scale Redis database");
}

/// Whether this process is measuring the test `name` alone.
fn measuring_alone(name: &str) -> bool {
    std::env::var(MEASURE_ALONE_ENV).is_ok_and(|alone| alone == name)
}

/// The thousand sites measurement for the test `name`, on a network of
/// `network` sites: [`scale_run`], then `check` on the statements it
/// compared, in a process of its own.
///
/// The measurement compares warm requests, so nothing but its own requests
/// may change what they run. Beside the other tests of this binary that
/// failed three ways (B575j): the config menu cache is one per process, and
/// every item update, URL alias and menu write of theirs empties it at once;
/// their writes bump the cache generations in the Redis they share, which the
/// measured apps' watchers act on; and a network group type the group tests
/// hold over the fixture item type makes every site's item page of that type
/// read its group facts. Any of them lasting through the last site's samples
/// made that site's page one statement longer on most of them. So the test
/// starts this binary again for itself alone (`--exact`, one thread), with its
/// apps on a Redis database of their own and its posts of an item type of
/// their own ([`scale_item_type`]), and fails with that process's output when
/// it fails.
async fn scale_measurement(name: &str, network: usize, full: bool, check: fn(&ScaleStatements)) {
    if measuring_alone(name) {
        // A bump that reached these apps would be acted on before the next
        // sample rather than now and then: none must.
        trovato_kernel::cache::generation::set_poll_interval_for_tests(
            std::time::Duration::from_millis(10),
        );
        flush_scale_redis().await;
        defer_cleanup(|| async { flush_scale_redis().await });
        check(&scale_run(full, network).await);
        println!("{MEASURED} {name}");
        return;
    }
    // The database as every test of this binary finds it, set up before the
    // measuring process starts: on a fresh database the shared app enables
    // its plugins as it starts, and a measuring process started meanwhile
    // would keep what it read half way through for its whole run, on a Redis
    // that never hears the rest.
    let app = host_app();
    // One measuring process at a time on each measured Redis database,
    // across every copy of this binary on the database (the flake gate's
    // two lanes): another measurement's seeding there bumps the generations
    // this one must not hear.
    common::hold_across_processes(
        &app.db,
        &format!(
            "tenant_isolation_test:scale redis {}",
            scale_redis_db_for(name)
        ),
    )
    .await;
    let exact = name_in_this_binary(name);
    let exe = std::env::current_exe().expect("the test binary's path");
    let alone = name.to_string();
    let command = exact.clone();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new(exe)
            .args([
                command.as_str(),
                "--exact",
                "--include-ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(MEASURE_ALONE_ENV, alone)
            .output()
    })
    .await
    .expect("the measurement's process wait panicked")
    .expect("start the measurement's process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    println!("{stdout}");
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "{exact} failed in its own process; its output is above"
    );
    // A name that matched no test would pass on nothing: the measurement
    // says it finished, after its check.
    assert!(
        stdout
            .lines()
            .any(|line| line == format!("{MEASURED} {name}")),
        "the process measuring alone never finished measuring {exact}"
    );
}

/// The statement comparison on a network of `network` sites, and with `full`
/// the measurements.
async fn scale_run(full: bool, network: usize) -> ScaleStatements {
    {
        let host = scale_app(true);
        let single = scale_app(false);
        let (admin, _) = admin_on(host, SCALE_NETWORK_HOST).await;
        ensure_scale_item_type(&[host, single]).await;

        // The single site's own item: the statements a request costs today.
        let single_item = scale_post(single, None, "bg4j scale single site item", admin).await;
        {
            let db = single.db.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(single_item)
                    .execute(&db)
                    .await;
                let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
                    .bind(single_item)
                    .execute(&db)
                    .await;
                let _ = sqlx::query(
                    "DELETE FROM audit_log WHERE entity_type = 'item' AND entity_id = $1",
                )
                .bind(single_item.to_string())
                .execute(&db)
                .await;
            });
        }
        let single_host = "localhost";
        let (single_item_page, single_item_samples) =
            warm_statements(single, single_host, &format!("/item/{single_item}"), 20).await;
        let (single_front, single_front_samples) =
            warm_statements(single, single_host, "/", 20).await;

        // One site first, then 999 more: the count must not move with the
        // number of sites.
        let suffix = &Uuid::now_v7().simple().to_string()[20..];
        let mut sites: Vec<(Uuid, String)> = Vec::with_capacity(network);
        for n in 0..network {
            sites.push((Uuid::now_v7(), format!("bg4j-scale-{n}-{suffix}")));
        }
        {
            let db = host.db.clone();
            let ids: Vec<Uuid> = sites.iter().map(|(id, _)| *id).collect();
            defer_cleanup(move || async move {
                for sql in [
                    // The audit trail the posts wrote, while the posts
                    // still name it.
                    "DELETE FROM audit_log WHERE entity_type = 'item' AND entity_id IN \
                     (SELECT id::text FROM item WHERE tenant_id = ANY($1))",
                    "DELETE FROM url_alias WHERE tenant_id = ANY($1)",
                    "DELETE FROM item_revision WHERE tenant_id = ANY($1)",
                    "DELETE FROM item WHERE tenant_id = ANY($1)",
                    "DELETE FROM site_config WHERE tenant_id = ANY($1)",
                ] {
                    let _ = sqlx::query(sql).bind(&ids).execute(&db).await;
                }
                // One site a statement, so an item type insert in another
                // process (which locks every site's `system` role) never
                // meets this delete holding one site's role and wanting
                // another's: a batch delete deadlocks with it.
                for id in &ids {
                    let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
                        .bind(id)
                        .execute(&db)
                        .await;
                }
                trovato_kernel::cache::generation::bump(
                    trovato_kernel::cache::generation::CacheKind::TenantDomains,
                );
            });
        }
        // The sites and their domains, in two statements: what create_site
        // writes for routing, without 1,000 seeds of the roles an anonymous
        // read never looks at. The site's own `anonymous user` role, which it
        // does read, is seeded by the insert into `tenant` itself.
        let ids: Vec<Uuid> = sites.iter().map(|(id, _)| *id).collect();
        let names: Vec<String> = sites.iter().map(|(_, name)| name.clone()).collect();
        let hosts: Vec<String> = names
            .iter()
            .map(|name| format!("{name}.{SCALE_BASE_DOMAIN}"))
            .collect();
        // Measured once the driver's own lists of the sites exist, so the
        // growth below is the server's, not this test's.
        let memory_before = resident_kib();
        sqlx::query(
            "INSERT INTO tenant (id, name, machine_name, status, created) \
             SELECT id, name, name, TRUE, 0 FROM UNNEST($1::uuid[], $2::text[]) AS t(id, name)",
        )
        .bind(&ids)
        .bind(&names)
        .execute(&host.db)
        .await
        .expect("seed the sites");
        sqlx::query(
            "INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created) \
             SELECT gen_random_uuid(), id, hostname, TRUE, 0 \
             FROM UNNEST($1::uuid[], $2::text[]) AS t(id, hostname)",
        )
        .bind(&ids)
        .bind(&hosts)
        .execute(&host.db)
        .await
        .expect("seed the domains");
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
        wait_for_route(host, &hosts[network - 1], ids[network - 1]).await;
        let memory_routed = resident_kib();

        // A post on every site when measuring, else on the first and last.
        let mut items = vec![Uuid::nil(); network];
        for (n, id) in ids.iter().enumerate() {
            if full || n == 0 || n == network - 1 {
                items[n] =
                    scale_post(host, Some(*id), &format!("bg4j scale post {n}"), admin).await;
            }
        }

        let (site_item_page, site_item_samples) =
            warm_statements(host, &hosts[0], &format!("/item/{}", items[0]), 20).await;
        let (site_front, site_front_samples) = warm_statements(host, &hosts[0], "/", 20).await;
        let last = network - 1;
        let (last_item_page, last_item_samples) =
            warm_statements(host, &hosts[last], &format!("/item/{}", items[last]), 20).await;

        println!(
            "BG4j scale: statements per warm anonymous request: item page {} single site, \
             {} on the first of {network} sites, {} on the last; front page {} single \
             site, {} on a site",
            single_item_page.len(),
            site_item_page.len(),
            last_item_page.len(),
            single_front.len(),
            site_front.len()
        );
        // The same statements, but for the site's own filter in each: one
        // for one, each reading the table the single site's reads.
        let table = |sql: &str| {
            sql.split(" from ")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or(sql)
                .to_string()
        };
        let same = site_item_page.len() == single_item_page.len()
            && site_item_page
                .iter()
                .zip(&single_item_page)
                .all(|(site, single)| {
                    format!("{site} ").contains(&format!(" from {} ", table(single)))
                });
        assert!(
            same,
            "a site's item page runs the statements a single site's runs: \
             {site_item_page:#?} against {single_item_page:#?}"
        );
        assert_eq!(
            last_item_page.len(),
            site_item_page.len(),
            "the statements do not grow with the number of sites: the last site's \
             {last_item_page:#?} against the first site's {site_item_page:#?}; \
             only on the last: {:#?}; only on the first: {:#?}",
            statements_missing_from(&last_item_page, &site_item_page),
            statements_missing_from(&site_item_page, &last_item_page),
        );
        assert!(
            site_front.len() <= single_front.len(),
            "a site's front page runs no more statements than a single site's: \
             {site_front:#?} against {single_front:#?}"
        );
        let measured = ScaleStatements {
            samples: [
                single_item_samples,
                single_front_samples,
                site_item_samples,
                site_front_samples,
                last_item_samples,
            ],
        };
        if !full {
            return measured;
        }

        // Every site read once (its working set warmed), then a mixed load:
        // one write in ten, spread over the sites, each write on its own
        // site, and reads of every site in turn.
        for (n, host_name) in hosts.iter().enumerate() {
            assert_eq!(
                anonymous_get(host, host_name, &format!("/item/{}", items[n])).await,
                StatusCode::OK
            );
        }
        let memory_warm = resident_kib();
        let hits = |app: &TestApp| metric(app, "cache_hits_total{cache=\"item\"}");
        let misses = |app: &TestApp| metric(app, "cache_misses_total{cache=\"item\"}");
        // Reads alone: every site's post again, in the stride's order.
        let (hits_before, misses_before) = (hits(host), misses(host));
        for step in 0..network {
            let n = (step * 389) % network;
            assert_eq!(
                anonymous_get(host, &hosts[n], &format!("/item/{}", items[n])).await,
                StatusCode::OK
            );
        }
        let (hits_reads, misses_reads) = (hits(host) - hits_before, misses(host) - misses_before);
        let read_hit_rate = hits_reads / (hits_reads + misses_reads).max(1.0);
        let site_scopes: Vec<Option<Uuid>> = ids.iter().copied().map(Some).collect();
        let (writes, hits_mixed, misses_mixed) =
            mixed_load(host, &hosts, &items, &site_scopes).await;
        let hit_rate = hits_mixed / (hits_mixed + misses_mixed).max(1.0);

        // The same load on a single site of as many posts, for comparison.
        let mut single_items = Vec::with_capacity(network);
        for n in 0..network {
            let id = scale_post(single, None, &format!("bg4j scale single post {n}"), admin).await;
            let db = single.db.clone();
            defer_cleanup(move || async move {
                // The audit trail its create and the load's updates wrote.
                let _ = sqlx::query(
                    "DELETE FROM audit_log WHERE entity_type = 'item' AND entity_id = $1",
                )
                .bind(id.to_string())
                .execute(&db)
                .await;
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(id)
                    .execute(&db)
                    .await;
                let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
                    .bind(id)
                    .execute(&db)
                    .await;
            });
            single_items.push(id);
        }
        let single_hosts = vec![single_host.to_string(); network];
        for (n, id) in single_items.iter().enumerate() {
            assert_eq!(
                anonymous_get(single, &single_hosts[n], &format!("/item/{id}")).await,
                StatusCode::OK
            );
        }
        let (_, single_hits, single_misses) =
            mixed_load(single, &single_hosts, &single_items, &vec![None; network]).await;
        let single_hit_rate = single_hits / (single_hits + single_misses).max(1.0);

        println!(
            "BG4j scale: item cache hit rate over {network} reads alone, one a site: \
             {:.1}% ({hits_reads} hits, {misses_reads} misses)",
            read_hit_rate * 100.0
        );
        println!(
            "BG4j scale: item cache hit rate under the same load on a single site of \
             {network} posts: {:.1}% ({single_hits} hits, {single_misses} misses)",
            single_hit_rate * 100.0
        );
        println!(
            "BG4j scale: item cache hit rate over {} reads with {writes} writes spread over \
             {network} sites: {:.1}% ({hits_mixed} hits, {misses_mixed} misses)",
            2 * network,
            hit_rate * 100.0
        );
        println!(
            "BG4j scale: resident memory {memory_before} KiB before, {memory_routed} KiB with \
             {network} sites routed (+{:.1} KiB a site), {memory_warm} KiB with each site's \
             post read once (+{:.1} KiB a site)",
            memory_routed.saturating_sub(memory_before) as f64 / network as f64,
            memory_warm.saturating_sub(memory_before) as f64 / network as f64,
        );
        measured
    }
}

/// The writes of [`site_owner_rows`], made by site A's own owner on A's
/// host: a site role never reaches B, and never a network page or action.
#[test]
fn a_site_owner_on_site_a_reaches_neither_site_b_nor_the_network() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let owner = account(app, "bg4j_owner").await;
        let (host_a, _tenant_a) = seed_site(app, "bg4j-oa", owner.id).await;
        let (_host_b, tenant_b) = seed_site(app, "bg4j-ob", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        let cookies = login_as(app, &host_a, &owner.name).await;

        let mut failures = Vec::new();
        for row in site_owner_rows(&b) {
            let (status, body) = send(
                app,
                &host_a,
                &cookies,
                row.method.clone(),
                &row.path,
                row.body.clone(),
            )
            .await;
            if let Some(failure) = judge(&row, status, &body, &b.marker) {
                failures.push(failure);
            }
        }
        failures.extend(b_is_intact(app, &b).await);
        assert!(
            failures.is_empty(),
            "{} owner row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// A site's pages carry its own name and slogan, never another site's, and
/// the network's where the site has set none.
#[test]
fn a_sites_pages_show_its_own_name() {
    run_test(async {
        let app = host_app();
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_site(app, "bg4j-na", admin).await;
        let (host_b, tenant_b) = seed_site(app, "bg4j-nb", admin).await;
        let (host_c, _tenant_c) = seed_site(app, "bg4j-nc", admin).await;
        let mark = &Uuid::now_v7().simple().to_string()[20..];
        let (name_a, name_b) = (format!("Alpha log {mark}"), format!("Beta notes {mark}"));
        let slogan_a = format!("Alpha slogan {mark}");
        use trovato_kernel::models::SiteConfig;
        SiteConfig::set_for_tenant(&app.db, "site_name", json!(name_a), tenant_a)
            .await
            .expect("A's name");
        SiteConfig::set_for_tenant(&app.db, "site_slogan", json!(slogan_a), tenant_a)
            .await
            .expect("A's slogan");
        SiteConfig::set_for_tenant(&app.db, "site_name", json!(name_b), tenant_b)
            .await
            .expect("B's name");
        let network_name = SiteConfig::site_name(&app.db).await.expect("network name");

        let front = |host: String| async move {
            let response = app
                .request(
                    Request::get("/")
                        .header(header::HOST, &host)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            text_of(response).await
        };
        let (a, b, c) = (
            front(host_a.clone()).await,
            front(host_b.clone()).await,
            front(host_c.clone()).await,
        );
        assert!(a.contains(&name_a), "A shows its own name");
        assert!(a.contains(&slogan_a), "A shows its own slogan");
        assert!(!a.contains(&name_b), "A never shows B's name");
        assert!(b.contains(&name_b), "B shows its own name");
        assert!(
            !b.contains(&name_a) && !b.contains(&slogan_a),
            "B never shows A's"
        );
        assert!(
            c.contains(&network_name) && !c.contains(&name_a) && !c.contains(&name_b),
            "a site with no name of its own shows the network's"
        );
    });
}

// ---- BG43a: a config directory loaded into one site ----

use trovato_kernel::config_storage::{
    ConfigEntity, ConfigStorage, DirectConfigStorage, yaml as config_yaml,
};

/// Every per site table a config import writes, and one row per stored row
/// of `tenant`: what "this site is byte for byte as it was" is checked by.
const SITE_TABLE_CHECKSUMS: &[&str] = &[
    "SELECT 'item', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.id), '')) FROM item t WHERE tenant_id = $1",
    "SELECT 'item_revision', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.id), '')) FROM item_revision t WHERE tenant_id = $1",
    "SELECT 'category', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.id), '')) FROM category t WHERE tenant_id = $1",
    "SELECT 'category_tag', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.id), '')) FROM category_tag_rows t WHERE tenant_id = $1",
    "SELECT 'url_alias', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.id), '')) FROM url_alias t WHERE tenant_id = $1",
    "SELECT 'menu', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.name), '')) FROM menu t WHERE tenant_id = $1",
    "SELECT 'menu_link', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.id), '')) FROM item t WHERE kind = 7 AND tenant_id = $1",
    "SELECT 'tile_placement', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.id), '')) FROM tile_placement t WHERE tenant_id = $1",
    "SELECT 'file_managed', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.id), '')) FROM file_managed t WHERE tenant_id = $1",
    "SELECT 'site_gather_query', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.query_id), '')) FROM site_gather_query t WHERE tenant_id = $1",
    "SELECT 'site_item_type', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.type), '')) FROM site_item_type t WHERE tenant_id = $1",
    "SELECT 'site_text_format', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.format), '')) FROM site_text_format t WHERE tenant_id = $1",
    "SELECT 'site_config', count(*), md5(coalesce(string_agg(t::text, ',' ORDER BY t.key), '')) FROM site_config t WHERE tenant_id = $1",
];

/// The row count and checksum of every table in [`SITE_TABLE_CHECKSUMS`] for
/// `tenant`.
async fn site_checksums(app: &TestApp, tenant: Uuid) -> Vec<(String, i64, String)> {
    let mut sums = Vec::new();
    for sql in SITE_TABLE_CHECKSUMS {
        sums.push(
            sqlx::query_as(*sql)
                .bind(tenant)
                .fetch_one(&app.db)
                .await
                .expect("checksum"),
        );
    }
    sums
}

/// One row a config set holds: where it is stored, every row holding its
/// key with that row's site (`NULL` for the network's), and how to remove
/// it wherever it landed.
struct ConfigRow {
    file: String,
    content: serde_json::Value,
    key: String,
    stored: &'static str,
    remove: &'static [&'static str],
}

/// A site's config directory, every name and id unique to this run: an item
/// type with a field, a gather, a text format, a menu link, an alias, a
/// tile, a category with a tag, a variable a site may hold, and an item of
/// the set's own type. Each row is removed when the test ends, wherever an
/// import put it.
fn site_config(app: &TestApp) -> Vec<ConfigRow> {
    let m = short_suffix();
    let (type_name, format) = (format!("bg43a_type_{m}"), format!("bg43a_fmt_{m}"));
    let (gather, category) = (format!("bg43a_gather_{m}"), format!("bg43a_cat_{m}"));
    let variable = format!("theme_settings.bg43a_{m}");
    let (item, tag, alias, link, tile) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let mut definition = listing_gather(&gather, None, &format!("/bg43a-{m}/feed"));
    definition.definition.item_type = Some(type_name.clone());
    let at = 1_767_225_600;
    let rows = vec![
        ConfigRow {
            file: format!("item_type.{type_name}.yml"),
            content: json!({"type": type_name, "label": "BG43a type", "description": null,
                "has_title": true, "title_label": null, "plugin": "core",
                "settings": {"fields": [{"field_name": "field_note",
                    "field_type": {"Text": {"max_length": null}}, "label": "Note"}]}}),
            key: type_name.clone(),
            stored: "SELECT tenant_id FROM site_item_type WHERE type = $1 \
                     UNION ALL SELECT NULL FROM item_type WHERE type = $1",
            remove: &[
                "DELETE FROM site_item_type WHERE type = $1",
                "DELETE FROM item_type WHERE type = $1",
            ],
        },
        ConfigRow {
            file: format!("text_format.{format}.yml"),
            content: json!({"format": format, "name": "BG43a format", "weight": 0,
                "filter": "html", "allowed_tags": ["p"], "allowed_attributes": {},
                "convert_newlines": false, "convert_urls": false}),
            key: format.clone(),
            stored: "SELECT tenant_id FROM site_text_format WHERE format = $1 \
                     UNION ALL SELECT NULL FROM text_format WHERE format = $1",
            remove: &[
                "DELETE FROM site_text_format WHERE format = $1",
                "DELETE FROM text_format WHERE format = $1",
            ],
        },
        ConfigRow {
            file: format!("category.{category}.yml"),
            content: json!({"id": category, "label": "BG43a category", "description": null,
                "hierarchy": 0, "weight": 0}),
            key: category.clone(),
            stored: "SELECT tenant_id FROM category WHERE id = $1",
            remove: &[
                "DELETE FROM item WHERE category_id = $1",
                "DELETE FROM category WHERE id = $1",
            ],
        },
        ConfigRow {
            file: format!("tag.{tag}.yml"),
            content: json!({"id": tag, "category_id": category, "label": "BG43a tag",
                "description": null, "slug": null, "weight": 0, "created": at, "changed": at}),
            key: tag.to_string(),
            stored: "SELECT tenant_id FROM category_tag_rows WHERE id::text = $1",
            remove: &["DELETE FROM category_tag WHERE id::text = $1"],
        },
        ConfigRow {
            file: format!("gather_query.{gather}.yml"),
            content: json!({"query_id": gather, "label": "BG43a gather", "description": null,
                "definition": definition.definition, "display": definition.display,
                "plugin": "core"}),
            key: gather.clone(),
            stored: "SELECT tenant_id FROM site_gather_query WHERE query_id = $1",
            remove: &["DELETE FROM site_gather_query WHERE query_id = $1"],
        },
        ConfigRow {
            file: format!("url_alias.{alias}.yml"),
            content: json!({"id": alias, "source": format!("/item/{item}"),
                "alias": format!("/bg43a-{m}"), "language": "en", "stage_id": LIVE_STAGE_ID,
                "created": at, "changed": at}),
            key: alias.to_string(),
            stored: "SELECT tenant_id FROM url_alias WHERE id::text = $1",
            remove: &["DELETE FROM url_alias WHERE id::text = $1"],
        },
        ConfigRow {
            file: format!("item.{item}.yml"),
            content: json!({"id": item, "type": type_name, "title": format!("BG43a item {m}"),
                "language": "en", "status": 1, "promote": false, "sticky": false,
                "created": at, "changed": at, "fields": {"field_note": [{"value": "note"}]}}),
            key: item.to_string(),
            stored: "SELECT tenant_id FROM item WHERE id::text = $1",
            remove: &[
                "DELETE FROM url_alias WHERE source = '/item/' || $1",
                "DELETE FROM item WHERE id::text = $1",
            ],
        },
        ConfigRow {
            file: format!("tile.{tile}.yml"),
            content: json!({"id": tile, "machine_name": format!("bg43a_tile_{m}"),
                "label": "BG43a tile", "region": "sidebar_first", "tile_type": "static",
                "config": {"body": "BG43a"}, "visibility": {}, "weight": 0, "status": 1,
                "plugin": "core", "stage_id": LIVE_STAGE_ID, "created": at, "changed": at}),
            key: tile.to_string(),
            stored: "SELECT tenant_id FROM tile_placement WHERE id::text = $1",
            remove: &["DELETE FROM item WHERE id::text = $1"],
        },
        ConfigRow {
            file: format!("menu_link.{link}.yml"),
            content: json!({"id": link, "menu_name": "main", "path": format!("/item/{item}"),
                "title": "BG43a link", "weight": 0, "hidden": false, "plugin": "core",
                "stage_id": LIVE_STAGE_ID, "created": at, "changed": at}),
            key: link.to_string(),
            stored: "SELECT tenant_id FROM item WHERE kind = 7 AND id::text = $1",
            remove: &["DELETE FROM item WHERE kind = 7 AND id::text = $1"],
        },
        ConfigRow {
            file: format!("variable.{variable}.yml"),
            content: json!({"key": variable, "value": {"accent": "#123456"}}),
            key: variable.clone(),
            stored: "SELECT tenant_id FROM site_config WHERE key = $1",
            remove: &["DELETE FROM site_config WHERE key = $1"],
        },
    ];
    for row in &rows {
        let (db, key, remove) = (app.db.clone(), row.key.clone(), row.remove);
        defer_cleanup(move || async move {
            for sql in remove {
                let _ = sqlx::query(*sql).bind(&key).execute(&db).await;
            }
        });
    }
    rows
}

/// `rows` written as a config directory. JSON is YAML, so each file is the
/// row's JSON.
fn config_dir(rows: &[ConfigRow]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("config dir");
    for row in rows {
        std::fs::write(dir.path().join(&row.file), row.content.to_string()).expect("config file");
    }
    dir
}

/// The config storage `trovato config` builds, without file storage.
fn config_storage(app: &TestApp) -> DirectConfigStorage {
    DirectConfigStorage::new(app.db.clone())
}

/// `trovato config import <dir> --site <machine name of tenant>`.
async fn import_into(
    app: &TestApp,
    tenant: Uuid,
    dir: &std::path::Path,
    dry_run: bool,
) -> anyhow::Result<config_yaml::ConfigOpResult> {
    let scope = tenant_scope::of_site(&app.db, &machine_name_of(app, tenant).await)
        .await
        .expect("the site's scope");
    let storage = config_storage(app);
    tenant_scope::scope(
        scope,
        config_yaml::import_config(&storage, &app.db, dir, dry_run),
    )
    .await
}

/// The sites holding `row`'s key: `Some(site)`, or `None` for the network.
async fn holders_of(app: &TestApp, row: &ConfigRow) -> Vec<Option<Uuid>> {
    sqlx::query_scalar(row.stored)
        .bind(&row.key)
        .fetch_all(&app.db)
        .await
        .expect("holders")
}

/// A config directory imported into site A lands every row on A, and leaves
/// site B and the network as they were.
#[test]
fn a_config_directory_imported_into_a_site_lands_every_row_on_it() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43a-a", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43a-b", admin).await;
        item_on(app, tenant_b, "BG43a B's own", admin, json!({}))
            .await
            .expect("B's item");
        let rows = site_config(app);
        let dir = config_dir(&rows);
        let b_before = site_checksums(app, tenant_b).await;

        let result = import_into(app, tenant_a, dir.path(), false)
            .await
            .expect("import into A");

        let mut failures = Vec::new();
        for row in &rows {
            let holders = holders_of(app, row).await;
            if holders != vec![Some(tenant_a)] {
                failures.push(format!(
                    "{}: held by {holders:?}, expected A only",
                    row.file
                ));
            }
        }
        if site_checksums(app, tenant_b).await != b_before {
            failures.push("site B changed".to_string());
        }
        if result.skipped != 0 || result.total() != rows.len() {
            failures.push(format!("summary: {result:?}"));
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// An export of site A holds A's own rows and nothing of B's or the
/// network's (not even a network gather A inherits), and importing it into A
/// again changes nothing.
#[test]
fn a_sites_config_export_holds_only_its_rows_and_reimports_unchanged() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43a-xa", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43a-xb", admin).await;
        let (rows_a, rows_b) = (site_config(app), site_config(app));
        import_into(app, tenant_a, config_dir(&rows_a).path(), false)
            .await
            .expect("import into A");
        import_into(app, tenant_b, config_dir(&rows_b).path(), false)
            .await
            .expect("import into B");
        let inherited = bg4l_name("bg43a_net");
        delete_gather_later(app, &inherited);
        app.state
            .gather()
            .ship_query(listing_gather(
                &inherited,
                None,
                &format!("/bg43a-{}/feed", short_suffix()),
            ))
            .await
            .expect("a shipped gather");

        let out = tempfile::tempdir().expect("export dir");
        let scope = tenant_scope::of_site(&app.db, &machine_name_of(app, tenant_a).await)
            .await
            .expect("A's scope");
        tenant_scope::scope(
            scope,
            config_yaml::export_config(&config_storage(app), &app.db, out.path(), false),
        )
        .await
        .expect("export A");
        let files: std::collections::BTreeSet<String> = std::fs::read_dir(out.path())
            .expect("read export")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();

        let mut failures = Vec::new();
        for row in &rows_a {
            if !files.contains(&row.file) {
                failures.push(format!("A's {} not exported", row.file));
            }
        }
        for row in &rows_b {
            if files.contains(&row.file) {
                failures.push(format!("B's {} exported", row.file));
            }
        }
        let a_files: std::collections::BTreeSet<&str> =
            rows_a.iter().map(|r| r.file.as_str()).collect();
        // Beside them, what the site was made with: the records of the standard
        // menus, the tiles that draw them, and a copy of every template.
        let made_with: std::collections::BTreeSet<String> = sqlx::query_scalar(
            "SELECT 'menu.' || name || '.yml' FROM menu WHERE tenant_id = $1 \
             UNION ALL SELECT 'tile.' || id || '.yml' FROM tile_placement \
             WHERE tenant_id = $1 AND id = md5(tenant_id::text || ':' || machine_name)::uuid \
             UNION ALL SELECT kind || '.' || template_id || '.yml' FROM template_origin \
             WHERE tenant_id = $1 AND (kind = 'item_type' \
                   OR (kind = 'category' AND template_id <> 'stages')) \
             UNION ALL SELECT 'gather_query.' || template_id || '.yml' FROM template_origin \
             WHERE tenant_id = $1 AND kind = 'gather'",
        )
        .bind(tenant_a)
        .fetch_all(&app.db)
        .await
        .expect("what A was made with")
        .into_iter()
        .collect();
        assert!(made_with.contains("menu.social.yml"), "{made_with:?}");
        for file in &files {
            if !a_files.contains(file.as_str()) && !made_with.contains(file) {
                failures.push(format!("{file} is not A's own and was exported"));
            }
        }

        let a_before = site_checksums(app, tenant_a).await;
        let again = import_into(app, tenant_a, out.path(), false)
            .await
            .expect("re-import into A");
        if again.total() != 0 || again.unchanged != files.len() {
            failures.push(format!("re-import changed something: {again:?}"));
        }
        if site_checksums(app, tenant_a).await != a_before {
            failures.push("re-import changed A's rows".to_string());
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// Under `--site`, a file of a network only type, a variable no site may
/// hold, and a network row the site inherits as the file says it, are each
/// skipped with a warning naming the file, and nothing is written anywhere.
#[test]
fn a_site_import_skips_what_only_the_network_holds() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43a-skip", admin).await;
        let m = short_suffix();
        let bad_role = Uuid::now_v7();
        let (role, plugin, variable) = (
            Uuid::now_v7(),
            format!("bg43a_plugin_{m}"),
            format!("bg43a_var_{m}"),
        );
        let plain = text_format::find(&app.db, "plain_text")
            .await
            .expect("read formats")
            .expect("the network's plain_text");
        let cases = [
            // As the network holds it: every site inherits it already.
            (
                "text_format.plain_text.yml".to_string(),
                serde_json::to_value(&plain).expect("format json"),
                "SELECT count(*) FROM site_text_format WHERE format = $1",
                "plain_text".to_string(),
            ),
            (
                format!("role.{role}.yml"),
                json!({"id": role, "name": format!("bg43a role {m}"), "created": "2026-01-01T00:00:00Z"}),
                "SELECT count(*) FROM roles WHERE id::text = $1",
                role.to_string(),
            ),
            // Not even a role: skipped unread, never failing the set.
            (
                format!("role.{bad_role}.yml"),
                json!({"nonsense": true}),
                "SELECT count(*) FROM roles WHERE id::text = $1",
                bad_role.to_string(),
            ),
            (
                format!("plugin_status.{plugin}.yml"),
                json!({"name": plugin, "enabled": true}),
                "SELECT count(*) FROM plugin_status WHERE name = $1",
                plugin.clone(),
            ),
            (
                format!("variable.{variable}.yml"),
                json!({"key": variable, "value": "x"}),
                "SELECT count(*) FROM site_config WHERE key = $1",
                variable.clone(),
            ),
        ];
        let a_before = site_checksums(app, tenant_a).await;
        let mut failures = Vec::new();
        for (file, content, stored, key) in cases {
            let dir = tempfile::tempdir().expect("config dir");
            std::fs::write(dir.path().join(&file), content.to_string()).expect("config file");
            match import_into(app, tenant_a, dir.path(), false).await {
                Ok(result) => {
                    if result.skipped != 1 || result.total() != 0 {
                        failures.push(format!("{file}: {result:?}"));
                    }
                    if !result.warnings.iter().any(|w| w.contains(&file)) {
                        failures.push(format!("{file}: no warning names it: {result:?}"));
                    }
                }
                Err(e) => failures.push(format!("{file}: {e:#}")),
            }
            let count: i64 = sqlx::query_scalar(stored)
                .bind(&key)
                .fetch_one(&app.db)
                .await
                .expect("count");
            if count != 0 {
                failures.push(format!("{file}: written ({count} rows)"));
            }
        }
        if site_checksums(app, tenant_a).await != a_before {
            failures.push("site A changed".to_string());
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// Under `--site`, a file whose key another site or the network holds is
/// refused: the import fails naming it, and nothing at all is written. (A
/// UUID another site holds is remapped instead: the BG43b rows below.)
#[test]
fn a_site_import_refuses_an_id_another_site_or_the_network_holds() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43a-ra", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43a-rb", admin).await;
        let rows_b = site_config(app);
        import_into(app, tenant_b, config_dir(&rows_b).path(), false)
            .await
            .expect("import into B");
        let network_gather = bg4l_name("bg43a_refuse");
        delete_gather_later(app, &network_gather);
        let shared = listing_gather(
            &network_gather,
            None,
            &format!("/bg43a-{}/feed", short_suffix()),
        );
        app.state
            .gather()
            .ship_query(shared.clone())
            .await
            .expect("a shipped gather");
        const HELD: &str = "is stored on another site or the network";
        let mut taken: Vec<(String, serde_json::Value, &str)> = rows_b
            .iter()
            .filter(|r| !r.file.starts_with("item_type.") && !r.file.starts_with("text_format."))
            .filter(|r| !r.file.starts_with("variable."))
            // Keyed by a UUID another site holds: remapped, not refused.
            // A category is each site's own of any name (S8).
            // So is a gather (S7), and a tile's machine name with them.
            .filter(|r| {
                !["item.", "url_alias.", "menu_link.", "category.", "gather_query.", "tile."]
                    .iter()
                    .any(|p| r.file.starts_with(p))
            })
            .map(|r| {
                // A tag's id is remapped, and its category is B's, so A has none.
                let refusal = match r.file.split('.').next() {
                    Some("tag") => "not found in import set or database",
                    _ => HELD,
                };
                (r.file.clone(), r.content.clone(), refusal)
            })
            .collect();
        // A new id, naming a row of B's: a menu link under B's link.
        let row_of = |prefix: &str| {
            rows_b
                .iter()
                .find(|r| r.file.starts_with(prefix))
                .expect("B's row")
                .content
                .clone()
        };
        let child = Uuid::now_v7();
        let mut link = row_of("menu_link.");
        link["parent_id"] = link["id"].clone();
        link["id"] = json!(child);
        link["path"] = json!(format!("/bg43a-child-{child}"));
        taken.push((
            format!("menu_link.{child}.yml"),
            link,
            "its parent menu link",
        ));
        // Another site's tile machine name and gather id, and a shipped gather's id:
        // each is A's own, and changes nothing anywhere else.
        let tile = Uuid::now_v7();
        let mut named = row_of("tile.");
        named["id"] = json!(tile);
        let mut b_gather = row_of("gather_query.");
        b_gather["label"] = json!("taken");
        let b_gather_id = b_gather["query_id"].as_str().expect("an id").to_string();
        let own = [
            (format!("tile.{tile}.yml"), named),
            (format!("gather_query.{b_gather_id}.yml"), b_gather),
            (
                format!("gather_query.{network_gather}.yml"),
                json!({"query_id": network_gather, "label": "taken", "description": null,
                    "definition": shared.definition, "display": {"items_per_page": 3},
                    "plugin": "core"}),
            ),
        ];
        // An item type's file is none of these: every site has its own of any name
        // (S5, `site_item_types_own_test`).

        let a_before = site_checksums(app, tenant_a).await;
        let b_before = site_checksums(app, tenant_b).await;
        let mut failures = Vec::new();
        for (file, content, refusal) in taken {
            let dir = tempfile::tempdir().expect("config dir");
            std::fs::write(dir.path().join(&file), content.to_string()).expect("config file");
            match import_into(app, tenant_a, dir.path(), false).await {
                Ok(result) => failures.push(format!("{file}: imported: {result:?}")),
                Err(e) if !format!("{e:#}").contains(refusal) => {
                    failures.push(format!("{file}: not refused as held elsewhere: {e:#}"));
                }
                Err(_) => {}
            }
        }
        if site_checksums(app, tenant_a).await != a_before {
            failures.push("site A changed".to_string());
        }
        for (file, content) in own {
            let dir = tempfile::tempdir().expect("config dir");
            std::fs::write(dir.path().join(&file), content.to_string()).expect("config file");
            if let Err(e) = import_into(app, tenant_a, dir.path(), false).await {
                failures.push(format!("{file}: refused: {e:#}"));
            }
        }
        if site_checksums(app, tenant_b).await != b_before {
            failures.push("site B changed".to_string());
        }
        let label: String =
            sqlx::query_scalar("SELECT label FROM gather_query WHERE query_id = $1")
                .bind(&network_gather)
                .fetch_one(&app.db)
                .await
                .expect("the network gather");
        if label != shared.label {
            failures.push(format!("the network gather was changed: {label}"));
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// `trovato config --site` naming no site, or the network's own site, is
/// refused naming it: the command resolves it before anything is written.
#[test]
fn a_site_machine_name_that_names_no_site_is_refused() {
    run_test(async {
        let app = host_app();
        let network: String = sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id = $1")
            .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
            .fetch_one(&app.db)
            .await
            .expect("the network's machine name");
        for name in [format!("bg43a-none-{}", short_suffix()), network] {
            let err = trovato_kernel::config_storage::site::scope(&app.db, &name)
                .await
                .expect_err("not a site");
            assert!(format!("{err:#}").contains(&name), "{err:#}");
        }
    });
}

/// Under a site's scope the config storage never updates a row another site
/// or the network holds, even when no import checked first (two imports at
/// once): a tile of B's, and a plugin row whose file is named for a new id but
/// whose body names B's row, are refused; a gather of B's id and one of a
/// shipped gather's are written as A's own.
#[test]
fn a_site_write_never_updates_a_row_held_elsewhere() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        ensure_item_type(app).await;
        enable_redirects(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43a-wa", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43a-wb", admin).await;
        let rows_b = site_config(app);
        import_into(app, tenant_b, config_dir(&rows_b).path(), false)
            .await
            .expect("import into B");
        let redirect_b = tenant_scope::scope(
            scope_of(tenant_b),
            Redirect::create(
                &app.db,
                &format!("/bg43a-old-{}", short_suffix()),
                "/bg43a-new",
                301,
                "en",
            ),
        )
        .await
        .expect("B's redirect");
        let network_gather = bg4l_name("bg43a_write");
        delete_gather_later(app, &network_gather);
        let shared = listing_gather(
            &network_gather,
            None,
            &format!("/bg43a-{}/feed", short_suffix()),
        );
        app.state
            .gather()
            .ship_query(shared.clone())
            .await
            .expect("a shipped gather");
        let content = |prefix: &str| {
            rows_b
                .iter()
                .find(|r| r.file.starts_with(prefix))
                .expect("B's row")
                .content
                .clone()
        };
        let mut b_gather = content("gather_query.");
        b_gather["label"] = json!("taken");
        let mut b_tile = content("tile.");
        b_tile["label"] = json!("taken");
        let entities = [ConfigEntity::Tile(
            serde_json::from_value(b_tile).expect("tile"),
        )];
        let gathers = [
            ConfigEntity::GatherQuery(serde_json::from_value(b_gather).expect("gather")),
            ConfigEntity::GatherQuery(Box::new(trovato_kernel::gather::GatherQuery {
                label: "taken".to_string(),
                ..shared.clone()
            })),
        ];

        let a_before = site_checksums(app, tenant_a).await;
        let b_before = site_checksums(app, tenant_b).await;
        let storage = config_storage(app);
        let mut failures = Vec::new();
        for entity in &entities {
            let saved = tenant_scope::scope(scope_of(tenant_a), storage.save(entity)).await;
            if saved.is_ok() {
                failures.push(format!(
                    "{} {} was written",
                    entity.entity_type(),
                    entity.id()
                ));
            }
        }

        // A redirect file named for a new id, whose body is B's row.
        let plugins_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let plugin_storage = config_storage(app).with_plugins(
            trovato_kernel::config_storage::PluginConfigSet::discover(&[plugins_dir]).await,
        );
        let dir = tempfile::tempdir().expect("config dir");
        let file = format!("redirect.{}.yml", Uuid::now_v7());
        std::fs::write(
            dir.path().join(&file),
            json!({"id": redirect_b.id, "source": "/bg43a-hijacked", "destination": "/x",
                   "status_code": 301, "language": "en", "created": 1_767_225_600})
            .to_string(),
        )
        .expect("redirect file");
        let scope = tenant_scope::of_site(&app.db, &machine_name_of(app, tenant_a).await)
            .await
            .expect("A's scope");
        let imported = tenant_scope::scope(
            scope,
            config_yaml::import_config(&plugin_storage, &app.db, dir.path(), false),
        )
        .await;
        if !imported.as_ref().is_err_and(|e| {
            format!("{e:#}").contains(&format!("{file}: redirect '{}' is stored", redirect_b.id))
        }) {
            failures.push(format!("{file}: not refused: {imported:?}"));
        }
        let stored: (Uuid, String) =
            sqlx::query_as("SELECT tenant_id, source FROM redirect WHERE id = $1")
                .bind(redirect_b.id)
                .fetch_one(&app.db)
                .await
                .expect("B's redirect row");
        if stored != (tenant_b, redirect_b.source.clone()) {
            failures.push(format!("B's redirect became {stored:?}"));
        }

        if site_checksums(app, tenant_a).await != a_before {
            failures.push("site A changed".to_string());
        }
        for entity in &gathers {
            tenant_scope::scope(scope_of(tenant_a), storage.save(entity))
                .await
                .expect("A's own gather");
        }
        let own: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM site_gather_query WHERE tenant_id = $1 AND label = 'taken'",
        )
        .bind(tenant_a)
        .fetch_one(&app.db)
        .await
        .expect("A's gathers");
        if own != 2 {
            failures.push(format!("{own} of A's own gathers were written, expected 2"));
        }
        if site_checksums(app, tenant_b).await != b_before {
            failures.push("site B changed".to_string());
        }
        let label: String =
            sqlx::query_scalar("SELECT label FROM gather_query WHERE query_id = $1")
                .bind(&network_gather)
                .fetch_one(&app.db)
                .await
                .expect("the network gather");
        if label != shared.label {
            failures.push(format!("the network gather was changed: {label}"));
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// Two files of one name on a site export to two paths and import back
/// unchanged.
#[test]
fn a_sites_files_of_one_name_reimport_unchanged() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43a-files", admin).await;
        for _ in 0..2 {
            let file = file_on(app, tenant_a, admin, "bg43a-same.txt").await;
            sqlx::query("UPDATE file_managed SET status = 1 WHERE id = $1")
                .bind(file.id)
                .execute(&app.db)
                .await
                .expect("make the file permanent");
        }
        let storage = config_storage(app).with_files(app.state.files().clone());
        let scope = tenant_scope::of_site(&app.db, &machine_name_of(app, tenant_a).await)
            .await
            .expect("A's scope");
        let out = tempfile::tempdir().expect("export dir");
        tenant_scope::scope(
            scope,
            config_yaml::export_config(&storage, &app.db, out.path(), false),
        )
        .await
        .expect("export A");
        let again = tenant_scope::scope(
            scope,
            config_yaml::import_config(&storage, &app.db, out.path(), false),
        )
        .await
        .expect("re-import into A");
        // The two files, and the record, the links and the tile of the main
        // menu the site was made with, its copy of every template, and its
        // categories but the stages', which are the main site's.
        let made_with: i64 = sqlx::query_scalar(common::menu_links::sql(
            "SELECT (SELECT count(*) FROM menu WHERE tenant_id = $1) \
                  + (SELECT count(*) FROM {links} l WHERE tenant_id = $1) \
                  + (SELECT count(*) FROM tile_placement WHERE tenant_id = $1) \
                  + (SELECT count(*) FROM site_item_type WHERE tenant_id = $1) \
                  + (SELECT count(*) FROM site_gather_query WHERE tenant_id = $1) \
                  + (SELECT count(*) FROM category WHERE tenant_id = $1 AND id <> 'stages')",
        ))
        .bind(tenant_a)
        .fetch_one(&app.db)
        .await
        .expect("count the site's main menu");
        assert!(
            again.total() == 0 && again.unchanged == 2 + usize::try_from(made_with).unwrap(),
            "re-import changed something: {again:?}"
        );
    });
}

/// `trovato import --site A --in-process` writes A's rows only.
#[test]
fn an_in_process_content_import_for_a_site_writes_only_its_rows() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43a-ca", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43a-cb", admin).await;
        item_on(app, tenant_b, "BG43a B's own", admin, json!({}))
            .await
            .expect("B's item");
        let b_before = site_checksums(app, tenant_b).await;
        let (item, tile) = (Uuid::now_v7(), Uuid::now_v7());
        let records = format!(
            "{}\n{}\n",
            json!({"type": "item", "id": item, "item_type": ITEM_TYPE, "title": "BG43a content",
                   "author_id": trovato_kernel::services::tenant_service::site_account_id(tenant_a, admin), "created": 1_388_534_400, "changed": 1_388_534_400}),
            json!({"type": "tile", "id": tile, "machine_name": format!("bg43a_c_{}", short_suffix()),
                   "label": "BG43a tile", "region": "sidebar_first",
                   "config": {"body": "<p>A</p>", "format": "filtered_html"},
                   "created": 1_388_534_400, "changed": 1_388_534_400}),
        );
        let scope = tenant_scope::of_site(&app.db, &machine_name_of(app, tenant_a).await)
            .await
            .expect("A's scope");
        let report = tenant_scope::scope(
            scope,
            trovato_kernel::import::import(&app.state, records.as_bytes(), false),
        )
        .await
        .expect("import into A");

        let mut failures = Vec::new();
        for (sql, id) in [
            ("SELECT tenant_id FROM item WHERE id = $1", item),
            ("SELECT tenant_id FROM tile_placement WHERE id = $1", tile),
        ] {
            let stored = stored_tenant(app, sql, id).await;
            if stored != Some(tenant_a) {
                failures.push(format!("{sql}: {stored:?}, report {report:?}"));
            }
        }
        if site_checksums(app, tenant_b).await != b_before {
            failures.push("site B changed".to_string());
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// BG62: a write on one site leaves another site's cached item in place, and
/// the writing site's own entry is fresh. The rows change under the cache
/// with no service call, as a write from another server would, so only the
/// bump decides what is dropped. Before, the bump was for the whole kind and
/// site B's entry went with site A's.
#[test]
fn a_write_on_one_site_leaves_another_sites_cached_item_in_place() {
    run_test(async {
        let _turn = cache_turn_write().await;
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (site_a, site_b) = (Uuid::now_v7(), Uuid::now_v7());
        // Registered before anything is created, so a failed setup leaves nothing.
        {
            let db = app.db.clone();
            defer_cleanup(move || async move {
                for sql in [
                    "DELETE FROM audit_log WHERE entity_type = 'item' AND entity_id IN \
                     (SELECT id::text FROM item WHERE tenant_id = ANY($1) OR title LIKE 'bg62 %')",
                    "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE tenant_id = ANY($1) OR title LIKE 'bg62 %')",
                    "DELETE FROM item WHERE tenant_id = ANY($1) OR title LIKE 'bg62 %'",
                    "DELETE FROM users WHERE tenant_id = ANY($1)",
                ] {
                    let _ = sqlx::query(sql)
                        .bind(vec![site_a, site_b])
                        .execute(&db)
                        .await;
                }
                // One site a statement (see the thousand sites measurement).
                for tenant in [site_a, site_b] {
                    let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
                        .bind(tenant)
                        .execute(&db)
                        .await;
                }
            });
        }

        for tenant in [site_a, site_b] {
            let name = format!("bg62cache{}", &tenant.simple().to_string()[16..]);
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(tenant)
                .bind(&name)
                .execute(&app.db)
                .await
                .expect("a bare tenant");
        }
        let item_a = create_item(app, "bg62 site a item", admin).await;
        let item_b = create_item(app, "bg62 site b item", admin).await;
        for (item, tenant) in [(item_a, site_a), (item_b, site_b)] {
            // Content names an author of its own site, as the database requires.
            let author = app.account_on(tenant, admin).await;
            sqlx::query("UPDATE item SET tenant_id = $1, author_id = $3 WHERE id = $2")
                .bind(tenant)
                .bind(item)
                .bind(author)
                .execute(&app.db)
                .await
                .expect("move the item onto its site");
        }
        // A site made for an account that was free clears every site's items (its
        // own came with it), and tests that hold no turn make such sites. That
        // says nothing about this write: then it is made again. A write that
        // cleared the whole kind itself would do it each time, and end at the bound.
        let items = app.state.items();
        let whole_kind = || {
            trovato_kernel::cache::generation::current(
                app.state.redis(),
                trovato_kernel::cache::generation::CacheKind::Items,
            )
        };
        let title = |item, tenant| async move {
            tenant_scope::scope(scope_of(tenant), async {
                items.load(item).await.unwrap().unwrap().title
            })
            .await
        };
        let retitle = |item, title: &'static str| async move {
            sqlx::query("UPDATE item SET title = $2 WHERE id = $1")
                .bind(item)
                .bind(title)
                .execute(&app.db)
                .await
                .unwrap();
        };
        for round in 1.. {
            retitle(item_a, "bg62 site a item").await;
            retitle(item_b, "bg62 site b item").await;
            // Both sites' items cached, as their own sites' requests do.
            let cleared = whole_kind().await;
            items.clear_local();
            common::settle_cache_generations().await;
            assert_eq!(title(item_a, site_a).await, "bg62 site a item");
            assert_eq!(title(item_b, site_b).await, "bg62 site b item");

            // Both rows change under the cache.
            retitle(item_a, "bg62 changed").await;
            retitle(item_b, "bg62 changed").await;

            // A write on site A: its bump drops site A's entries on this server's
            // poller and every other server's, and no one else's.
            // Only the bump, as another server's write sends it: the entry on this
            // server goes only if the poller applies the site's clear, and site B's
            // only if it does not clear the whole kind.
            trovato_kernel::cache::generation::bump_tenant(
                trovato_kernel::cache::generation::CacheKind::Items,
                site_a,
            );
            common::settle_cache_generations().await;

            let after = (title(item_a, site_a).await, title(item_b, site_b).await);
            if whole_kind().await != cleared {
                assert!(
                    round < 40,
                    "every write on site A clears every site's items"
                );
                continue;
            }
            assert_eq!(after.0, "bg62 changed", "A is fresh");
            assert_eq!(
                after.1, "bg62 site b item",
                "B is still served from its cache"
            );
            break;
        }
    });
}

// ---------------------------------------------------------------------------
// Hosted tenancy part 11 (BG39): the links in mail name the blog they came
// from. Two blogs with distinct domains, mail through a loopback SMTP sink.
// ---------------------------------------------------------------------------

use common::smtp_sink::{Envelope, SmtpSink};

/// The plugin that mails a member by id, whose footer carries the
/// unsubscribe link.
const MAIL_PLUGIN: &str = "test_members";

struct MailFixture {
    app: TestApp,
    sink: SmtpSink,
    /// The network's own site name, which no blog's mail may carry.
    network_name: String,
}

static MAIL_APP: std::sync::OnceLock<MailFixture> = std::sync::OnceLock::new();
/// Held by every test that opens registration or spends the plugin's mail
/// buckets, so two of them never change the same setting at once.
static MAIL_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A host mode app that mails through a sink, with the mail plugin installed
/// (a catalogue plugin is `required` by default: it runs on every blog). Its
/// row is put back once the app is built; a test that needs it there takes it
/// with [`hold_mail_plugin`].
fn mail_fixture() -> &'static MailFixture {
    MAIL_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::plugin_turns::in_plugin_status_turns_put_back(
                &[MAIL_PLUGIN],
                async {
                    trovato_test_utils::env::load_dotenv();
                    let database_url =
                        std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
                    common::ensure_database_migrated(&database_url).await;
                    let pool = sqlx::postgres::PgPoolOptions::new()
                        .max_connections(2)
                        .connect(&database_url)
                        .await
                        .expect("connect for fixture setup");
                    trovato_kernel::plugin::status::install_plugin(&pool, MAIL_PLUGIN, "0.107.0")
                        .await
                        .unwrap_or_else(|e| panic!("failed to install '{MAIL_PLUGIN}': {e:#}"));
                    pool.close().await;
                    let sink = SmtpSink::start().await;
                    let port = sink.port;
                    let app = TestApp::with_config(move |config| {
                        config.runtime.tenant_resolution = TenantResolution::Host;
                        config.runtime.network_host = Some(NETWORK_HOST.to_string());
                        config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                        if std::env::var_os("PLUGINS_DIR").is_none() {
                            config.plugins_dirs = vec![common::project_root().join("plugins")];
                        }
                        // Beside the other apps of this file in two processes at once,
                        // a small pool keeps the database under its connection limit.
                        config.database_max_connections = 3;
                        config.smtp_host = Some("127.0.0.1".to_string());
                        config.smtp_port = port;
                        config.smtp_encryption = "none".to_string();
                        config.smtp_from_email = "no-reply@bg39.example.test".to_string();
                        // A public address, so account mail is sent on a blog's host.
                        config.site_url = format!("http://{NETWORK_HOST}");
                        config.runtime.site_url = format!("http://{NETWORK_HOST}");
                    })
                    .await;
                    let network_name = trovato_kernel::models::SiteConfig::site_name(&app.db)
                        .await
                        .expect("the network's name");
                    MailFixture {
                        app,
                        sink,
                        network_name,
                    }
                },
            ))
        })
        .join()
        .expect("mail fixture init thread panicked")
    })
}

/// Hold the mail plugin's catalogue row against every other process for the
/// whole test: install it ([`mail_fixture`] and every other target that uses
/// the plugin leave it as they found it, or off) and put the row back as found
/// at the end.
async fn hold_mail_plugin(db: &sqlx::PgPool) {
    common::plugin_turns::plugin_status_turn(MAIL_PLUGIN)
        .hold()
        .await;
    let prior: Option<(i16,)> = sqlx::query_as("SELECT status FROM plugin_status WHERE name = $1")
        .bind(MAIL_PLUGIN)
        .fetch_optional(db)
        .await
        .expect("read the plugin status");
    trovato_kernel::plugin::status::install_plugin(db, MAIL_PLUGIN, "0.107.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{MAIL_PLUGIN}': {e:#}"));
    let db = db.clone();
    defer_cleanup(move || async move {
        match prior {
            Some((status,)) => {
                let _ = sqlx::query("UPDATE plugin_status SET status = $1 WHERE name = $2")
                    .bind(status)
                    .bind(MAIL_PLUGIN)
                    .execute(&db)
                    .await;
            }
            None => {
                let _ = sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                    .bind(MAIL_PLUGIN)
                    .execute(&db)
                    .await;
            }
        }
    });
}

/// A blog with a name of its own, so a mail naming the wrong one shows.
struct MailBlog {
    host: String,
    tenant: Uuid,
    machine: String,
    name: String,
}

async fn mail_blog(app: &TestApp, label: &str, owner: Uuid) -> MailBlog {
    let (host, tenant) = seed_site(app, label, owner).await;
    let machine = machine_of(app, tenant).await;
    let name = format!(
        "{label} journal {}",
        &Uuid::now_v7().simple().to_string()[20..]
    );
    trovato_kernel::models::SiteConfig::set_for_tenant(&app.db, "site_name", json!(name), tenant)
        .await
        .expect("the blog's name");
    // Registered after the blog's own, so it runs before the blog goes.
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM mail_outbox WHERE tenant_id = $1")
            .bind(tenant)
            .execute(&db)
            .await;
    });
    MailBlog {
        host,
        tenant,
        machine,
        name,
    }
}

/// An account on `blog` with an address of its own, removed with the test.
async fn mail_member(app: &TestApp, blog: &MailBlog, prefix: &str) -> (Uuid, String, String) {
    let name = common::username(prefix);
    let address = format!("{name}@member.bg39.example.test");
    app.create_test_user(&name, PASSWORD, &address).await;
    app.put_account_on_host(&name, &blog.host).await;
    let id = common::user_id_of(app, &name).await;
    forget_mail_of(app, &address);
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    (id, name, address)
}

/// Remove the mail queued for `address` when the test ends.
fn forget_mail_of(app: &TestApp, address: &str) {
    let (db, address) = (app.db.clone(), address.to_string());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM mail_outbox WHERE recipient = $1")
            .bind(&address)
            .execute(&db)
            .await;
    });
}

/// A message as one string: folded lines joined, quoted printable undone.
fn flat(message: &Envelope) -> String {
    message
        .data
        .replace("=\r\n", "")
        .replace("=\n", "")
        .replace("\r\n ", " ")
        .replace("=3D", "=")
}

/// Send what is queued for `address` and return the last message it got.
async fn delivered(f: &MailFixture, address: &str) -> String {
    // Some mail is queued after the answer, from a task of its own.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM mail_outbox WHERE recipient = $1 AND status = 'queued'",
    )
    .bind(address)
    .fetch_one(&f.app.db)
    .await
    .unwrap()
        == 0
    {
        assert!(
            std::time::Instant::now() < deadline,
            "no mail queued for {address}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    f.app.deliver_mail_to(&[address]).await;
    let message = f
        .sink
        .messages()
        .into_iter()
        .rfind(|m| m.recipients.iter().any(|r| r.contains(address)))
        .unwrap_or_else(|| panic!("no mail reached {address}"));
    flat(&message)
}

/// The first link in `mail` whose path starts with `prefix`, as
/// `(origin, path)`.
fn link_with(mail: &str, prefix: &str) -> (String, String) {
    let at = mail
        .find(prefix)
        .unwrap_or_else(|| panic!("no {prefix} link in the mail: {mail}"));
    let start = mail[..at]
        .rfind(|c: char| c.is_whitespace() || c == '"' || c == '<')
        .map_or(0, |i| i + 1);
    let path: String = mail[at..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_'))
        .collect();
    (mail[start..at].to_string(), path)
}

/// `mail` names `own` where it names the site, and nothing else: see
/// [`assert_links_only`].
fn assert_names_only(f: &MailFixture, mail: &str, own: &MailBlog, others: &[&MailBlog]) {
    assert_links_only(f, mail, own, others);
    // The `From` name is the blog's whatever the body says, so look past it.
    let body: String = mail
        .lines()
        .filter(|line| !line.starts_with("From:"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        body.contains(&own.name),
        "the mail names {}: {mail}",
        own.name
    );
}

/// `mail`'s link opens on `own`'s address, and neither another blog, the
/// network (its name or its host) nor `SITE_URL` appears.
fn assert_links_only(f: &MailFixture, mail: &str, own: &MailBlog, others: &[&MailBlog]) {
    assert!(
        mail.contains(&format!("://{}/", own.host)),
        "a link on {}: {mail}",
        own.host
    );
    let body: String = mail
        .lines()
        .filter(|line| !line.starts_with("From:"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !body.contains(&f.network_name),
        "the network's name appears: {mail}"
    );
    for other in others {
        assert!(
            !mail.contains(&other.host),
            "{} appears: {mail}",
            other.host
        );
        assert!(
            !mail.contains(&other.name),
            "{} appears: {mail}",
            other.name
        );
    }
    assert!(
        !mail.contains(NETWORK_HOST),
        "the network host appears: {mail}"
    );
    let site = url::Url::parse(&f.app.state.runtime().site_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .expect("SITE_URL has a host");
    assert!(
        !mail.contains(&format!("://{site}")),
        "SITE_URL appears: {mail}"
    );
}

/// Registration open for the length of the test.
async fn open_mail_registration(app: &TestApp) {
    use trovato_kernel::models::{RegistrationMode, SiteConfig};
    common::hold_across_processes(&app.db, "site setting: user_registration").await;
    let mut saved = Vec::new();
    for key in ["user_registration", "allow_user_registration"] {
        saved.push((key, SiteConfig::get(&app.db, key).await.ok().flatten()));
    }
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for (key, value) in saved {
            match value {
                Some(value) => {
                    let _ = SiteConfig::set(&db, key, value).await;
                }
                None => {
                    let _ = SiteConfig::delete(&db, key).await;
                }
            }
        }
    });
    RegistrationMode::Open
        .save(&app.db)
        .await
        .expect("open registration");
}

/// Sign up as `name` on `host`.
async fn sign_up_on(app: &TestApp, host: &str, name: &str, address: &str) {
    let ip = common::test_ip_for(name);
    app.state.rate_limiter().reset("register", &ip).await.ok();
    let response = app
        .request(
            Request::post("/user/register/json")
                .header(header::HOST, host)
                .header("content-type", "application/json")
                .header("x-forwarded-for", &ip)
                .body(Body::from(
                    json!({
                        "username": name,
                        "mail": address,
                        "password": "correct-horse-battery-staple",
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
    let status = response.status();
    assert_eq!(
        status,
        StatusCode::OK,
        "sign up on {host}: {}",
        text_of(response).await
    );
}

/// Open a mailed link on `host` as a client of its own.
///
/// The link routes count per client IP (`verify_email`, the recovery
/// buckets), and every request without an `X-Forwarded-For` shares the
/// `127.0.0.1` budget with every other test in every process on this
/// database's Redis, so a fresh address keeps the visit in a budget of its own.
async fn open_link_on(app: &TestApp, host: &str, path: &str) -> (StatusCode, String) {
    let id = Uuid::new_v4().as_u128();
    let ip = format!(
        "10.{}.{}.{}",
        (id % 250) as u8,
        ((id >> 8) % 250) as u8,
        ((id >> 16) % 250) as u8 + 1
    );
    let response = app
        .request(
            Request::get(path)
                .header(header::HOST, host)
                .header("x-forwarded-for", ip)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

/// Ask for a password reset for `address` on `host`, as a client of its own.
/// Each caller asks once for an address of its own, so its count starts at
/// nothing.
async fn ask_reset_on(app: &TestApp, host: &str, address: &str) {
    post_reset_on(app, host, address, &common::test_ip_for(address)).await;
}

/// Ask for a password reset for `address` on `host` from `ip`, whose own limits
/// are cleared first, and return the answer.
async fn post_reset_on(app: &TestApp, host: &str, address: &str, ip: &str) -> String {
    let limiter = app.state.rate_limiter();
    limiter.reset("recovery", ip).await.ok();
    limiter
        .reset("recovery", &format!("password-reset:{ip}"))
        .await
        .ok();
    let response = app
        .request(
            Request::post("/user/password-reset")
                .header(header::HOST, host)
                .header("content-type", "application/json")
                .header("x-forwarded-for", ip)
                .body(Body::from(json!({ "email": address }).to_string()))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "ask a reset on {host}");
    text_of(response).await
}

/// Wait until `count` reset mails for `address` are queued on `site`, then
/// forget their dedupe keys.
///
/// One account gets one reset mail per ten minutes whatever the limit says, so
/// a test of the limit lets every request that passes it queue a mail.
async fn resets_queued(app: &TestApp, site: Uuid, address: &str, count: i64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while resets_on(app, site, address).await < count {
        assert!(
            std::time::Instant::now() < deadline,
            "reset mail {count} for {address} was not queued"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    sqlx::query("UPDATE mail_outbox SET dedupe_key = NULL WHERE recipient = $1")
        .bind(address)
        .execute(&app.db)
        .await
        .unwrap();
}

/// The reset mails queued for `address` on `site`, sent or not.
async fn resets_on(app: &TestApp, site: Uuid, address: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM mail_outbox \
         WHERE tenant_id = $1 AND recipient = $2 AND category = 'password_reset'",
    )
    .bind(site)
    .bind(address)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

/// Two blogs, the first one's owner being a network administrator.
async fn two_mail_blogs(f: &MailFixture, label: &str) -> (MailBlog, MailBlog) {
    hold_mail_plugin(&f.app.db).await;
    let (owner, _) = admin_on(&f.app, NETWORK_HOST).await;
    let a = mail_blog(&f.app, &format!("{label}a"), owner).await;
    let b = mail_blog(&f.app, &format!("{label}b"), owner).await;
    (a, b)
}

#[test]
fn a_signup_on_a_blog_mails_a_verification_link_on_that_blog() {
    run_test(async {
        let f = mail_fixture();
        let (a, b) = two_mail_blogs(f, "bg39su").await;
        open_mail_registration(&f.app).await;
        let name = common::username("bg39signup");
        let address = format!("{name}@member.bg39.example.test");
        forget_mail_of(&f.app, &address);
        let db = f.app.db.clone();
        let who = name.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(&who)
                .execute(&db)
                .await;
        });

        sign_up_on(&f.app, &a.host, &name, &address).await;
        let mail = delivered(f, &address).await;
        assert_names_only(f, &mail, &a, &[&b]);
        let (origin, path) = link_with(&mail, "/user/verify/");
        assert!(
            origin.ends_with(&a.host),
            "the link opens on {}: {origin}",
            a.host
        );

        let (status, page) = open_link_on(&f.app, &a.host, &path).await;
        assert!(
            status.is_success() || status.is_redirection(),
            "the link works on {}: {status} {page}",
            a.host
        );
        assert!(
            !page.contains("Verification Failed"),
            "the token is accepted on {}: {page}",
            a.host
        );
    });
}

#[test]
fn a_password_reset_asked_on_a_blog_mails_a_link_that_works_there() {
    run_test(async {
        let f = mail_fixture();
        let (a, b) = two_mail_blogs(f, "bg39pr").await;
        let (_, _, address) = mail_member(&f.app, &a, "bg39reset").await;

        ask_reset_on(&f.app, &a.host, &address).await;
        let mail = delivered(f, &address).await;
        assert_names_only(f, &mail, &a, &[&b]);
        let (_, path) = link_with(&mail, "/user/password-reset/");
        let (status, page) = open_link_on(&f.app, &a.host, &path).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the link works on {}: {page}",
            a.host
        );
    });
}

/// The three resets an hour an address gets are counted per site: spending them
/// on one site leaves the other site's alone, and no answer says a limit was
/// reached or that an account exists.
#[test]
fn resets_asked_on_one_site_leave_another_sites_alone() {
    run_test(async {
        let f = mail_fixture();
        let app = &f.app;
        let (a, b) = two_mail_blogs(f, "bg115rl").await;
        // The same person, with an account on each site.
        let (_, _, address) = mail_member(app, &a, "bg115reset").await;
        let other = common::username("bg115resetb");
        {
            let (db, who) = (app.db.clone(), other.clone());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                    .bind(&who)
                    .execute(&db)
                    .await;
            });
        }
        app.create_test_user(&other, PASSWORD, &address).await;
        app.put_account_on_host(&other, &b.host).await;
        // A client of its own per request, so only the address's count is met.
        let ip = |n: &str| common::test_ip_for(&format!("{address}-{n}"));

        let first = post_reset_on(app, &a.host, &address, &ip("a1")).await;
        assert!(
            first.contains("Only a few resets an hour are sent to one address."),
            "the answer says there is a limit: {first}"
        );
        resets_queued(app, a.tenant, &address, 1).await;
        for n in 2..=3 {
            let answer = post_reset_on(app, &a.host, &address, &ip(&format!("a{n}"))).await;
            assert_eq!(answer, first, "request {n}");
            resets_queued(app, a.tenant, &address, n).await;
        }

        let fourth = post_reset_on(app, &a.host, &address, &ip("a4")).await;
        assert_eq!(fourth, first, "over the limit, the same answer");

        let elsewhere = post_reset_on(app, &b.host, &address, &ip("b1")).await;
        assert_eq!(elsewhere, first, "the other site, the same answer");
        resets_queued(app, b.tenant, &address, 1).await;

        // Asked before the other site's, which is queued by now. A mail is
        // queued after the answer, so give a wrong one time to show.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert_eq!(
            resets_on(app, a.tenant, &address).await,
            3,
            "the fourth request on one site sends nothing"
        );

        let nobody = format!("nobody-{address}");
        let unknown = post_reset_on(app, &a.host, &nobody, &ip("unknown")).await;
        assert_eq!(unknown, first, "no account, the same answer");
    });
}

#[test]
fn an_administrators_account_mail_names_the_blog_it_was_sent_from() {
    run_test(async {
        let f = mail_fixture();
        let (a, b) = two_mail_blogs(f, "bg39ad").await;
        let (_, cookies) = admin_on(&f.app, &a.host).await;
        let name = common::username("bg39made");
        let address = format!("{name}@member.bg39.example.test");
        forget_mail_of(&f.app, &address);
        let db = f.app.db.clone();
        let who = name.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(&who)
                .execute(&db)
                .await;
        });

        let (status, body) = send(
            &f.app,
            &a.host,
            &cookies,
            Method::POST,
            "/admin/people/add",
            Some(RowBody::RenderedForm {
                page: "/admin/people/add".to_string(),
                form_id: "user_form".to_string(),
                fields: format!(
                    "name={name}&mail={}&password=correct-horse-battery-staple&status=1&notify=1",
                    urlencoding::encode(&address)
                ),
            }),
        )
        .await;
        assert!(
            status.is_success() || status.is_redirection(),
            "create the account: {status} {body}"
        );
        let mail = delivered(f, &address).await;
        assert_names_only(f, &mail, &a, &[&b]);
        let (_, path) = link_with(&mail, "/user/password-reset/");
        let (status, page) = open_link_on(&f.app, &a.host, &path).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the link works on {}: {page}",
            a.host
        );
    });
}

#[test]
fn a_plugin_mail_to_a_user_on_a_blog_unsubscribes_on_that_blog() {
    run_test(async {
        let f = mail_fixture();
        let app = &f.app;
        common::hold_until_cleanup(MAIL_TURN.lock().await);
        let (a, b) = two_mail_blogs(f, "bg39un").await;
        let (caller, _, _) = mail_member(app, &a, "bg39caller").await;
        let (target, _, address) = mail_member(app, &a, "bg39target").await;
        let raw = common::tool_token(app, caller).await;
        let limiter = app.state.rate_limiter();
        limiter
            .reset("mail_users", &format!("plugin:{MAIL_PLUGIN}"))
            .await
            .ok();
        limiter
            .reset(
                "mail_recipient",
                &format!("plugin:{MAIL_PLUGIN}:user:{target}"),
            )
            .await
            .ok();

        let response = app
            .request(
                Request::post("/api/v1/tools/test_members_mail_user")
                    .header(header::HOST, &a.host)
                    .header(header::AUTHORIZATION, format!("Bearer {raw}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-forwarded-for", common::test_ip_for(&address))
                    .body(Body::from(
                        json!({
                            "user_id": target.to_string(),
                            "subject": "A note from your blog",
                            "body": "Hello",
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        let status = response.status();
        let answer = text_of(response).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert!(answer.contains("\"sent\":true"), "{answer}");

        let mail = delivered(f, &address).await;
        assert_names_only(f, &mail, &a, &[&b]);
        let (origin, path) = link_with(&mail, "/user/mail/unsubscribe/");
        assert!(
            origin.ends_with(&a.host),
            "the link opens on {}: {origin}",
            a.host
        );
        let header_line = mail
            .lines()
            .find(|line| line.starts_with("List-Unsubscribe: <"))
            .unwrap_or_else(|| panic!("a List-Unsubscribe header: {mail}"));
        assert!(
            header_line.contains(&format!("://{}{path}>", a.host)),
            "the header names {}: {header_line}",
            a.host
        );

        let (status, page) = open_link_on(app, &a.host, &path).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let response = app
            .request(
                Request::post(&path)
                    .header(header::HOST, &a.host)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", common::test_ip_for(&address))
                    .body(Body::from("List-Unsubscribe=One-Click"))
                    .unwrap(),
            )
            .await;
        let status = response.status();
        let page = text_of(response).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let opted_out: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
            "SELECT opted_out_at FROM user_mail_preference WHERE user_id = $1 AND plugin = $2",
        )
        .bind(target)
        .bind(MAIL_PLUGIN)
        .fetch_one(&app.db)
        .await
        .expect("the preference row");
        assert!(opted_out.is_some(), "unsubscribing on {} works", a.host);
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM user_mail_preference WHERE user_id = $1")
                .bind(target)
                .execute(&db)
                .await;
        });
    });
}

#[test]
fn a_group_invitation_and_the_my_groups_link_open_on_the_blog() {
    use trovato_kernel::group::{GroupRole, GroupType, GroupVisibility, JoinPolicy, RoleScope};
    run_test(async {
        let f = mail_fixture();
        let app = &f.app;
        let (a, b) = two_mail_blogs(f, "bg39gr").await;
        NETWORK_GROUP_TYPES.hold().await;
        let (manager_id, _, manager_mail) = mail_member(app, &a, "bg39mgr").await;
        let (invitee_id, _, invitee_mail) = mail_member(app, &a, "bg39inv").await;
        let (asker_id, _, _) = mail_member(app, &a, "bg39ask").await;
        let manager = UserContext::authenticated(manager_id, vec!["publish content".to_string()])
            .with_roles(vec!["authenticated user".to_string()]);
        let asker = UserContext::authenticated(asker_id, vec![])
            .with_roles(vec!["authenticated user".to_string()]);

        let machine = format!("bg39g{}", &Uuid::now_v7().simple().to_string()[20..]);
        let role = |name: &str, scope: RoleScope, admin: bool, permissions: &[&str]| GroupRole {
            name: name.to_string(),
            label: name.to_string(),
            scope,
            site_roles: if scope == RoleScope::Individual {
                vec![]
            } else {
                vec!["authenticated user".to_string()]
            },
            admin,
            permissions: permissions.iter().map(|p| p.to_string()).collect(),
        };
        let mut group_type = GroupType::new(&machine, "BG39 team", GroupVisibility::Public);
        group_type.join_policy = JoinPolicy::Request;
        group_type.creator_roles = vec!["manager".to_string()];
        group_type.roles = vec![
            role("visitor", RoleScope::Outsider, false, &["view group"]),
            role("member", RoleScope::Insider, false, &["view group"]),
            role("manager", RoleScope::Individual, true, &[]),
        ];
        app.state
            .groups()
            .save_type(&group_type)
            .await
            .expect("group type");
        let db = app.db.clone();
        let type_name = machine.clone();
        defer_cleanup(move || async move {
            let _ = app.state.groups().delete_type(&type_name).await;
            let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                .bind(&type_name)
                .execute(&db)
                .await;
            let _ = trovato_kernel::models::ItemType::delete(&db, &type_name).await;
        });

        let on_a = scope_of(a.tenant);
        let group = tenant_scope::scope(on_a, async {
            let group = app
                .state
                .groups()
                .create_group(&machine, "A team", 1, &manager)
                .await
                .expect("a group on A");
            // A request to join mails the group's managers the members page.
            app.state
                .groups()
                .request(group.id, &asker)
                .await
                .expect("ask to join");
            group
        })
        .await;
        let mail = delivered(f, &manager_mail).await;
        assert_links_only(f, &mail, &a, &[&b]);
        let (origin, path) = link_with(&mail, "/group/");
        assert!(
            origin.ends_with(&a.host),
            "the group link opens on {}: {origin}",
            a.host
        );
        assert_eq!(path, format!("/group/{}/members", group.id));

        // An invitation links the "my groups" page.
        group_type.join_policy = JoinPolicy::Invite;
        app.state
            .groups()
            .save_type(&group_type)
            .await
            .expect("invite only");
        tenant_scope::scope(on_a, async {
            app.state
                .groups()
                .invite_by_name_or_email(group.id, &invitee_mail, &manager)
                .await
                .expect("invite");
        })
        .await;
        let _ = invitee_id;
        let mail = delivered(f, &invitee_mail).await;
        assert_links_only(f, &mail, &a, &[&b]);
        let (origin, path) = link_with(&mail, "/my-groups");
        assert!(
            origin.ends_with(&a.host),
            "my groups opens on {}: {origin}",
            a.host
        );
        assert_eq!(path, "/my-groups");
    });
}

#[test]
fn a_queued_mail_sent_by_a_worker_for_a_blog_links_that_blog() {
    use trovato_kernel::services::email::NewMail;
    run_test(async {
        let f = mail_fixture();
        let app = &f.app;
        let (a, b) = two_mail_blogs(f, "bg39wk").await;
        let (_, _, address) = mail_member(app, &a, "bg39job").await;
        let email = app.state.email().expect("mail is configured").clone();

        // What a background job of A queues: no request, only the job's blog.
        let text = tenant_scope::for_job(Some(a.tenant), async {
            let site = trovato_kernel::models::SiteConfig::site_name_here(&app.db)
                .await
                .expect("the blog's name");
            let text = format!("From {site}: {}/user/data-export\n", email.link_base());
            email
                .queue_now(NewMail::account("bg39", &address, "A job's mail", &text))
                .await
                .expect("queue");
            text
        })
        .await;
        assert!(
            !text.contains(&a.host),
            "queued with the marker, not an address: {text}"
        );
        let mail = delivered(f, &address).await;
        assert_names_only(f, &mail, &a, &[&b]);
    });
}

#[test]
fn every_link_uses_the_owners_own_domain_when_it_is_primary() {
    run_test(async {
        let f = mail_fixture();
        let app = &f.app;
        let (a, b) = two_mail_blogs(f, "bg39pd").await;
        let (_, _, queued_early) = mail_member(app, &a, "bg39early").await;
        let (_, _, later) = mail_member(app, &a, "bg39later").await;
        let subdomain = a.host.clone();

        // Asked on the subdomain while it is still the primary: the mail waits.
        ask_reset_on(app, &subdomain, &queued_early).await;
        // The mail is queued from a task of its own; wait for it, so the domain
        // below changes while it waits, and see that the row carries no address.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let waiting = loop {
            let row: Option<String> = sqlx::query_scalar(
                "SELECT text_body FROM mail_outbox WHERE recipient = $1 AND status = 'queued'",
            )
            .bind(&queued_early)
            .fetch_optional(&app.db)
            .await
            .unwrap();
            if let Some(row) = row {
                break row;
            }
            assert!(std::time::Instant::now() < deadline, "no reset mail queued");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert!(
            waiting.contains(trovato_kernel::services::email::SITE_URL_MARKER)
                && !waiting.contains(&subdomain),
            "the queued mail holds the marker, not the address: {waiting}"
        );

        // The owner's own domain is added and made primary.
        let own = format!(
            "own-{}.bg39.invalid",
            &Uuid::now_v7().simple().to_string()[20..]
        );
        trovato_kernel::services::tenant_service::add_domain(
            &app.db,
            &a.machine,
            &own,
            Some(BASE_DOMAIN),
            Some(NETWORK_HOST),
        )
        .await
        .expect("add the owner's domain");
        trovato_kernel::services::tenant_service::set_primary_domain(&app.db, &a.machine, &own)
            .await
            .expect("make it primary");
        app.state
            .tenant_domains()
            .reload_from_db(&app.db)
            .await
            .expect("reload the directory");
        wait_for_route(app, &own, a.tenant).await;
        let owned = MailBlog {
            host: own.clone(),
            tenant: a.tenant,
            machine: a.machine.clone(),
            name: a.name.clone(),
        };

        // The mail minted while the subdomain was primary resolves the primary
        // domain at send time.
        let mail = delivered(f, &queued_early).await;
        assert_names_only(f, &mail, &owned, &[&b]);
        assert!(!mail.contains(&subdomain), "the subdomain appears: {mail}");
        let (_, path) = link_with(&mail, "/user/password-reset/");
        let (status, page) = open_link_on(app, &own, &path).await;
        assert_eq!(status, StatusCode::OK, "the link works on {own}: {page}");

        // An action that comes in on the subdomain links the primary too.
        ask_reset_on(app, &subdomain, &later).await;
        let mail = delivered(f, &later).await;
        assert_names_only(f, &mail, &owned, &[&b]);
        assert!(!mail.contains(&subdomain), "the subdomain appears: {mail}");

        // So does a signup that comes in on the subdomain.
        open_mail_registration(app).await;
        let name = common::username("bg39pdsu");
        let signup = format!("{name}@member.bg39.example.test");
        forget_mail_of(app, &signup);
        let db = app.db.clone();
        let who = name.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(&who)
                .execute(&db)
                .await;
        });
        sign_up_on(app, &subdomain, &name, &signup).await;
        let mail = delivered(f, &signup).await;
        assert_names_only(f, &mail, &owned, &[&b]);
        assert!(!mail.contains(&subdomain), "the subdomain appears: {mail}");
        let (origin, _) = link_with(&mail, "/user/verify/");
        assert!(origin.ends_with(&own), "the link opens on {own}: {origin}");
        assert!(!mail.contains(&subdomain), "the subdomain appears: {mail}");
    });
}

#[test]
fn a_mail_waiting_for_a_blog_that_is_then_disabled_links_the_network() {
    use trovato_kernel::services::email::NewMail;
    run_test(async {
        let f = mail_fixture();
        let app = &f.app;
        let (a, _) = two_mail_blogs(f, "bg39ds").await;
        let (_, _, address) = mail_member(app, &a, "bg39disabled").await;
        let email = app.state.email().expect("mail is configured").clone();
        tenant_scope::for_job(Some(a.tenant), async {
            let text = format!("Open {}/user/mail/unsubscribe/x\n", email.link_base());
            email
                .queue_now(NewMail::account("bg39", &address, "A waiting mail", &text))
                .await
                .expect("queue");
        })
        .await;

        // A disabled blog's host refuses a visitor with no session, which is
        // who follows an unsubscribe link: the mail sent now names the network.
        sqlx::query("UPDATE tenant SET status = FALSE WHERE id = $1")
            .bind(a.tenant)
            .execute(&app.db)
            .await
            .expect("disable the blog");
        app.state
            .tenant_domains()
            .reload_from_db(&app.db)
            .await
            .expect("reload the directory");
        let mail = delivered(f, &address).await;
        assert!(
            mail.contains(&format!("http://{NETWORK_HOST}/user/mail/unsubscribe/x")),
            "the link opens on the network: {mail}"
        );
        assert!(!mail.contains(&a.host), "the blog's host appears: {mail}");
        sqlx::query("UPDATE tenant SET status = TRUE WHERE id = $1")
            .bind(a.tenant)
            .execute(&app.db)
            .await
            .expect("enable the blog");
        let _ = app.state.tenant_domains().reload_from_db(&app.db).await;
    });
}

// ---------------------------------------------------------------------------
// B599: the sweep of lapsed group invitations runs each site's events in
// that site's own scope.
// ---------------------------------------------------------------------------

/// Every membership event the group service emitted in this binary: the event
/// JSON and the tenant scope it ran in.
static GROUP_EVENTS: std::sync::Mutex<Vec<(String, Option<Uuid>)>> =
    std::sync::Mutex::new(Vec::new());

/// The scope the `expire` delete event of `group` ran in: the outer `None` is
/// no such event, the inner one an event outside any scope.
fn expire_scope_of(group: Uuid) -> Vec<Option<Uuid>> {
    let id = group.to_string();
    GROUP_EVENTS
        .lock()
        .expect("events")
        .iter()
        .filter_map(|(json, tenant)| {
            let e: serde_json::Value = serde_json::from_str(json).ok()?;
            (e["group_id"] == id.as_str() && e["event"] == "delete" && e["action"] == "expire")
                .then_some(*tenant)
        })
        .collect()
}

#[test]
fn the_invitation_sweep_runs_each_sites_events_in_that_sites_scope() {
    run_test(async {
        let app = host_app();
        let _sweep = common::sweep_turn(&app.db).await;
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold().await;
        ensure_item_type(app).await;
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            app.state
                .groups()
                .set_event_probe(std::sync::Arc::new(|json, tenant| {
                    GROUP_EVENTS
                        .lock()
                        .expect("events")
                        .push((json.to_string(), tenant));
                }));
        });
        let network = group_type_name(app, "sweep");
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_site(app, "b599-ta", admin).await;
        let (_host_b, tenant_b) = seed_site(app, "b599-tb", admin).await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type_named(&network, GroupVisibility::Public))
            .await
            .expect("save the type");
        let group_a = group_on(app, tenant_a, &network, "b599 A group").await;
        let group_b = group_on(app, tenant_b, &network, "b599 B group").await;

        // One lapsed invitation on each, and one still open on A.
        let now = chrono::Utc::now().timestamp();
        for (group, expires) in [
            (group_a, now - 10),
            (group_b, now - 10),
            (group_a, now + 3600),
        ] {
            sqlx::query(
                "INSERT INTO group_relationship \
                 (id, group_id, kind, target_type, target_id, state, created, data, tenant_id) \
                 SELECT gen_random_uuid(), $1, 'member', 'user', gen_random_uuid(), 'invited', $2, \
                        jsonb_build_object('expires', $3::bigint), g.tenant_id \
                 FROM item g WHERE g.id = $1",
            )
            .bind(group)
            .bind(now - 100)
            .bind(expires)
            .execute(&app.db)
            .await
            .expect("invitation");
        }

        // The sweep runs outside any scope, as cron does; another test's
        // cron run may have done it first, which is the same sweep.
        for _ in 0..5 {
            if !expire_scope_of(group_a).is_empty() && !expire_scope_of(group_b).is_empty() {
                break;
            }
            groups.expire_invitations().await.expect("sweep");
        }
        assert!(
            !expire_scope_of(group_a).is_empty() && !expire_scope_of(group_b).is_empty(),
            "the sweep never reached both sites"
        );
        assert_eq!(expire_scope_of(group_a), vec![Some(tenant_a)]);
        assert_eq!(expire_scope_of(group_b), vec![Some(tenant_b)]);
        let left: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM group_relationship WHERE group_id = ANY($1) AND state = 'invited'",
        )
        .bind(vec![group_a, group_b])
        .fetch_one(&app.db)
        .await
        .expect("count");
        assert_eq!(left, 1, "A's open invitation survives");
    });
}

/// A starter site's config directory for BG43b: an item with an alias, a
/// menu link with a child, a front page variable, a reference to another item,
/// a file and a reference to it, and a two level tag tree. Nothing is named
/// but by UUID, so the same directory loads into every site.
struct StarterSet {
    dir: tempfile::TempDir,
    /// Ends every name this set owns, so a cleanup removes only its own rows.
    suffix: String,
    item: Uuid,
}

fn starter_set(app: &TestApp) -> StarterSet {
    let m = short_suffix();
    let type_name = format!("bg43b_type_{m}");
    let ids: Vec<Uuid> = (0..9).map(|_| Uuid::now_v7()).collect();
    let [
        item,
        other,
        alias,
        link,
        child,
        file,
        tag,
        child_tag,
        other_alias,
    ] = ids[..]
    else {
        unreachable!("nine ids")
    };
    let at = 1_767_225_600;
    let rows = [
        (
            format!("item_type.{type_name}.yml"),
            json!({"type": type_name, "label": "BG43b type", "description": null,
            "has_title": true, "title_label": null, "plugin": "core",
            "settings": {"fields": [
                {"field_name": "field_next", "field_type": {"RecordReference": type_name},
                 "label": "Next"},
                {"field_name": "field_file", "field_type": "File", "label": "File"},
                {"field_name": "field_tags", "field_type": {"CategoryReference": "topics"},
                 "label": "Tags"},
            ]}}),
        ),
        (
            format!("item.{item}.yml"),
            json!({"id": item, "type": type_name, "title": format!("BG43b item {m}"),
                "language": "en", "status": 1, "promote": false, "sticky": false,
                "created": at, "changed": at,
                "fields": {"field_next": {"target_id": other}, "field_file": file.to_string(),
                           "field_tags": [child_tag.to_string()]}}),
        ),
        (
            format!("item.{other}.yml"),
            json!({"id": other, "type": type_name, "title": format!("BG43b other {m}"),
                "language": "en", "status": 1, "promote": false, "sticky": false,
                "created": at, "changed": at, "fields": {}}),
        ),
        (
            format!("url_alias.{alias}.yml"),
            json!({"id": alias, "source": format!("/item/{item}"), "alias": format!("/bg43b-{m}"),
                "language": "en", "stage_id": LIVE_STAGE_ID, "created": at, "changed": at}),
        ),
        (
            format!("url_alias.{other_alias}.yml"),
            json!({"id": other_alias, "source": format!("/item/{other}"),
                "alias": format!("/bg43b-other-{m}"), "language": "en",
                "stage_id": LIVE_STAGE_ID, "created": at, "changed": at}),
        ),
        (
            format!("menu_link.{link}.yml"),
            json!({"id": link, "menu_name": "main", "path": format!("/item/{item}"),
                "title": format!("BG43b link {m}"), "weight": 0, "hidden": false, "plugin": "core",
                "stage_id": LIVE_STAGE_ID, "created": at, "changed": at}),
        ),
        (
            format!("menu_link.{child}.yml"),
            json!({"id": child, "menu_name": "main", "path": format!("/item/{other}"),
                "title": format!("BG43b child {m}"), "parent_id": link, "weight": 0, "hidden": false,
                "plugin": "core", "stage_id": LIVE_STAGE_ID, "created": at, "changed": at}),
        ),
        (
            "variable.site_front_page.yml".to_string(),
            json!({"key": "site_front_page", "value": format!("/item/{item}")}),
        ),
        (
            format!("file.{file}.yml"),
            json!({"id": file, "filename": format!("bg43b-{m}.txt"), "filemime": "text/plain",
                "path": format!("files/bg43b-{m}.txt")}),
        ),
        (
            format!("tag.{tag}.yml"),
            json!({"id": tag, "category_id": "topics", "label": format!("BG43b parent {m}"),
                "description": null, "slug": null, "weight": 0, "created": at, "changed": at}),
        ),
        (
            format!("tag.{child_tag}.yml"),
            json!({"id": child_tag, "category_id": "topics", "label": format!("BG43b child tag {m}"),
                "description": null, "slug": null, "weight": 0, "created": at, "changed": at,
                "parents": [tag]}),
        ),
    ];
    let dir = tempfile::tempdir().expect("config dir");
    std::fs::create_dir(dir.path().join("files")).expect("files dir");
    std::fs::write(
        dir.path().join(format!("files/bg43b-{m}.txt")),
        b"BG43b file",
    )
    .expect("file bytes");
    for (name, content) in rows {
        std::fs::write(dir.path().join(name), content.to_string()).expect("config file");
    }
    // The sites' own cleanup removes their rows; the types are the sites' too.
    // Registered after the sites, so it runs first: the sites' own cleanup
    // cannot drop a type while its items remain, nor an item before its
    // revisions.
    let (db, type_name, state) = (app.db.clone(), type_name.clone(), app.state.clone());
    let file_name = format!("bg43b-{m}.txt");
    defer_cleanup(move || async move {
        drop_items_of_type(&db, &type_name).await;
        // The import stored the file's bytes; the rows go with the sites.
        let uris: Vec<String> =
            sqlx::query_scalar("SELECT uri FROM file_managed WHERE filename = $1")
                .bind(&file_name)
                .fetch_all(&db)
                .await
                .unwrap_or_default();
        for uri in uris {
            let _ = state.files().storage().delete(&uri).await;
        }
    });
    StarterSet {
        dir,
        suffix: m,
        item,
    }
}

/// Every item of `type_name`, with its revisions.
async fn drop_items_of_type(db: &sqlx::PgPool, type_name: &str) {
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = $1")
        .bind(type_name)
        .fetch_all(db)
        .await
        .unwrap_or_default();
    for sql in [
        "DELETE FROM item WHERE id = ANY($1)",
        "DELETE FROM item_revision WHERE item_id = ANY($1)",
    ] {
        let _ = sqlx::query(sql).bind(&ids).execute(db).await;
    }
}

/// `import_into` with the file service, which a set holding a file needs.
async fn import_starter(
    app: &TestApp,
    tenant: Uuid,
    dir: &std::path::Path,
    dry_run: bool,
) -> anyhow::Result<config_yaml::ConfigOpResult> {
    let scope = tenant_scope::of_site(&app.db, &machine_name_of(app, tenant).await)
        .await
        .expect("the site's scope");
    let storage = config_storage(app).with_files(app.state.files().clone());
    tenant_scope::scope(
        scope,
        config_yaml::import_config(&storage, &app.db, dir, dry_run),
    )
    .await
}

/// Every id the site holds, per table of the starter set.
async fn starter_ids(app: &TestApp, tenant: Uuid) -> Vec<(&'static str, Vec<Uuid>)> {
    let mut held = Vec::new();
    for (table, sql) in [
        (
            "item",
            "SELECT id FROM item WHERE tenant_id = $1 AND type LIKE 'bg43b_type_%'",
        ),
        (
            "url_alias",
            "SELECT id FROM url_alias WHERE tenant_id = $1 AND alias LIKE '/bg43b-%'",
        ),
        (
            "menu_link",
            "SELECT id FROM item WHERE kind = 7 AND tenant_id = $1 AND title LIKE 'BG43b %'",
        ),
        (
            "file_managed",
            "SELECT id FROM file_managed WHERE tenant_id = $1 AND filename LIKE 'bg43b-%'",
        ),
        (
            "category_tag",
            "SELECT id FROM category_tag_rows WHERE tenant_id = $1 AND label LIKE 'BG43b %'",
        ),
    ] {
        let mut ids: Vec<Uuid> = sqlx::query_scalar(sql)
            .bind(tenant)
            .fetch_all(&app.db)
            .await
            .expect("ids");
        ids.sort();
        held.push((table, ids));
    }
    held
}

/// Every reference inside site `tenant`'s copy that names a row, and the
/// site that holds the row it names: all must be `tenant`.
async fn starter_reference_holders(app: &TestApp, tenant: Uuid) -> Vec<String> {
    let problems = std::sync::Mutex::new(Vec::<String>::new());
    let held_by = |sql: &'static str, id: String| {
        let db = app.db.clone();
        async move {
            sqlx::query_scalar::<_, Option<Uuid>>(sql)
                .bind(id)
                .fetch_optional(&db)
                .await
                .expect("holder")
                .flatten()
        }
    };
    let check = |what: String, holder: Option<Uuid>| {
        if holder != Some(tenant) {
            problems
                .lock()
                .expect("problems")
                .push(format!("{what}: held by {holder:?}, expected {tenant}"));
        }
    };
    let strip = |s: &str| s.trim_start_matches("/item/").to_string();
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT source FROM url_alias WHERE tenant_id = $1 AND alias LIKE '/bg43b-%'",
    )
    .bind(tenant)
    .fetch_all(&app.db)
    .await
    .expect("alias sources");
    if sources.len() != 2 {
        problems
            .lock()
            .expect("problems")
            .push(format!("expected 2 alias sources, found {}", sources.len()));
    }
    for source in sources {
        let holder = held_by(
            "SELECT tenant_id FROM item WHERE id::text = $1",
            strip(&source),
        )
        .await;
        check(format!("alias source {source}"), holder);
    }
    let paths: Vec<(String, Option<Uuid>)> = sqlx::query_as(common::menu_links::sql(
        "SELECT path, parent_id FROM {links} l WHERE tenant_id = $1 AND title LIKE 'BG43b %'",
    ))
    .bind(tenant)
    .fetch_all(&app.db)
    .await
    .expect("menu links");
    if paths.len() != 2 || paths.iter().filter(|(_, p)| p.is_some()).count() != 1 {
        problems.lock().expect("problems").push(format!(
            "expected 2 menu links, one with a parent: {paths:?}"
        ));
    }
    for (path, parent) in paths {
        let holder = held_by(
            "SELECT tenant_id FROM item WHERE id::text = $1",
            strip(&path),
        )
        .await;
        check(format!("menu link path {path}"), holder);
        if let Some(parent) = parent {
            let holder = held_by(
                "SELECT tenant_id FROM item WHERE kind = 7 AND id::text = $1",
                parent.to_string(),
            )
            .await;
            check(format!("menu link parent {parent}"), holder);
        }
    }
    let front: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT value FROM site_config WHERE tenant_id = $1 AND key = 'site_front_page'",
    )
    .bind(tenant)
    .fetch_optional(&app.db)
    .await
    .expect("front page");
    let front = front
        .and_then(|v| v.as_str().map(strip))
        .unwrap_or_default();
    check(
        format!("front page {front}"),
        held_by("SELECT tenant_id FROM item WHERE id::text = $1", front).await,
    );
    let fields: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT fields FROM item WHERE tenant_id = $1 AND type LIKE 'bg43b_type_%' AND fields ? 'field_file'",
    )
    .bind(tenant)
    .fetch_all(&app.db)
    .await
    .expect("item fields");
    if fields.len() != 1 {
        problems.lock().expect("problems").push(format!(
            "expected 1 item with references, found {}",
            fields.len()
        ));
    }
    for fields in fields {
        let next = fields["field_next"]["target_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        check(
            format!("item reference {next}"),
            held_by("SELECT tenant_id FROM item WHERE id::text = $1", next).await,
        );
        let file = fields["field_file"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        check(
            format!("file reference {file}"),
            held_by(
                "SELECT tenant_id FROM file_managed WHERE id::text = $1",
                file,
            )
            .await,
        );
        for tag in fields["field_tags"].as_array().into_iter().flatten() {
            let tag = tag.as_str().unwrap_or_default().to_string();
            check(
                format!("tag reference {tag}"),
                held_by(
                    "SELECT tenant_id FROM category_tag_rows WHERE id::text = $1",
                    tag,
                )
                .await,
            );
        }
    }
    let parents: Vec<Uuid> = sqlx::query_scalar(
        "SELECT h.parent_id FROM category_tag_hierarchy h JOIN category_tag_rows t ON t.id = h.tag_id \
         WHERE t.tenant_id = $1 AND t.label LIKE 'BG43b %' AND h.parent_id IS NOT NULL",
    )
    .bind(tenant)
    .fetch_all(&app.db)
    .await
    .expect("tag parents");
    if parents.len() != 1 {
        problems
            .lock()
            .expect("problems")
            .push(format!("expected 1 tag parent, found {}", parents.len()));
    }
    for parent in parents {
        let holder = held_by(
            "SELECT tenant_id FROM category_tag_rows WHERE id::text = $1",
            parent.to_string(),
        )
        .await;
        check(format!("tag parent {parent}"), holder);
    }
    problems.into_inner().expect("problems")
}

/// One starter directory imported into site A, then site B, gives two copies:
/// no id in common, and every reference inside each copy names that copy's
/// own rows. The second import prints what it remapped.
#[test]
fn one_config_directory_loads_into_two_sites_as_independent_copies() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43b-a", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43b-b", admin).await;
        let set = starter_set(app);

        let first = import_starter(app, tenant_a, set.dir.path(), false)
            .await
            .expect("import into A");
        let second = import_starter(app, tenant_b, set.dir.path(), false)
            .await
            .expect("import into B");

        let (a, b) = (
            starter_ids(app, tenant_a).await,
            starter_ids(app, tenant_b).await,
        );
        let mut failures = Vec::new();
        for ((table, ids_a), (_, ids_b)) in a.iter().zip(&b) {
            if ids_a.is_empty() || ids_a.len() != ids_b.len() {
                failures.push(format!("{table}: A holds {ids_a:?}, B holds {ids_b:?}"));
            }
            if ids_a.iter().any(|id| ids_b.contains(id)) {
                failures.push(format!("{table}: A and B share an id"));
            }
        }
        failures.extend(starter_reference_holders(app, tenant_a).await);
        failures.extend(starter_reference_holders(app, tenant_b).await);
        if !first.remapped.is_empty() {
            failures.push(format!("the first import remapped {:?}", first.remapped));
        }
        let expected: std::collections::BTreeMap<String, usize> = [
            ("item", 2),
            ("url_alias", 2),
            ("menu_link", 2),
            ("file", 1),
            ("tag", 2),
        ]
        .into_iter()
        .map(|(t, n)| (t.to_string(), n))
        .collect();
        if second.remapped != expected {
            failures.push(format!("the second import remapped {:?}", second.remapped));
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// A dry run into the second site names the same remaps and writes nothing.
#[test]
fn a_dry_run_into_a_second_site_reports_the_remaps_and_writes_nothing() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43b-da", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43b-db", admin).await;
        let set = starter_set(app);
        import_starter(app, tenant_a, set.dir.path(), false)
            .await
            .expect("import into A");
        let before = site_checksums(app, tenant_b).await;

        let dry = import_starter(app, tenant_b, set.dir.path(), true)
            .await
            .expect("dry run into B");

        assert_eq!(dry.remapped.get("item"), Some(&2), "{:?}", dry.remapped);
        assert_eq!(
            site_checksums(app, tenant_b).await,
            before,
            "the dry run wrote"
        );
    });
}

/// Editing or deleting a row of A's copy leaves B's copy as it was.
#[test]
fn editing_or_deleting_one_copy_leaves_the_other_untouched() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43b-ea", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43b-eb", admin).await;
        let set = starter_set(app);
        import_starter(app, tenant_a, set.dir.path(), false)
            .await
            .expect("import into A");
        import_starter(app, tenant_b, set.dir.path(), false)
            .await
            .expect("import into B");
        let before = site_checksums(app, tenant_b).await;

        // A's item changes, then goes, with its alias and menu links.
        for sql in [
            "UPDATE item SET title = 'edited on A' WHERE id = $1",
            "DELETE FROM url_alias WHERE tenant_id = $2 AND source = '/item/' || $1::text",
            "DELETE FROM item WHERE kind = 7 AND tenant_id = $2 AND fields ? 'parent'",
            "DELETE FROM item WHERE kind = 7 AND tenant_id = $2",
            "UPDATE item SET current_revision_id = NULL WHERE id = $1",
            "DELETE FROM item_revision WHERE item_id = $1",
            "DELETE FROM item WHERE id = $1",
        ] {
            let mut query = sqlx::query(sql).bind(set.item);
            if sql.contains("$2") {
                query = query.bind(tenant_a);
            }
            query.execute(&app.db).await.expect("change A");
        }

        let mut failures = Vec::new();
        if site_checksums(app, tenant_b).await != before {
            failures.push("B's copy changed".to_string());
        }
        failures.extend(starter_reference_holders(app, tenant_b).await);
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// A second import of the directory into either site changes nothing.
#[test]
fn importing_the_directory_again_into_either_site_changes_nothing() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43b-ra", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43b-rb", admin).await;
        let set = starter_set(app);
        for tenant in [tenant_a, tenant_b] {
            import_starter(app, tenant, set.dir.path(), false)
                .await
                .expect("first import");
        }
        let mut failures = Vec::new();
        for tenant in [tenant_a, tenant_b] {
            let again = import_starter(app, tenant, set.dir.path(), false)
                .await
                .expect("second import");
            if again.total() != 0 || again.unchanged == 0 {
                failures.push(format!("{tenant}: {again:?}"));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// B's export imports back into B unchanged, and into a third site C as a
/// copy of its own, remapped again, every reference inside C.
#[test]
fn an_export_of_a_copy_reimports_unchanged_and_loads_into_a_third_site() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43b-xa", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43b-xb", admin).await;
        let (_, tenant_c) = seed_site(app, "bg43b-xc", admin).await;
        let set = starter_set(app);
        for tenant in [tenant_a, tenant_b] {
            import_starter(app, tenant, set.dir.path(), false)
                .await
                .expect("import");
        }
        let storage = config_storage(app).with_files(app.state.files().clone());
        let scope = tenant_scope::of_site(&app.db, &machine_name_of(app, tenant_b).await)
            .await
            .expect("B's scope");
        let out = tempfile::tempdir().expect("export dir");
        tenant_scope::scope(
            scope,
            config_yaml::export_config(&storage, &app.db, out.path(), false),
        )
        .await
        .expect("export B");

        let back = import_starter(app, tenant_b, out.path(), false)
            .await
            .expect("import into B");
        let into_c = import_starter(app, tenant_c, out.path(), false)
            .await
            .expect("import into C");

        let mut failures = Vec::new();
        if back.total() != 0 || !back.remapped.is_empty() {
            failures.push(format!("B's own export changed B: {back:?}"));
        }
        // B's export holds exactly B's items: the starter set's two and,
        // where the media types are installed, the one media item that owns
        // B's copy of the starter file (BG15 part 2a), each remapped into C.
        // Its tiles and menu links are items too, in files of their own, and a tag is one
        // since BG11 part 13, exported and remapped as a `tag`. Its owner's profile goes with the
        // account, which no export holds.
        let b_items: std::collections::BTreeSet<Uuid> = sqlx::query_scalar(
            "SELECT id FROM item WHERE tenant_id = $1 AND kind NOT IN (2, 4, 6, 7)",
        )
        .bind(tenant_b)
        .fetch_all(&app.db)
        .await
        .expect("B's items")
        .into_iter()
        .collect();
        let b_owners: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT f.media_id) FROM file_managed f \
             JOIN item i ON i.id = f.media_id WHERE i.tenant_id = $1",
        )
        .bind(tenant_b)
        .fetch_one(&app.db)
        .await
        .expect("B's media items");
        let exported: std::collections::BTreeSet<Uuid> = std::fs::read_dir(out.path())
            .expect("read the export")
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.strip_prefix("item.")?
                    .strip_suffix(".yml")?
                    .parse()
                    .ok()
            })
            .collect();
        if b_owners > 1
            || i64::try_from(b_items.len()) != Ok(2 + b_owners)
            || exported != b_items
            || into_c.remapped.get("item") != Some(&b_items.len())
        {
            failures.push(format!(
                "B holds {b_items:?} ({b_owners} media), its export {exported:?}, \
                 and C's import remapped {:?}",
                into_c.remapped
            ));
        }
        let ids = |held: Vec<(&'static str, Vec<Uuid>)>| -> Vec<Uuid> {
            held.into_iter().flat_map(|(_, ids)| ids).collect()
        };
        let (b, c) = (
            ids(starter_ids(app, tenant_b).await),
            ids(starter_ids(app, tenant_c).await),
        );
        if c.is_empty() || c.iter().any(|id| b.contains(id)) {
            failures.push("C shares an id with B".to_string());
        }
        failures.extend(starter_reference_holders(app, tenant_c).await);
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// Without `--site` an import keeps every id and remaps nothing.
#[test]
fn an_import_with_no_site_keeps_every_id() {
    run_test(async {
        let app = host_app();
        // Alone: it imports a network item type with a reference field, which
        // adds a reverse reference read to every item page, and the thousand
        // sites measurement must not see that change half way. Held until
        // the cleanup has removed the type again.
        common::hold_until_cleanup(cache_turn_write().await);
        let set = starter_set(app);
        // The network's own front page is not this test's to change.
        std::fs::remove_file(set.dir.path().join("variable.site_front_page.yml"))
            .expect("drop the variable");
        let db = app.db.clone();
        let (item, suffix) = (set.item, set.suffix.clone());
        defer_cleanup(move || async move {
            drop_items_of_type(&db, &format!("bg43b_type_{suffix}")).await;
            for sql in [
                "DELETE FROM url_alias WHERE alias LIKE '/bg43b-%' || $1",
                "DELETE FROM item WHERE kind = 7 AND title LIKE 'BG43b %' || $1 AND fields ? 'parent'",
                "DELETE FROM item WHERE kind = 7 AND title LIKE 'BG43b %' || $1",
                "DELETE FROM item WHERE id IN (SELECT media_id FROM file_managed WHERE filename = 'bg43b-' || $1 || '.txt')",
                "DELETE FROM file_managed WHERE filename = 'bg43b-' || $1 || '.txt'",
                "DELETE FROM item_type WHERE type = 'bg43b_type_' || $1",
                "DELETE FROM category_tag WHERE label LIKE 'BG43b %' || $1",
            ] {
                let _ = sqlx::query(sql).bind(&suffix).execute(&db).await;
            }
        });

        let storage = config_storage(app).with_files(app.state.files().clone());
        let result = config_yaml::import_config(&storage, &app.db, set.dir.path(), false)
            .await
            .expect("import with no site");

        let stored: Option<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE id = $1")
            .bind(item)
            .fetch_optional(&app.db)
            .await
            .expect("item");
        assert!(
            stored == Some(item) && result.remapped.is_empty(),
            "{result:?}"
        );
    });
}

/// B keeps its own copy under its own ids when A drops the original rows: a
/// rerun into B finds its rows and changes nothing.
#[test]
fn a_rerun_into_a_copy_still_finds_its_rows_after_the_other_site_drops_the_originals() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43b-fa", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43b-fb", admin).await;
        let set = starter_set(app);
        for tenant in [tenant_a, tenant_b] {
            import_starter(app, tenant, set.dir.path(), false)
                .await
                .expect("import");
        }
        let before = starter_ids(app, tenant_b).await;
        for sql in [
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM item WHERE kind = 7 AND tenant_id = $1 AND fields ? 'parent'",
            "DELETE FROM item WHERE kind = 7 AND tenant_id = $1",
            "UPDATE item SET current_revision_id = NULL WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
        ] {
            sqlx::query(sql)
                .bind(tenant_a)
                .execute(&app.db)
                .await
                .expect("drop A's rows");
        }

        let again = import_starter(app, tenant_b, set.dir.path(), false)
            .await
            .expect("rerun into B");

        assert!(
            again.total() == 0 && starter_ids(app, tenant_b).await == before,
            "{again:?}"
        );
    });
}

/// A front page naming another site's item, with no file for that item in the
/// directory, is refused and nothing is written.
#[test]
fn a_path_naming_another_sites_item_the_files_do_not_carry_is_refused() {
    run_test(async {
        let app = host_app();
        let _turn = cache_turn_read().await;
        NETWORK_GROUP_TYPES.hold_shared().await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_, tenant_a) = seed_site(app, "bg43b-na", admin).await;
        let (_, tenant_b) = seed_site(app, "bg43b-nb", admin).await;
        let set = starter_set(app);
        import_starter(app, tenant_a, set.dir.path(), false)
            .await
            .expect("import into A");

        let only_front_page = tempfile::tempdir().expect("config dir");
        std::fs::write(
            only_front_page.path().join("variable.site_front_page.yml"),
            json!({"key": "site_front_page", "value": format!("/item/{}", set.item)}).to_string(),
        )
        .expect("config file");
        let before = site_checksums(app, tenant_b).await;
        let outcome = import_starter(app, tenant_b, only_front_page.path(), false).await;
        let error = format!("{:#}", outcome.expect_err("the import is refused"));
        assert!(error.contains("variable.site_front_page.yml"), "{error}");
        assert_eq!(site_checksums(app, tenant_b).await, before, "it wrote");
    });
}
