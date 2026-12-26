// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Item kinds (BG11 part 5a): every item has a kind copied from its type by
//! the database, and every gather, feed and item listing returns content
//! items only unless it asks for another kind.
//!
//! Each test seeds one type of every kind (`content`, `comment`, `tag`,
//! `form`, `profile`, and `media` since BG15 part 2a) through `ItemType`,
//! each with a published, promoted item and an unpublished one, and runs a
//! listing over them. Titles carry the
//! test's own stamp, so another file's items never decide an assertion.

mod common;

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use trovato_kernel::gather::GatherService;
use trovato_kernel::gather::types::{
    FilterOperator, FilterValue, GatherQuery, QueryDefinition, QueryDisplay, QueryFilter,
    QuerySort, SortDirection,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItemType, Item, ItemType};
use trovato_kernel::routes::feed::build_feed_router;
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use uuid::Uuid;

const KINDS: [&str; 6] = ["content", "comment", "tag", "form", "profile", "media"];

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// One type of each kind, and two items of each type.
struct Seed {
    stamp: String,
    /// `(kind, type name)`.
    types: Vec<(&'static str, String)>,
}

impl Seed {
    fn type_of(&self, kind: &str) -> &str {
        &self.types.iter().find(|(k, _)| *k == kind).unwrap().1
    }
    fn published(&self, kind: &str) -> String {
        format!("PUB {kind} {}", self.stamp)
    }
    fn draft(&self, kind: &str) -> String {
        format!("DRAFT {kind} {}", self.stamp)
    }
    fn non_content(&self) -> impl Iterator<Item = &'static str> {
        KINDS.into_iter().filter(|k| *k != "content")
    }
}

/// Remove, when the test ends, every row of the given types, and their
/// definitions from the shared registry.
fn forget_types(app: &TestApp, names: Vec<String>) {
    let pool = app.db.clone();
    let registry = Arc::clone(app.state.content_types());
    common::defer_cleanup(move || async move {
        for name in &names {
            registry.invalidate(name);
        }
        let _ = sqlx::query(
            "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE type = ANY($1))",
        )
        .bind(&names)
        .execute(&pool)
        .await;
        let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE type = ANY($1)")
            .bind(&names)
            .execute(&pool)
            .await;
        let _ = sqlx::query(
            "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE type = ANY($1))",
        )
        .bind(&names)
        .execute(&pool)
        .await;
        let _ = sqlx::query("DELETE FROM item WHERE type = ANY($1)")
            .bind(&names)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_type WHERE type = ANY($1)")
            .bind(&names)
            .execute(&pool)
            .await;
    });
}

async fn insert_item(
    pool: &PgPool,
    item_type: &str,
    title: &str,
    status: i16,
    promote: i16,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
         fields, promote, sticky) VALUES ($1, $2, $3, $4, $5, $6, $6, $7, '{}'::jsonb, $8, 1)",
    )
    .bind(id)
    .bind(item_type)
    .bind(title)
    .bind(status)
    .bind(Uuid::nil())
    .bind(chrono::Utc::now().timestamp())
    .bind(LIVE_STAGE_ID)
    .bind(promote)
    .execute(pool)
    .await
    .expect("insert an item");
    // One live revision, so the moderation listings (which read revision
    // history) see the item.
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
         moderation_state, tenant_id, retention_days) \
         SELECT $1, id, author_id, title, status, fields, created, NULL, tenant_id, retention_days \
         FROM item WHERE id = $2",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .execute(pool)
    .await
    .expect("insert a revision");
    id
}

/// The settings of the seeded type of `kind`: no fields, moderated; a media
/// type also names its source and the source field it needs (BG15 part 2a).
fn settings_of(kind: &str) -> Value {
    if kind == "media" {
        return json!({
            "fields": [{ "field_name": "file", "field_type": "File", "label": "File" }],
            "media": { "source": "file", "source_field": "file" },
            "moderation": true
        });
    }
    json!({ "fields": [], "moderation": true })
}

async fn seed(app: &TestApp) -> Seed {
    let stamp = Uuid::now_v7().simple().to_string()[12..].to_string();
    let mut types = Vec::new();
    // Registered before the first type exists, so a failed creation still
    // removes the ones made.
    forget_types(
        app,
        KINDS
            .iter()
            .map(|kind| format!("k5a_{kind}_{}", &stamp[stamp.len() - 12..]))
            .collect(),
    );
    for kind in KINDS {
        let name = format!("k5a_{kind}_{}", &stamp[stamp.len() - 12..]);
        let settings = settings_of(kind);
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: name.clone(),
                label: name.clone(),
                description: None,
                has_title: Some(true),
                title_label: Some("Title".to_string()),
                plugin: "core".to_string(),
                settings: Some(settings.clone()),
                kind: kind.to_string(),
            },
        )
        .await
        .expect("create a type of this kind");
        app.state
            .content_types()
            .replace(&name, &name, None, settings)
            .await
            .ok();
        types.push((kind, name));
    }
    let seed = Seed { stamp, types };
    for kind in KINDS {
        insert_item(&app.db, seed.type_of(kind), &seed.published(kind), 1, 1).await;
        insert_item(&app.db, seed.type_of(kind), &seed.draft(kind), 0, 0).await;
    }
    seed
}

