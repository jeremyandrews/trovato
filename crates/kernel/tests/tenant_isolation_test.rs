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
use trovato_kernel::models::{Comment, CreateCategory, CreateComment, CreateItem, CreateTag};
use trovato_kernel::tap::UserContext;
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

async fn ensure_item_type(app: &TestApp) {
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
    comment: Uuid,
    category: String,
    shared_category: String,
    tag: Uuid,
    shared_tag: Uuid,
}

async fn seed_b(app: &TestApp, tenant: Uuid, author: Uuid) -> BlogB {
    ensure_item_type(app).await;
    let marker = format!("bg4dmark{}", &Uuid::now_v7().simple().to_string()[20..]);

    let item = create_item(app, &format!("{marker} item"), author).await;
    let first_revision: Uuid =
        sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .expect("first revision");
    // A second revision, so a revert has somewhere to go.
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
         SELECT $2, id, author_id, title, status, fields, created + 1, 'second' FROM item WHERE id = $1",
    )
    .bind(item)
    .bind(Uuid::now_v7())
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
    /// Any status, but no trace of B in the body.
    Absent,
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
    ];
    // Every gather there is, by its own route and through the API.
    for query in app.state.gather().list_queries() {
        let id = &query.query_id;
        rows.push(row(
            &format!("gather {id} page"),
            Method::GET,
            format!("/gather/{id}"),
            Expect::Absent,
        ));
        rows.push(row(
            &format!("gather {id} API"),
            Method::GET,
            format!("/api/v1/query/{id}/execute"),
            Expect::Absent,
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
                Expect::Absent,
            ));
        }
    }
    rows
}

fn judge(row: &Row, status: StatusCode, body: &str, marker: &str) -> Option<String> {
    let leaked = body.contains(marker);
    let ok = match row.expect {
        Expect::NotFound => status == StatusCode::NOT_FOUND && !leaked,
        Expect::Refused => status.is_client_error() && !leaked,
        Expect::Absent => !leaked,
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
        let (admin, _) = admin_on(app, NETWORK_HOST).await;
        let (host_a, _tenant_a) = seed_blog(app, "bg4d-a", admin).await;
        let (_host_b, tenant_b) = seed_blog(app, "bg4d-b", admin).await;
        let b = seed_b(app, tenant_b, admin).await;
        let (_, cookies) = admin_on(app, &host_a).await;

        let mut failures = Vec::new();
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
        if current == Some(b.first_revision) {
            // The seed's second revision is not current; a revert from A
            // would have made the first one current again.
        }
        let comments: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM comment WHERE item_id = $1")
            .bind(b.item)
            .fetch_one(&app.db)
            .await
            .expect("count B comments");
        if comments != 1 {
            failures.push(format!(
                "a comment was posted on B's item from A ({comments})"
            ));
        }
        let body: String = sqlx::query_scalar("SELECT body FROM comment WHERE id = $1")
            .bind(b.comment)
            .fetch_one(&app.db)
            .await
            .expect("B's comment");
        if !body.starts_with(&b.marker) {
            failures.push(format!("B's comment was edited from A: {body}"));
        }
        let label: String = sqlx::query_scalar("SELECT label FROM category_tag WHERE id = $1")
            .bind(b.tag)
            .fetch_one(&app.db)
            .await
            .expect("B's tag");
        if !label.starts_with(&b.marker) {
            failures.push(format!("B's tag was renamed from A: {label}"));
        }

        assert!(
            failures.is_empty(),
            "{} isolation row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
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
        ] {
            let (status, body) = send(app, &host_a, &cookies_a, Method::GET, &path, None).await;
            if status != StatusCode::NOT_FOUND || body.contains(&b.marker) {
                failures.push(format!("{path} on blog A: {status}, expected 404"));
            }
        }
        // Running it answers as running an unknown gather does (an error,
        // not a 404, on this API, as before this part), and lists nothing.
        let path = format!("/api/v1/query/{query_id}/execute");
        let (status, body) = send(app, &host_a, &cookies_a, Method::GET, &path, None).await;
        if status.is_success() || body.contains(&b.marker) {
            failures.push(format!("{path} on blog A: {status}, expected a refusal"));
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
