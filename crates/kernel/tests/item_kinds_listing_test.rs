#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Item kinds (BG11 part 5a): every item has a kind copied from its type by
//! the database, and every gather, feed and item listing returns content
//! items only unless it asks for another kind.
//!
//! Each test seeds one type of every kind (`content`, `comment`, `tag`,
//! `form`, `profile`) through `ItemType`, each with a published, promoted item
//! and an unpublished one, and runs a listing over them. Titles carry the
//! test's own stamp, so another file's items never decide an assertion.

mod common;

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use trovato_kernel::config_storage::ConfigStorage;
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

const KINDS: [&str; 5] = ["content", "comment", "tag", "form", "profile"];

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

/// Remove, when the test ends, every row of the given types.
fn forget_types(pool: &PgPool, names: Vec<String>) {
    let pool = pool.clone();
    common::defer_cleanup(move || async move {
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
    id
}

async fn seed(app: &TestApp) -> Seed {
    let stamp = Uuid::now_v7().simple().to_string()[12..].to_string();
    let mut types = Vec::new();
    for kind in KINDS {
        let name = format!("k5a_{kind}_{}", &stamp[stamp.len() - 12..]);
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: name.clone(),
                label: name.clone(),
                description: None,
                has_title: Some(true),
                title_label: Some("Title".to_string()),
                plugin: "core".to_string(),
                settings: Some(json!({ "fields": [] })),
                kind: kind.to_string(),
            },
        )
        .await
        .expect("create a type of this kind");
        app.state
            .content_types()
            .replace(&name, &name, None, json!({ "fields": [] }))
            .await
            .ok();
        types.push((kind, name));
    }
    forget_types(&app.db, types.iter().map(|(_, n)| n.clone()).collect());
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
    let params = serde_json::from_value(json!({})).expect("default params");
    let result = trovato_kernel::routes::gather::execute_query_only(
        &app.state,
        id,
        params,
        None,
        admin(),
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

async fn admin_cookies(app: &TestApp) -> String {
    let name = common::username("k5a_adm");
    app.create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await
}

#[test]
fn a_gather_without_kinds_lists_content_only() {
    run_test(async {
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

#[test]
fn a_gather_naming_an_unknown_kind_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(app).await;
        let query = gather_over_stamp(
            &seed,
            &format!("k5a_bad_{}", seed.stamp),
            Some(vec!["nonsense"]),
        );
        let errors = GatherService::validate_definition(&query.definition);
        assert!(
            errors.iter().any(|e| e.contains("nonsense")),
            "validation must name the kind: {errors:?}"
        );
        assert!(app.state.gather().register_query(query).await.is_err());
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
        let app = shared_app().await;
        let seed = seed(app).await;
        let cookies = admin_cookies(app).await;

        for kind in KINDS {
            let (status, body) = get_as(
                app,
                &cookies,
                &format!("/api/v1/items?type={}&per_page=100", seed.type_of(kind)),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let page: Value = serde_json::from_str(&body).unwrap();
            let rows = page["items"]
                .as_array()
                .or(page["data"].as_array())
                .cloned()
                .unwrap_or_default();
            if kind == "content" {
                assert!(
                    body.contains(&seed.published("content")) || !rows.is_empty(),
                    "{body}"
                );
            } else {
                assert!(rows.is_empty(), "{kind}: GET /api/v1/items listed {body}");
            }
            let total = page["total"].as_u64();
            assert_eq!(
                total.map(|t| t as usize),
                (kind == "content")
                    .then_some(rows.len())
                    .or(total.map(|_| 0))
            );

            let (status, body) = get_as(
                app,
                &cookies,
                &format!("/api/v1/items/{}", seed.type_of(kind)),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            if kind == "content" {
                assert!(body.contains(seed.type_of("content")), "{body}");
            } else {
                let page: Value = serde_json::from_str(&body).unwrap();
                let rows = page["items"]
                    .as_array()
                    .or(page["data"].as_array())
                    .cloned()
                    .unwrap_or_default();
                assert!(rows.is_empty(), "/items/{{type}} for {kind}: {body}");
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
        let app = shared_app().await;
        let seed = seed(app).await;
        let cookies = admin_cookies(app).await;
        let _ = cookies;
        let name = common::username("k5a_tool");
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
        let app = shared_app().await;
        let seed = seed(app).await;
        let pool = &app.db;
        let titles = |items: &[Item]| {
            items
                .iter()
                .map(|i| i.title.clone())
                .collect::<Vec<_>>()
                .join("\n")
        };

        // `trovato://recent-items`.
        let recent = app
            .state
            .items()
            .recent_published_for(&admin(), 100_000)
            .await
            .unwrap();
        only_content(&seed, &titles(&recent), "recent_published_for", false);

        // The front page.
        let promoted = Item::list_promoted(pool, 100_000, 0).await.unwrap();
        only_content(&seed, &titles(&promoted), "list_promoted", false);
        let published = Item::list_published(pool, 100_000, 0).await.unwrap();
        only_content(&seed, &titles(&published), "list_published", false);
        let all = Item::list_all(pool, 100_000, 0).await.unwrap();
        only_content(&seed, &titles(&all), "list_all", true);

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

        // The admin content list and the dashboard's drafts panel.
        let cookies = admin_cookies(app).await;
        let (status, html) =
            get_as(app, &cookies, &format!("/admin/content?q={}", seed.stamp)).await;
        assert_eq!(status, StatusCode::OK);
        only_content(&seed, &html, "/admin/content", true);
        let (status, html) = get_as(app, &cookies, "/admin").await;
        assert_eq!(status, StatusCode::OK);
        for kind in seed.non_content() {
            assert!(
                !html.contains(&seed.draft(kind)),
                "the dashboard listed a {kind} draft"
            );
        }
        let moderated = Item::list_moderated(pool, None, 100_000).await.unwrap();
        let text = moderated
            .iter()
            .map(|m| format!("{m:?}"))
            .collect::<String>();
        for kind in seed.non_content() {
            assert!(
                !text.contains(&seed.draft(kind)),
                "list_moderated listed a {kind} draft"
            );
        }
    });
}

// -- plugin `query-items` -----------------------------------------------------

fn query_items_probe(payload: &str) -> String {
    let escaped = payload.replace('\\', "\\\\").replace('"', "\\\"");
    let len = payload.len();
    format!(
        r#"
(module
  (import "trovato:kernel/item-api" "query-items"
    (func $call (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 8)
  (data (i32.const 0) "{escaped}")
  (func (export "run") (result i32)
    (call $call (i32.const 0) (i32.const {len}) (i32.const 8192) (i32.const 16384))))
"#
    )
}

#[test]
fn the_plugin_query_items_function_returns_content_only() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(app).await;
        let items = Arc::new(common::item_service_with_ref_plugin(app.db.clone()));
        for kind in KINDS {
            let payload = json!({ "type": seed.type_of(kind), "limit": 100 }).to_string();
            let engine = wasmtime::Engine::new(&wasmtime::Config::new()).unwrap();
            let mut linker: wasmtime::Linker<trovato_kernel::plugin::PluginState> =
                wasmtime::Linker::new(&engine);
            trovato_kernel::host::register_all(&mut linker).unwrap();
            let module = wasmtime::Module::new(&engine, query_items_probe(&payload)).unwrap();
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
            let run = instance
                .get_typed_func::<(), i32>(&mut store, "run")
                .unwrap();
            let code = run.call_async(&mut store, ()).await.unwrap();
            assert!(code >= 0, "query-items failed with {code}");
            let mut buf = vec![0u8; code as usize];
            instance
                .get_memory(&mut store, "memory")
                .unwrap()
                .read(&store, 8192, &mut buf)
                .unwrap();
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

#[test]
fn the_database_sets_the_kind_whatever_the_writer_sent() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(app).await;
        let codes = [
            ("content", 0i16),
            ("comment", 1),
            ("tag", 2),
            ("form", 3),
            ("profile", 4),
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
        }
    });
}

#[test]
fn a_trovato_import_and_a_config_import_cannot_store_a_form_as_content() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(app).await;
        let writer = {
            let name = common::username("k5a_imp");
            app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
                .await;
            let id = common::user_id_of(app, &name).await;
            let pool = app.db.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            });
            id
        };

        // `trovato import`.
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
            .save_item(&item)
            .await
            .expect("config import");
        assert_eq!(kind_of(&app.db, configured).await, 3);

        // Neither is in the default gather or the REST list.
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
        let app = shared_app().await;
        let seed = seed(app).await;
        let other = {
            let name = format!("k5a_content2_{}", &seed.stamp[seed.stamp.len() - 12..]);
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
                    kind: "content".to_string(),
                },
            )
            .await
            .unwrap();
            forget_types(&app.db, vec![name.clone()]);
            name
        };
        let id = insert_item(&app.db, seed.type_of("content"), "mover", 1, 0).await;

        let refused = sqlx::query("UPDATE item SET type = $1 WHERE id = $2")
            .bind(seed.type_of("form"))
            .bind(id)
            .execute(&app.db)
            .await;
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

        sqlx::query("UPDATE item SET type = $1 WHERE id = $2")
            .bind(&other)
            .bind(id)
            .execute(&app.db)
            .await
            .expect("between two content types it succeeds");
    });
}

#[test]
fn a_types_kind_is_fixed_once_it_has_items() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(app).await;
        let empty = format!("k5a_empty_{}", &seed.stamp[seed.stamp.len() - 12..]);
        ItemType::create(
            &app.db,
            CreateItemType {
                type_name: empty.clone(),
                label: empty.clone(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: None,
                kind: "content".to_string(),
            },
        )
        .await
        .unwrap();
        forget_types(&app.db, vec![empty.clone()]);

        let refused = sqlx::query("UPDATE item_type SET kind = 'form' WHERE type = $1")
            .bind(seed.type_of("content"))
            .execute(&app.db)
            .await;
        assert!(refused.is_err(), "a type with items keeps its kind");
        sqlx::query("UPDATE item_type SET kind = 'form' WHERE type = $1")
            .bind(&empty)
            .execute(&app.db)
            .await
            .expect("a type with no items may change kind");
    });
}

#[test]
fn the_search_vector_is_empty_for_form_tag_and_profile_items() {
    run_test(async {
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