/// Assert `text` names the content items and none of another kind's.
fn only_content(seed: &Seed, text: &str, what: &str, with_drafts: bool) {
    assert!(
        text.contains(&seed.published("content")),
        "{what}: the content item is missing: {text}"
    );
    if with_drafts {
        assert!(
            text.contains(&seed.draft("content")),
            "{what}: the unpublished content item is missing"
        );
    }
    for kind in seed.non_content() {
        assert!(
            !text.contains(&seed.published(kind)) && !text.contains(&seed.draft(kind)),
            "{what}: an item of kind {kind} was listed"
        );
    }
}

fn gather_over_stamp(seed: &Seed, id: &str, kinds: Option<Vec<&str>>) -> GatherQuery {
    let mut definition = QueryDefinition {
        base_table: "item".to_string(),
        filters: vec![QueryFilter {
            field: "title".to_string(),
            operator: FilterOperator::Contains,
            value: FilterValue::String(seed.stamp.clone()),
            table_alias: None,
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        }],
        sorts: vec![QuerySort {
            as_listed: false,
            table_alias: None,
            field: "created".to_string(),
            direction: SortDirection::Desc,
            nulls: None,
        }],
        ..Default::default()
    };
    if let Some(kinds) = kinds {
        definition.kinds = kinds.into_iter().map(String::from).collect();
    }
    GatherQuery {
        query_id: id.to_string(),
        label: "Kinds".to_string(),
        description: None,
        definition,
        display: QueryDisplay {
            items_per_page: Some(50),
            feed: Some(
                serde_json::from_value(json!({
                    "path": format!("/rss/{id}.xml"), "title": "Kinds",
                    "description": "Kinds", "items": 50,
                }))
                .expect("feed config"),
            ),
            ..Default::default()
        },
        plugin: "core".to_string(),
        created: 0,
        changed: 0,
    }
}

async fn register(app: &TestApp, query: &GatherQuery) {
    app.state
        .gather()
        .register_query(query.clone())
        .await
        .expect("register the gather");
    let pool = app.db.clone();
    let id = query.query_id.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
}

async fn run_gather(app: &TestApp, id: &str) -> Value {
    run_gather_as(app, id, admin()).await
}

/// [`run_gather`] for `viewer`: the rows it may see after the access check.
async fn run_gather_as(app: &TestApp, id: &str, viewer: UserContext) -> Value {
    let params = serde_json::from_value(json!({})).expect("default params");
    let result = trovato_kernel::routes::gather::execute_query_only(
        &app.state,
        id,
        params,
        None,
        viewer,
        Some(50),
        None,
    )
    .await
    .expect("run the gather");
    json!({ "items": result.items, "total": result.total })
}

async fn get_as(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Remove, when the test ends, the account named `name`.
fn forget_user(app: &TestApp, name: &str) {
    let pool = app.db.clone();
    let name = name.to_string();
    common::defer_cleanup(move || async move {
        // The account's items (an import is written under its author) go first,
        // or the foreign key keeps the account.
        for sql in [
            "DELETE FROM item_revision WHERE author_id IN (SELECT id FROM users WHERE name = $1) \
             OR item_id IN (SELECT id FROM item WHERE author_id IN \
                            (SELECT id FROM users WHERE name = $1))",
            "DELETE FROM item WHERE author_id IN (SELECT id FROM users WHERE name = $1)",
            "DELETE FROM users WHERE name = $1",
        ] {
            let _ = sqlx::query(sql).bind(&name).execute(&pool).await;
        }
    });
}

async fn admin_cookies(app: &TestApp) -> String {
    let name = common::username("k5a_adm");
    forget_user(app, &name);
    app.create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await
}

/// The `item_kind` registry, one for the network: the test that registers a
/// kind as a row, under the fixed code 900 its assertion names, holds it
/// alone; every other test here, whose gathers resolve kinds against it,
/// holds it shared, so neither copy of this target meets the other's row.
static KIND_REGISTRY: common::SiteLock = common::SiteLock::new("item_kind_registry");

#[test]
fn a_gather_without_kinds_lists_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let query = gather_over_stamp(&seed, &format!("k5a_default_{}", seed.stamp), None);
        register(app, &query).await;
        let out = run_gather(app, &query.query_id).await;
        only_content(&seed, &out.to_string(), "the default gather", true);
        assert_eq!(out["total"], 2, "the total counts content rows only: {out}");
        assert_eq!(out["items"].as_array().unwrap().len(), 2);
    });
}

