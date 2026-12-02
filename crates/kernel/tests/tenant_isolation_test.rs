#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Blog isolation in `host` resolution mode (hosted tenancy part 2, BG4d).
//!
//! One table driven suite, meant to grow with every later part: each row is
//! a request made on blog A's host against something seeded on blog B, and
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
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{
    Comment, CreateCategory, CreateComment, CreateItem, CreateTag, Item, UpdateCategory,
    UpdateComment, UpdateTag,
};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.tenant-isolation-test.invalid";
const BASE_DOMAIN: &str = "tenant-isolation-test.invalid";
const ITEM_TYPE: &str = "tenant_isolation_test";
const TYPE_SEED_LOCK: i64 = 0x_B64D_0000_0001;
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

/// How many running tests of this file use the fixture type: the last one to
/// finish removes it, so the suite leaves no type behind.
static TYPE_USERS: tokio::sync::Mutex<usize> = tokio::sync::Mutex::const_new(0);

/// The fixture item type, for the length of the calling test. Register it
/// before anything of the type is made: cleanups run last first, so it is
/// removed after the test's items are.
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
         VALUES ($1, 'Tenant Isolation Test', 'Fixture type', true, 'Title', 'core', '{}'::jsonb) \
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
            "Tenant Isolation Test",
            Some("Fixture type"),
            json!({ "fields": [] }),
        )
        .await
        .ok();
    drop(users);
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