#[test]
fn a_gather_of_kind_form_lists_the_form_item_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let query = gather_over_stamp(
            &seed,
            &format!("k5a_form_{}", seed.stamp),
            Some(vec!["form"]),
        );
        register(app, &query).await;
        let text = run_gather(app, &query.query_id).await.to_string();
        assert!(text.contains(&seed.published("form")), "{text}");
        for kind in ["content", "comment", "tag", "profile"] {
            assert!(
                !text.contains(&seed.published(kind)),
                "{kind} listed: {text}"
            );
        }
    });
}

/// A gather naming `kinds: ["form"]` is checked row by row by the Kind step
/// (BG11 part 6): a holder of `view any content` and `access content`, not
/// the administrator, gets no row, published or not; the administrator gets
/// both form items.
#[test]
fn a_gather_of_kind_form_is_closed_to_all_but_the_administrator() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let query = gather_over_stamp(
            &seed,
            &format!("k6_form_{}", seed.stamp),
            Some(vec!["form"]),
        );
        register(app, &query).await;

        let editor = UserContext::authenticated(
            Uuid::now_v7(),
            vec![
                "access content".to_string(),
                "view any content".to_string(),
                "edit any content".to_string(),
            ],
        );
        let out = run_gather_as(app, &query.query_id, editor).await;
        eprintln!("kinds [form] as a holder of view any content: {out}");
        assert_eq!(
            out["items"].as_array().map(Vec::len),
            Some(0),
            "a holder of view any content sees no form item: {out}"
        );
        let text = out.to_string();
        assert!(
            !text.contains(&seed.published("form")) && !text.contains(&seed.draft("form")),
            "{text}"
        );

        let out = run_gather_as(app, &query.query_id, admin()).await;
        eprintln!("kinds [form] as the administrator: {out}");
        let text = out.to_string();
        assert!(text.contains(&seed.published("form")), "{text}");
        assert!(text.contains(&seed.draft("form")), "{text}");
        assert_eq!(out["items"].as_array().map(Vec::len), Some(2), "{out}");
    });
}

#[test]
fn a_gather_naming_an_unknown_kind_is_refused() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let query = gather_over_stamp(
            &seed,
            &format!("k5a_bad_{}", seed.stamp),
            Some(vec!["nonsense"]),
        );
        // The name has a valid shape, so validation alone passes it; the
        // registry check where the gather is saved refuses it.
        let shape = gather_over_stamp(&seed, "k5a_shape", Some(vec!["Not A Name!"]));
        let errors = GatherService::validate_definition(&shape.definition);
        assert!(
            errors.iter().any(|e| e.contains("Not A Name!")),
            "validation must name the kind: {errors:?}"
        );
        let err = app
            .state
            .gather()
            .register_query(query)
            .await
            .expect_err("an unregistered kind is refused");
        assert!(err.to_string().contains("nonsense"), "{err}");
        // A stored gather without the key still reads as `["content"]`.
        let stored: QueryDefinition =
            serde_json::from_value(json!({ "base_table": "item" })).unwrap();
        assert!(stored.kinds.is_empty());
        assert!(GatherService::validate_definition(&stored).is_empty());
    });
}

#[test]
fn a_feed_of_a_default_gather_lists_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let query = gather_over_stamp(&seed, &format!("k5a_feed_{}", seed.stamp), None);
        register(app, &query).await;
        let redis_url = trovato_test_utils::env::redis_url();
        let session_layer = trovato_kernel::session::create_session_layer(
            &redis_url,
            tower_sessions::cookie::SameSite::Strict,
            trovato_kernel::session::CookieSecure::Always,
        )
        .await
        .expect("session layer");
        let router = build_feed_router(std::slice::from_ref(&query))
            .with_state(app.state.clone())
            .layer(session_layer);
        for path in [
            format!("/rss/{}.xml", query.query_id),
            format!("/atom/{}.xml", query.query_id),
        ] {
            let response = router
                .clone()
                .oneshot(Request::get(&path).body(Body::empty()).unwrap())
                .await
                .expect("serve the feed");
            let status = response.status();
            let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
                .await
                .unwrap();
            let body = String::from_utf8_lossy(&body).into_owned();
            if status == StatusCode::NOT_FOUND && path.contains("/atom/") {
                continue; // this build serves the one feed path only
            }
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            // A feed is the anonymous viewer's: published items only.
            only_content(&seed, &body, &path, false);
        }
    });
}

#[test]
fn the_rest_listings_return_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let cookies = admin_cookies(app).await;

        for kind in KINDS {
            // The content type holds a published and an unpublished item, both
            // visible to the administrator; the other kinds' types list none.
            let expect = if kind == "content" { 2 } else { 0 };
            for uri in [
                format!("/api/v1/items?type={}&per_page=100", seed.type_of(kind)),
                format!("/api/v1/items/{}", seed.type_of(kind)),
            ] {
                let (status, body) = get_as(app, &cookies, &uri).await;
                assert_eq!(status, StatusCode::OK, "{uri}: {body}");
                let page: Value = serde_json::from_str(&body).unwrap();
                let rows = page["data"].as_array().expect("a page of rows");
                assert_eq!(rows.len(), expect, "{uri}: {body}");
                assert_eq!(page["total"], expect, "{uri}: total of {body}");
            }
        }
        let (_, all) = get_as(app, &cookies, "/api/v1/items?per_page=100&status=1").await;
        for kind in seed.non_content() {
            assert!(!all.contains(&seed.published(kind)), "{kind} listed: {all}");
        }
    });
}

#[test]
fn the_mcp_item_list_tool_returns_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let name = common::username("k5a_tool");
        forget_user(app, &name);
        app.create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let id = common::user_id_of(app, &name).await;
        let token = common::tool_token(app, id).await;
        for kind in KINDS {
            let (status, body) = common::call_tool(
                app,
                &token,
                "item_list",
                json!({ "content_type": seed.type_of(kind), "per_page": 100 }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let text = body.to_string();
            // The page's own count: the rows it lists, content only.
            let page = body.get("output").unwrap_or(&body);
            let rows = page["data"].as_array().expect("a page of rows").len();
            let expect = if kind == "content" { 2 } else { 0 };
            assert_eq!(rows, expect, "{kind}: {text}");
            assert_eq!(page["total"], expect, "{kind}: total of {text}");
            if kind == "content" {
                assert!(text.contains(&seed.published("content")), "{text}");
            } else {
                assert!(!text.contains(&seed.published(kind)), "{kind}: {text}");
                assert!(!text.contains(&seed.draft(kind)), "{kind}: {text}");
            }
        }
    });
}

#[test]
fn the_model_listings_return_content_only_and_their_counts_match() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let pool = &app.db;
        // The seed's items are the newest rows, so a page of a few hundred
        // holds them whatever else the database holds; only the seed's own
        // titles are kept.
        let titles = |items: &[Item]| {
            items
                .iter()
                .filter(|i| i.title.contains(&seed.stamp))
                .map(|i| i.title.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };

        // `trovato://recent-items`.
        let recent = app
            .state
            .items()
            .recent_published_for(&admin(), 500)
            .await
            .unwrap();
        only_content(&seed, &titles(&recent), "recent_published_for", false);

        // The front page.
        let promoted = Item::list_promoted(pool, 500, 0).await.unwrap();
        only_content(&seed, &titles(&promoted), "list_promoted", false);
        let published = Item::list_published(pool, 500, 0).await.unwrap();
        only_content(&seed, &titles(&published), "list_published", false);
        let all = Item::list_all(pool, 500, 0).await.unwrap();
        only_content(&seed, &titles(&all), "list_all", true);

        // The two plain counts are the listings' counts: content rows only.
        // Other tests write `item` at the same time, adding and removing rows,
        // so a count read either side of the model's can still miss it. A
        // SHARE lock held for the comparison lets reads through and holds
        // every write back until it ends, so all three reads see one state.
        for (what, sql) in [
            ("count_all", "SELECT COUNT(*) FROM item WHERE kind = 0"),
            (
                "count_published",
                "SELECT COUNT(*) FROM item WHERE kind = 0 AND status = 1 \
                 AND stage_id = '0193a5a0-0000-7000-8000-000000000001'",
            ),
        ] {
            let mut lock = pool.begin().await.unwrap();
            sqlx::query("LOCK TABLE item IN SHARE MODE")
                .execute(&mut *lock)
                .await
                .unwrap();
            let expected: i64 = sqlx::query_scalar(sql).fetch_one(&mut *lock).await.unwrap();
            let counted = if what == "count_all" {
                Item::count_all(pool).await.unwrap()
            } else {
                Item::count_published(pool).await.unwrap()
            };
            lock.rollback().await.unwrap();
            assert_eq!(counted, expected, "{what}: not the content count");
        }

        // A listing and its count agree, for every type.
        for kind in KINDS {
            let name = seed.type_of(kind);
            let (rows, total) = app
                .state
                .items()
                .list_filtered(Some(name), None, None, None, 100, 0)
                .await
                .unwrap();
            let expect = if kind == "content" { 2 } else { 0 };
            assert_eq!(rows.len(), expect, "list_filtered for {kind}");
            assert_eq!(total, expect as i64, "count_filtered for {kind}");
            let of_type = app.state.items().list_of_type(name, None).await.unwrap();
            assert_eq!(of_type.len(), expect, "list_of_type for {kind}");
            let (page, total) = Item::admin_page(
                pool,
                Some(name),
                None,
                None,
                None,
                false,
                None,
                "changed DESC",
                50,
                0,
            )
            .await
            .unwrap();
            assert_eq!(
                (page.len(), total),
                (expect, expect as i64),
                "admin_page for {kind}"
            );
        }

        // The admin content list.
        let cookies = admin_cookies(app).await;
        let (status, html) =
            get_as(app, &cookies, &format!("/admin/content?q={}", seed.stamp)).await;
        assert_eq!(status, StatusCode::OK);
        only_content(&seed, &html, "/admin/content", true);

        // The moderation listing behind /admin/content/moderated and the
        // dashboard's drafts panel: every type of the seed is moderated and
        // has a draft revision, so only the predicate keeps the other kinds
        // out. The dashboard counts what this returns.
        let moderated = Item::list_moderated(pool, None, 500).await.unwrap();
        let ours: Vec<&str> = moderated
            .iter()
            .filter(|m| m.title.contains(&seed.stamp))
            .map(|m| m.title.as_str())
            .collect();
        assert_eq!(
            ours,
            [seed.draft("content").as_str()],
            "list_moderated lists the content draft only"
        );
    });
}