/// A blog made through the production service, with its own domain. Every
/// row any test put on it is removed with it.
async fn seed_blog(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid) {
    let suffix = &Uuid::now_v7().simple().to_string()[16..];
    let created = trovato_kernel::services::tenant_service::create_blog(
        &app.db,
        label,
        &format!("{label}-{suffix}"),
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create blog");
    let tenant = created.tenant.id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        // Children before parents: the content tables reference `tenant`
        // without a cascade.
        for sql in [
            "DELETE FROM comment WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM category_tag WHERE tenant_id = $1",
            "DELETE FROM category WHERE tenant_id = $1",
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
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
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
    app.state.lockout().clear_all(&name).await.ok();
    let ip = common::test_ip_for(&name);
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
    (id, extract_cookies(&response))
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
    body: Option<serde_json::Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(path)
        .header(header::HOST, host);
    if method != Method::GET {
        builder = builder.header("X-CSRF-Token", csrf(app, host, cookies).await);
    }
    let request = match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    }
    .unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    (status, text_of(response).await)
}

async fn create_item(app: &TestApp, title: &str, author: Uuid) -> Uuid {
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
struct BlogB {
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

/// Callers take [`ensure_item_type`] first, before any blog is seeded.
async fn seed_b(app: &TestApp, tenant: Uuid, author: Uuid) -> BlogB {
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

    let comment = Comment::create(
        &app.db,
        CreateComment {
            item_id: item,
            parent_id: None,
            author_id: author,
            subject: Some(format!("{marker} subject")),
            body: format!("{marker} comment body"),
            body_format: None,
            status: Some(1),
        },
    )
    .await
    .expect("seed comment")
    .id;

    let suffix = &Uuid::now_v7().simple().to_string()[20..];
    let category = format!("bg4d_b_{suffix}");
    let shared_category = format!("bg4d_shared_{suffix}");
    // The shared vocabulary is every blog's, so its own label carries no
    // marker; B's vocabulary and every tag do.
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
        let _ = sqlx::query("DELETE FROM category_tag WHERE category_id = $1")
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

    // Move all of it onto B. The shared category stays on the default
    // tenant: it stands for a vocabulary every blog uses, B's tag in it is
    // still B's alone.
    // `item_revision` rows are immutable to a normal session (a trigger
    // refuses every update), so the move runs as a replica session, which
    // skips that trigger, in one transaction of its own.
    let mut tx = app.db.begin().await.expect("begin move onto B");
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await
        .expect("replica session");
    for sql in [
        "UPDATE item SET tenant_id = $1, created = $3, changed = $3 WHERE id = $2",
        "UPDATE item_revision SET tenant_id = $1 WHERE item_id = $2 AND $3 > 0",
        "UPDATE comment SET tenant_id = $1 WHERE item_id = $2 AND $3 > 0",
    ] {
        sqlx::query(sql)
            .bind(tenant)
            .bind(item)
            .bind(FUTURE)
            .execute(&mut *tx)
            .await
            .expect("move onto B");
    }
    sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2")
        .bind(second_revision)
        .bind(item)
        .execute(&mut *tx)
        .await
        .expect("second revision current");
    tx.commit().await.expect("commit move onto B");
    sqlx::query("UPDATE category SET tenant_id = $1 WHERE id = $2")
        .bind(tenant)
        .bind(&category)
        .execute(&app.db)
        .await
        .expect("move category onto B");
    sqlx::query("UPDATE category_tag SET tenant_id = $1 WHERE id = ANY($2)")
        .bind(tenant)
        .bind(&tags)
        .execute(&app.db)
        .await
        .expect("move tags onto B");
    // Nothing cached from the seed may answer for the database.
    app.state.items().invalidate(item);
    app.state.categories().invalidate_cache(&category);
    app.state.categories().invalidate_cache(&shared_category);

    BlogB {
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
}

struct Row {
    description: String,
    method: Method,
    path: String,
    body: Option<serde_json::Value>,
    expect: Expect,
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
        body: Some(body),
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

fn read_rows(app: &TestApp, b: &BlogB) -> Vec<Row> {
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
            json!({ "title": "overwritten from blog A", "fields": {} }),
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
            json!({ "body": "posted from blog A" }),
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
            json!({ "body": "edited from blog A" }),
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
            json!({ "label": "renamed from blog A" }),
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
            json!({ "label": "renamed from blog A" }),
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
            .chain(query.display.canonical_url.clone())
            .filter(|path| !path.contains('{'));
        for path in own_paths {
            rows.push(row(
                &format!("gather {id} at {path}"),
                Method::GET,
                path,
                absent,
            ));
        }
    }
    rows
}

/// Listings that show B's marker on B's own host; the matching rows on A
/// must not.
fn positive_controls(b: &BlogB) -> Vec<String> {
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
fn a_request_on_blog_a_never_reaches_blog_b() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, cookies_network) = admin_on(app, NETWORK_HOST).await;
        let (host_a, _tenant_a) = seed_blog(app, "bg4d-a", admin).await;
        let (host_b, tenant_b) = seed_blog(app, "bg4d-b", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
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
        // network host, and nothing of it answers on A (rows below).
        let (status, body) = send(
            app,
            NETWORK_HOST,
            &cookies_network,
            Method::GET,
            "/api/v1/query/audit_log_admin/execute",
            None,
        )
        .await;
        if !status.is_success() || !body.contains(&b.marker) {
            failures.push(format!(
                "positive control: the audit log on the network host got {status}"
            ));
        }

        for row in read_rows(app, &b) {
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
/// blog A's request scope, so a refusal cannot come from a form token, a
/// CSRF check or a route guard: only the tenant filter stands between A and
/// B here.
#[test]
fn a_service_write_scoped_to_blog_a_never_touches_blog_b() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_blog(app, "bg4d-sa", admin).await;
        let (_host_b, tenant_b) = seed_blog(app, "bg4d-sb", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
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
                    Comment::update(
                        &app.db,
                        b.comment,
                        UpdateComment {
                            body: Some("edited from blog A".to_string()),
                            ..UpdateComment::default()
                        },
                    )
                    .await
                    .is_ok_and(|updated| updated.is_some()),
                ),
                (
                    "delete B's comment",
                    Comment::delete(&app.db, b.comment).await.unwrap_or(false),
                ),
                (
                    "rename B's tag",
                    categories
                        .update_tag(
                            b.tag,
                            UpdateTag {
                                label: Some("renamed from blog A".to_string()),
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
                                label: Some("renamed from blog A".to_string()),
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
                    Comment::create(
                        &app.db,
                        CreateComment {
                            item_id: b.item,
                            parent_id: None,
                            author_id: admin,
                            subject: None,
                            body: "commented from blog A".to_string(),
                            body_format: None,
                            status: Some(1),
                        },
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
                        "drafted from blog A",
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

        // Network wide writes a blog host may not make at all. Each refusal
        // must name the network host, so it cannot pass as an unrelated
        // failure (the stage id is one nothing has, so nothing would be
        // published even if the guard were missing).
        let network_only: Vec<(&str, String)> = tenant_scope::scope(on_a, async {
            let stage = app
                .state
                .stage()
                .publish(Uuid::now_v7())
                .await
                .map(|_| "published".to_string())
                .unwrap_or_else(|e| e.to_string());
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
            vec![("publish a stage", stage), ("add a stage tag", tag)]
        })
        .await;

        let mut failures: Vec<String> = attempts
            .into_iter()
            .filter(|(_, succeeded)| *succeeded)
            .map(|(what, _)| format!("{what}: succeeded from blog A"))
            .collect();
        for (what, outcome) in network_only {
            if !outcome.contains("network host") {
                failures.push(format!("{what} on blog A was not refused: {outcome}"));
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
            "{} scoped write(s) reached blog B:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// What a write from A could have done to B, as failures: everything the
/// seed made is still there, unchanged, and nothing was added.
async fn b_is_intact(app: &TestApp, b: &BlogB) -> Vec<String> {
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
    if !body.as_deref().is_some_and(|t| t.starts_with(&b.marker)) {
        failures.push(format!(
            "B's comment was edited or deleted from A: {body:?}"
        ));
    }
    for tag in [b.tag, b.shared_tag] {
        let label: Option<String> =
            sqlx::query_scalar("SELECT label FROM category_tag WHERE id = $1")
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
fn every_write_on_blog_a_stores_blog_a() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, tenant_a) = seed_blog(app, "bg4d-w", admin).await;
        let (_, cookies) = admin_on(app, &host_a).await;
        let marker = format!("bg4dw{}", &Uuid::now_v7().simple().to_string()[20..]);
        let mut failures = Vec::new();
        let mut expect_a = |what: &str, got: Option<Uuid>| {
            if got != Some(tenant_a) {
                failures.push(format!(
                    "{what}: stored {got:?}, expected blog A {tenant_a}"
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
            Some(json!({ "title": format!("{marker} item"), "fields": {}, "status": 1 })),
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
            Some(json!({ "title": format!("{marker} item edited"), "fields": {} })),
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
            Some(json!({ "body": format!("{marker} comment") })),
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
            let _ = sqlx::query("DELETE FROM category_tag WHERE category_id = $1")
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
            Some(json!({ "id": category, "label": format!("{marker} category"), "hierarchy": 1 })),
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
                Some(json!({
                    "category_id": category,
                    "label": format!("{marker} {label}"),
                    "parent_ids": parent_ids,
                })),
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
            let tenant =
                stored_tenant(app, "SELECT tenant_id FROM category_tag WHERE id = $1", *id).await;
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
            "{} write row(s) did not store blog A:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}

/// A gather that opts out with `"network_wide": true` lists every blog, and
/// is served on the configured network host only; on a blog's host it does
/// not exist. A gather that does not opt out lists only the network's own
/// rows even on the network host.
#[test]
fn a_network_wide_gather_answers_on_the_network_host_only() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, network_cookies) = admin_on(app, NETWORK_HOST).await;
        let (host_a, _) = seed_blog(app, "bg4d-n", admin).await;
        let (_, tenant_b) = seed_blog(app, "bg4d-nb", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        let (_, cookies_a) = admin_on(app, &host_a).await;

        let query_id = format!(
            "bg4d_network_{}",
            &Uuid::now_v7().simple().to_string()[20..]
        );
        let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(json!({
            "query_id": query_id,
            "label": "Every blog's newest items",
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
                failures.push(format!("{path} on blog A: {status}, expected 404"));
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

/// What a blog sees but does not own (the workflow stages, the network's
/// vocabularies) it cannot change, re-parent or expand into another blog's
/// tree; and the item and tag list caches answer for the right blog without
/// doing more work than a hit.
#[test]
fn a_blog_cannot_change_what_it_only_sees() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_blog(app, "bg4d-oa", admin).await;
        let (_host_b, tenant_b) = seed_blog(app, "bg4d-ob", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        let on_a = Scope {
            tenant: tenant_a,
            network_host: false,
        };
        let on_b = Scope {
            tenant: tenant_b,
            network_host: false,
        };
        let categories = app.state.categories();

        // Two workflow stages, the network's, which every blog sees.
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
                                label: Some("renamed from blog A".to_string()),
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
                                label: Some("renamed from blog A".to_string()),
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
        if !matches!(vocabulary_renamed, Ok(None)) {
            failures.push(format!(
                "renaming a shared vocabulary on A reported {vocabulary_renamed:?}"
            ));
        }
        match expanded {
            Ok(ids) if ids.is_empty() => {}
            other => failures.push(format!("B's tag expanded on A: {other:?}")),
        }
        let (stage_parents, stage_label): (i64, String) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM category_tag_hierarchy \
                     WHERE tag_id = $1 AND parent_id IS NOT NULL), \
                    (SELECT label FROM category_tag WHERE id = $1)",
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
        let vocabulary: String = sqlx::query_scalar("SELECT label FROM category WHERE id = $1")
            .bind(&b.shared_category)
            .fetch_one(&app.db)
            .await
            .expect("the shared vocabulary");
        if !vocabulary.starts_with("shared ") {
            failures.push(format!(
                "the shared vocabulary changed from A: {vocabulary}"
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

        // A known foreign item is answered from the cache: once A has asked
        // for B's item, even the row moving onto A is not read again until
        // the cache is told.
        let items = app.state.items();
        let first = tenant_scope::scope(on_a, items.load(b.item)).await;
        sqlx::query("UPDATE item SET tenant_id = $1 WHERE id = $2")
            .bind(tenant_a)
            .bind(b.item)
            .execute(&app.db)
            .await
            .expect("move B's item onto A");
        let again = tenant_scope::scope(on_a, items.load(b.item)).await;
        sqlx::query("UPDATE item SET tenant_id = $1 WHERE id = $2")
            .bind(tenant_b)
            .bind(b.item)
            .execute(&app.db)
            .await
            .expect("move B's item back");
        items.invalidate(b.item);
        if !matches!(first, Ok(None)) || !matches!(again, Ok(None)) {
            failures.push(format!(
                "a cached foreign item was read again: first {:?}, again {:?}",
                first.map(|i| i.map(|i| i.title)),
                again.map(|i| i.map(|i| i.title))
            ));
        }

        // A tag A adds to a shared vocabulary leaves B's warm list of it a
        // hit: B's tag renamed behind the cache's back still lists by its
        // cached label.
        let warm = tenant_scope::scope(on_b, categories.list_tags(&b.shared_category))
            .await
            .expect("B's list");
        let a_tag = tenant_scope::scope(
            on_a,
            categories.create_tag(CreateTag {
                category_id: b.shared_category.clone(),
                label: "A's own tag".to_string(),
                description: None,
                slug: None,
                weight: None,
                parent_ids: None,
            }),
        )
        .await
        .expect("A's tag");
        sqlx::query("UPDATE category_tag SET label = 'renamed behind the cache' WHERE id = $1")
            .bind(b.shared_tag)
            .execute(&app.db)
            .await
            .expect("rename B's tag");
        let after = tenant_scope::scope(on_b, categories.list_tags(&b.shared_category))
            .await
            .expect("B's list again");
        sqlx::query("UPDATE category_tag SET label = $1 WHERE id = $2")
            .bind(format!("{} tag", b.marker))
            .bind(b.shared_tag)
            .execute(&app.db)
            .await
            .expect("restore B's tag");
        sqlx::query("DELETE FROM category_tag WHERE id = $1")
            .bind(a_tag.id)
            .execute(&app.db)
            .await
            .expect("remove A's tag");
        categories.clear_local();
        let labels = |tags: &[trovato_kernel::models::Tag]| {
            tags.iter().map(|t| t.label.clone()).collect::<Vec<_>>()
        };
        if labels(&after) != labels(&warm) {
            failures.push(format!(
                "B's warm tag list was dropped by A's write: {:?} then {:?}",
                labels(&warm),
                labels(&after)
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

/// A parent that does not exist, or is another blog's, is refused and
/// leaves the tag's hierarchy as it was, inside a `host` request and outside
/// one.
#[test]
fn a_refused_parent_leaves_the_hierarchy_as_it_was() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_blog(app, "bg4d-pa", admin).await;
        let (_host_b, tenant_b) = seed_blog(app, "bg4d-pb", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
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
/// request's blog's tags; and a network wide definition run directly on a
/// blog host is refused.
#[test]
fn a_gather_from_a_shared_table_joins_only_this_blogs_tags() {
    run_test(async {
        let app = host_app();
        ensure_item_type(app).await;
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (_host_a, tenant_a) = seed_blog(app, "bg4d-ga", admin).await;
        let (_host_b, tenant_b) = seed_blog(app, "bg4d-gb", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        common::ensure_plugin_tables(app, "trovato_redirects");
        let slug: String = sqlx::query_scalar("SELECT slug FROM category_tag WHERE id = $1")
            .bind(b.tag)
            .fetch_one(&app.db)
            .await
            .expect("B's tag slug");
        let source = format!("/{}", b.marker);
        sqlx::query("INSERT INTO redirect (source, destination) VALUES ($1, $2)")
            .bind(&source)
            .bind(&slug)
            .execute(&app.db)
            .await
            .expect("seed a redirect");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM redirect WHERE source = $1")
                .bind(&source)
                .execute(&db)
                .await;
        });
        let definition: trovato_kernel::gather::QueryDefinition = serde_json::from_value(json!({
            "base_table": "redirect",
            "stage_aware": false,
            "fields": [
                { "field_name": "source", "table_alias": null, "label": null },
                { "field_name": "label", "table_alias": "t", "label": "tag_label" }
            ],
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
            Ok(rows) if !rows.contains(&format!("{} tag", b.marker)) => {}
            other => failures.push(format!("the join on blog A: {other:?}")),
        }

        let network_wide: trovato_kernel::gather::QueryDefinition =
            serde_json::from_value(json!({ "base_table": "item", "network_wide": true }))
                .expect("definition");
        if let Ok(rows) = tenant_scope::scope(on_a, run(network_wide)).await {
            failures.push(format!(
                "a network wide definition answered on blog A: {} byte(s)",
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