// -- plugin `query-items` -----------------------------------------------------

/// A module that calls `query-items` with the JSON its host wrote at offset 0
/// (`run(len)`), the harness of `plugin_item_api_test.rs`; the answer is read
/// back from offset 8192.
const QUERY_ITEMS_PROBE: &str = r#"
(module
  (import "trovato:kernel/item-api" "query-items"
    (func $call (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 8)
  (func (export "run") (param i32) (result i32)
    (call $call (i32.const 0) (local.get 0) (i32.const 8192) (i32.const 16384))))
"#;

#[test]
fn the_plugin_query_items_function_returns_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let items = Arc::clone(app.state.items());
        // One engine and one compiled module for the five kinds.
        let engine = wasmtime::Engine::new(&wasmtime::Config::new()).unwrap();
        let mut linker: wasmtime::Linker<trovato_kernel::plugin::PluginState> =
            wasmtime::Linker::new(&engine);
        trovato_kernel::host::register_all(&mut linker).unwrap();
        let module = wasmtime::Module::new(&engine, QUERY_ITEMS_PROBE).unwrap();
        for kind in KINDS {
            let payload = json!({ "type": seed.type_of(kind), "limit": 100 }).to_string();
            let services =
                RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new());
            services.set_item_service(&items);
            let state = trovato_kernel::plugin::PluginState::with_db_policy(
                RequestState::new(admin(), services),
                "item_probe".to_string(),
                Arc::new(trovato_kernel::plugin::DbPolicy::default()),
                trovato_kernel::plugin::limits::ResourceLimits::default(),
            );
            let mut store = wasmtime::Store::new(&engine, state);
            let instance = linker.instantiate_async(&mut store, &module).await.unwrap();
            let memory = instance.get_memory(&mut store, "memory").unwrap();
            memory.write(&mut store, 0, payload.as_bytes()).unwrap();
            let run = instance
                .get_typed_func::<i32, i32>(&mut store, "run")
                .unwrap();
            let code = run
                .call_async(&mut store, payload.len() as i32)
                .await
                .unwrap();
            assert!(code >= 0, "query-items failed with {code}");
            let mut buf = vec![0u8; code as usize];
            memory.read(&store, 8192, &mut buf).unwrap();
            let body = String::from_utf8_lossy(&buf).into_owned();
            if kind == "content" {
                assert!(body.contains(&seed.published("content")), "{body}");
            } else {
                assert!(!body.contains(&seed.published(kind)), "{kind}: {body}");
                assert!(!body.contains(&seed.draft(kind)), "{kind}: {body}");
            }
        }
    });
}

// -- the database sets the kind -----------------------------------------------

async fn kind_of(pool: &PgPool, id: Uuid) -> i16 {
    sqlx::query_scalar("SELECT kind FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("read the kind")
}

/// A type of `kind` (default settings), removed when the test ends.
async fn make_type(app: &TestApp, prefix: &str, seed: &Seed, kind: &str) -> String {
    let name = format!("{prefix}_{}", &seed.stamp[seed.stamp.len() - 12..]);
    forget_types(app, vec![name.clone()]);
    ItemType::create(
        &app.db,
        CreateItemType {
            type_name: name.clone(),
            label: name.clone(),
            description: None,
            has_title: Some(true),
            title_label: None,
            plugin: "core".to_string(),
            settings: None,
            kind: kind.to_string(),
        },
    )
    .await
    .expect("create a type");
    name
}

#[test]
fn the_database_sets_the_kind_whatever_the_writer_sent() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let codes = [
            ("content", 0i16),
            ("comment", 1),
            ("tag", 2),
            ("form", 3),
            ("profile", 4),
            ("media", 5),
        ];
        for (kind, code) in codes {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields, kind) VALUES ($1, $2, 'raw', 1, $3, 1, 1, $4, '{}', 0)",
            )
            .bind(id)
            .bind(seed.type_of(kind))
            .bind(Uuid::nil())
            .bind(LIVE_STAGE_ID)
            .execute(&app.db)
            .await
            .expect("raw insert naming kind 0");
            assert_eq!(kind_of(&app.db, id).await, code, "{kind}");

            // An update of the kind alone is corrected too, and a code no
            // kind has is never stored.
            for sent in [0i16, 4, 9] {
                sqlx::query("UPDATE item SET kind = $2 WHERE id = $1")
                    .bind(id)
                    .bind(sent)
                    .execute(&app.db)
                    .await
                    .expect("a kind-only update");
                assert_eq!(kind_of(&app.db, id).await, code, "{kind} sent {sent}");
            }
        }
    });
}

#[test]
fn a_trovato_import_and_a_config_import_cannot_store_a_form_as_content() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let writer = {
            let name = common::username("k5a_imp");
            forget_user(app, &name);
            app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
                .await;
            common::user_id_of(app, &name).await
        };

        // `trovato import`. Its record names no kind (an unknown key is
        // refused), so the type decides.
        let imported = Uuid::now_v7();
        let line = json!({
            "type": "item", "id": imported, "item_type": seed.type_of("form"),
            "title": format!("IMPORTED form {}", seed.stamp), "author_id": writer,
            "created": 1_388_534_400, "changed": 1_388_534_400, "fields": {}
        });
        trovato_kernel::import::import(&app.state, format!("{line}\n").as_bytes(), false)
            .await
            .expect("import the item");
        assert_eq!(kind_of(&app.db, imported).await, 3);

        // Config import of items.
        let configured = Uuid::now_v7();
        let item: trovato_kernel::config_storage::ConfigItem = serde_json::from_value(json!({
            "id": configured, "type": seed.type_of("form"),
            "title": format!("CONFIGURED form {}", seed.stamp), "status": 1, "promote": true
        }))
        .unwrap();
        app.config_storage()
            .save(&trovato_kernel::config_storage::ConfigEntity::Item(item))
            .await
            .expect("config import");
        assert_eq!(kind_of(&app.db, configured).await, 3);

        // A form input naming a content item's id does not turn the content
        // item into the form's: the import is refused and the item is as it was.
        let content_id = insert_item(&app.db, seed.type_of("content"), "stays content", 1, 1).await;
        let hijack: trovato_kernel::config_storage::ConfigItem = serde_json::from_value(json!({
            "id": content_id, "type": seed.type_of("form"),
            "title": "hijacked", "status": 1, "promote": true,
            "fields": { "stolen": "yes" }
        }))
        .unwrap();
        let refused = app
            .config_storage()
            .save(&trovato_kernel::config_storage::ConfigEntity::Item(hijack))
            .await;
        assert!(refused.is_err(), "a form must not overwrite a content item");
        let (title, kind, fields): (String, i16, Value) =
            sqlx::query_as("SELECT title, kind, fields FROM item WHERE id = $1")
                .bind(content_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!((title.as_str(), kind), ("stays content", 0));
        assert!(fields.get("stolen").is_none(), "{fields}");

        // Neither import is in the default gather or the REST list.
        let query = gather_over_stamp(&seed, &format!("k5a_imp_{}", seed.stamp), None);
        register(app, &query).await;
        let text = run_gather(app, &query.query_id).await.to_string();
        assert!(
            !text.contains("IMPORTED form") && !text.contains("CONFIGURED form"),
            "{text}"
        );
        let cookies = admin_cookies(app).await;
        let (_, body) = get_as(
            app,
            &cookies,
            &format!("/api/v1/items?q={}&per_page=100", seed.stamp),
        )
        .await;
        assert!(
            !body.contains("IMPORTED form") && !body.contains("CONFIGURED form"),
            "{body}"
        );
    });
}

#[test]
fn an_items_type_cannot_change_to_a_type_of_another_kind() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let other = make_type(app, "k5a_content2", &seed, "content").await;
        let writer = {
            let name = common::username("k5a_mov");
            forget_user(app, &name);
            app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
                .await;
            common::user_id_of(app, &name).await
        };
        let id = Uuid::now_v7();
        let record = |item_type: &str, changed: i64| {
            json!({
                "type": "item", "id": id, "item_type": item_type,
                "title": format!("mover {}", seed.stamp), "author_id": writer,
                "created": 1_388_534_400, "changed": changed, "fields": {}
            })
        };
        let run = |line: Value| {
            let state = app.state.clone();
            async move {
                trovato_kernel::import::import(&state, format!("{line}\n").as_bytes(), false).await
            }
        };
        run(record(seed.type_of("content"), 1_388_534_400))
            .await
            .expect("create the item");

        // A change of type through the import's own call of `change_type_in`.
        let refused = run(record(seed.type_of("form"), 1_388_534_500)).await;
        assert!(
            refused.is_err(),
            "a content item must not become a form item"
        );
        let (item_type, kind): (String, i16) =
            sqlx::query_as("SELECT type, kind FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!((item_type.as_str(), kind), (seed.type_of("content"), 0));

        run(record(&other, 1_388_534_600))
            .await
            .expect("between two content types it succeeds");
        let (item_type, kind): (String, i16) =
            sqlx::query_as("SELECT type, kind FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!((item_type, kind), (other, 0));

        // The row itself refuses it too, whatever the writer.
        let raw = sqlx::query("UPDATE item SET type = $1 WHERE id = $2")
            .bind(seed.type_of("form"))
            .bind(id)
            .execute(&app.db)
            .await;
        assert!(raw.is_err());
    });
}

#[test]
fn a_types_kind_is_fixed_once_it_has_items() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let empty = make_type(app, "k5a_empty", &seed, "content").await;

        let refused = sqlx::query("UPDATE item_type SET kind = 'form' WHERE type = $1")
            .bind(seed.type_of("content"))
            .execute(&app.db)
            .await;
        assert!(refused.is_err(), "a type with items keeps its kind");

        // Through the model, the refusal names the type; an unrelated check
        // violation is not reported as one.
        let mut input = CreateItemType {
            type_name: seed.type_of("content").to_string(),
            label: "x".to_string(),
            description: None,
            has_title: Some(true),
            title_label: None,
            plugin: "core".to_string(),
            settings: None,
            kind: "form".to_string(),
        };
        let message = format!(
            "{:#}",
            ItemType::upsert(&app.db, input.clone()).await.unwrap_err()
        );
        assert!(
            message.contains(seed.type_of("content")) && message.contains("kind"),
            "{message}"
        );
        // A definition replaced through the registry never changes the kind.
        app.state
            .content_types()
            .replace(
                seed.type_of("form"),
                "Renamed",
                None,
                json!({ "fields": [] }),
            )
            .await
            .expect("replace a form type's definition");
        let row = ItemType::find_by_type(&app.db, seed.type_of("form"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.kind, "form");

        input.type_name = empty.clone();
        ItemType::upsert(&app.db, input)
            .await
            .expect("a type with no items may change kind");
        sqlx::query("UPDATE item_type SET kind = 'content' WHERE type = $1")
            .bind(&empty)
            .execute(&app.db)
            .await
            .expect("and back");
    });
}

#[test]
fn a_types_kind_survives_config_and_a_plugin_cannot_redeclare_a_non_content_type() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let form = seed.type_of("form");

        // Config round trip, and an absent key read as content.
        let stored = app
            .config_storage()
            .load("item_type", form)
            .await
            .unwrap()
            .expect("the type is stored")
            .into_item_type()
            .expect("an item type");
        assert_eq!(stored.kind, "form");
        let yaml_free: ItemType = serde_json::from_value(json!({
            "type": "k5a_absent", "label": "x", "description": null, "has_title": true,
            "title_label": null, "plugin": "core", "settings": {}
        }))
        .unwrap();
        assert_eq!(yaml_free.kind, "content");
        let copy = format!("{form}_copy");
        forget_types(app, vec![copy.clone()]);
        let mut imported = stored.clone();
        imported.type_name = copy.clone();
        app.config_storage()
            .save(&trovato_kernel::config_storage::ConfigEntity::ItemType(
                imported,
            ))
            .await
            .expect("config import of a form type");
        let row = ItemType::find_by_type(&app.db, &copy)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.kind, "form");

        // A plugin's declaration of a name a form type holds is refused, and
        // the type stays a form.
        let declared = CreateItemType {
            type_name: form.to_string(),
            label: "Plugin's".to_string(),
            description: None,
            has_title: Some(true),
            title_label: None,
            plugin: "a_plugin".to_string(),
            settings: Some(json!({ "fields": [] })),
            kind: "content".to_string(),
        };
        assert!(
            ItemType::upsert_plugin_declared(&app.db, declared, "item_type.settings")
                .await
                .is_err(),
            "a plugin must not redeclare a form type"
        );
        let row = ItemType::find_by_type(&app.db, form)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.kind, "form");
        assert_eq!(app.state.content_types().kind_of(form), "form");
    });
}

#[test]
fn the_registry_forgets_the_kind_of_a_deleted_type() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let name = make_type(app, "k5a_gone", &seed, "form").await;
        let registry = app.state.content_types();
        registry.reload_from_db().await.unwrap();
        assert_eq!(registry.kind_of(&name), "form");
        // Evicted from the definitions cache first, then deleted behind this
        // server's back.
        registry.invalidate(&name);
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&name)
            .execute(&app.db)
            .await
            .unwrap();
        registry.reload_from_db().await.unwrap();
        assert_eq!(registry.kind_of(&name), "content");
    });
}

#[test]
fn the_search_vector_is_empty_for_form_tag_and_profile_items() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        for kind in KINDS {
            let name = seed.type_of(kind);
            let title = seed.published(kind);
            let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE type = $1 AND title = $2")
                .bind(name)
                .bind(&title)
                .fetch_one(&app.db)
                .await
                .unwrap();
            let len: i32 =
                sqlx::query_scalar("SELECT length(item_search_vector($1, $2, $3, '{}'::jsonb))")
                    .bind(id)
                    .bind(name)
                    .bind(&title)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            match kind {
                "content" | "comment" => assert!(len > 0, "{kind} must be searchable"),
                _ => assert_eq!(len, 0, "{kind} must have an empty vector"),
            }
        }
    });
}

#[test]
fn a_kind_registered_as_one_row_works_with_no_code_change() {
    run_test(async {
        KIND_REGISTRY.hold().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        // A kind no code names, code 900 so it cannot meet a real one.
        let kind = format!("k5a_reg_{}", &seed.stamp[seed.stamp.len() - 8..]);
        sqlx::query("INSERT INTO item_kind (code, name, searchable) VALUES (900, $1, FALSE)")
            .bind(&kind)
            .execute(&app.db)
            .await
            .expect("register a kind as one row");
        let pool = app.db.clone();
        let kind_for_cleanup = kind.clone();
        let type_name = format!("k5a_regt_{}", &seed.stamp[seed.stamp.len() - 12..]);
        // Deferred cleanups run in reverse order: the type goes first, then
        // the kind it names.
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item_kind WHERE name = $1")
                .bind(&kind_for_cleanup)
                .execute(&pool)
                .await;
        });
        forget_types(app, vec![type_name.clone()]);
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: type_name.clone(),
                label: type_name.clone(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: None,
                kind: kind.clone(),
            },
        )
        .await
        .expect("a type of the new kind");
        let title = format!("REG {}", seed.stamp);
        let id = insert_item(&app.db, &type_name, &title, 1, 1).await;
        let code: i16 = sqlx::query_scalar("SELECT kind FROM item WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(code, 900, "the item takes the code of its type's kind");
        let len: i32 =
            sqlx::query_scalar("SELECT length(item_search_vector($1, $2, $3, '{}'::jsonb))")
                .bind(id)
                .bind(&type_name)
                .bind(&title)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(len, 0, "the kind is not searchable");
        // A type naming a kind that is not registered is refused.
        let err = ItemType::create(
            &app.db,
            CreateItemType {
                type_name: format!("{type_name}_x"),
                label: "x".to_string(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: None,
                kind: "k5a_unregistered".to_string(),
            },
        )
        .await;
        assert!(err.is_err(), "an unregistered kind must be refused");
    });
}

/// Search decides a row's kind before anything else (BG11 part 6): with no
/// group rules, a viewer whose only grant is `access content` runs search's
/// fixed statement, which must leave out a published, searchable item of
/// another kind (a comment) from the page, the total and the types offered,
/// as the item check does.
#[test]
fn search_shows_an_anonymous_visitor_content_alone() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let title_id = |kind: &'static str| {
            let name = seed.type_of(kind).to_string();
            let title = seed.published(kind);
            async move {
                sqlx::query_scalar::<_, Uuid>("SELECT id FROM item WHERE type = $1 AND title = $2")
                    .bind(name)
                    .bind(title)
                    .fetch_one(&app.db)
                    .await
                    .unwrap()
            }
        };
        let content = title_id("content").await;
        let comment = title_id("comment").await;
        // Index both now rather than through the queue the cron drains.
        sqlx::query(
            "UPDATE item SET search_vector = item_search_vector(id, type, title, fields) \
             WHERE id = ANY($1)",
        )
        .bind(vec![content, comment])
        .execute(&app.db)
        .await
        .unwrap();

        let visitor = trovato_kernel::search::SearchVisibility::public([LIVE_STAGE_ID]);
        let found = app
            .state
            .search()
            .search_unrecorded(&seed.stamp, &visitor, 50, 0)
            .await
            .expect("search");
        let ids: Vec<Uuid> = found.results.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![content], "the comment item is not shown: {ids:?}");
        assert_eq!(found.total, 1, "the total counts content alone");
        let types = app
            .state
            .search()
            .filterable_types(&seed.stamp, &visitor)
            .await
            .expect("types");
        assert_eq!(
            types,
            vec![seed.type_of("content").to_string()],
            "the comment type is not offered"
        );
    });
}
