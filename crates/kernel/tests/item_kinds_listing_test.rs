// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Item kinds (BG11 part 5a): every item has a kind copied from its type by
//! the database, and every gather, feed and item listing returns content
//! items only unless it asks for another kind.
//!
//! Each test seeds one type of every kind but `profile`, which has the one type
//! the kernel installs (BG11 part 14) and two accounts of the test's own whose
//! profiles they are (`content`, `comment`, `tag`,
//! `form`, `profile`, `media` since BG15 part 2a, `tile` since BG15 part 13
//! and `translation` since BG167) through `ItemType`,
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
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItemType, Item, ItemType};
use trovato_kernel::routes::feed::build_feed_router;
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use uuid::Uuid;

const KINDS: [&str; 8] = [
    "content",
    "comment",
    "tag",
    "form",
    "profile",
    "media",
    "tile",
    "translation",
];

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// One type of each kind (of `profile` the installed one), and two items of
/// each type.
struct Seed {
    stamp: String,
    /// `(kind, type name)`.
    types: Vec<(&'static str, String)>,
    /// `(kind, the published item, the draft)`.
    ids: Vec<(&'static str, Uuid, Uuid)>,
}

impl Seed {
    fn type_of(&self, kind: &str) -> &str {
        &self.types.iter().find(|(k, _)| *k == kind).unwrap().1
    }
    /// The published item of `kind` and the draft.
    fn ids_of(&self, kind: &str) -> (Uuid, Uuid) {
        let found = self.ids.iter().find(|(k, _, _)| *k == kind).unwrap();
        (found.1, found.2)
    }
    fn published(&self, kind: &str) -> String {
        format!("PUB {kind} {}", self.stamp)
    }
    fn draft(&self, kind: &str) -> String {
        format!("DRAFT {kind} {}", self.stamp)
    }
    /// Where one more item of `kind` is, and in which language: a comment is on
    /// an item, a translation of one that has none in the language yet.
    fn another_on(&self, kind: &str) -> (Option<Uuid>, &'static str) {
        match kind {
            "comment" => (Some(self.ids_of("content").1), "en"),
            "translation" => (Some(self.ids_of("tag").0), "he"),
            _ => (None, "en"),
        }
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

/// An account of `tenant` with no profile, removed when the test ends, its
/// profile with it.
async fn account_without_a_profile(app: &TestApp, tenant: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
         VALUES ($1, 'k5a_p_' || $1, '', $1 || '@example.invalid', 1, $2)",
    )
    .bind(id)
    .bind(tenant)
    .execute(&app.db)
    .await
    .expect("insert an account");
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

async fn insert_item(
    pool: &PgPool,
    item_type: &str,
    title: &str,
    status: i16,
    promote: i16,
) -> Uuid {
    let home = (DEFAULT_TENANT_ID, Uuid::nil());
    insert_item_of(pool, home, item_type, title, status, promote).await
}

/// [`insert_item`] on a site, by an author: `(site, author)`.
async fn insert_item_of(
    pool: &PgPool,
    home: (Uuid, Uuid),
    item_type: &str,
    title: &str,
    status: i16,
    promote: i16,
) -> Uuid {
    insert_item_on(pool, home, None, item_type, title, status, promote).await
}

/// [`insert_item_of`] on another item, in a language: `(host, language)`.
async fn insert_item_on(
    pool: &PgPool,
    (tenant, author): (Uuid, Uuid),
    on: Option<(Uuid, &str)>,
    item_type: &str,
    title: &str,
    status: i16,
    promote: i16,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
         fields, promote, sticky, tenant_id, host_id, language) \
         VALUES ($1, $2, $3, $4, $5, $6, $6, $7, '{}'::jsonb, $8, 1, $9, $10, $11)",
    )
    .bind(id)
    .bind(item_type)
    .bind(title)
    .bind(status)
    .bind(author)
    .bind(chrono::Utc::now().timestamp())
    .bind(LIVE_STAGE_ID)
    .bind(promote)
    .bind(tenant)
    .bind(on.map(|(host, _)| host))
    .bind(on.map_or("en", |(_, language)| language))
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
/// type also names its source and the source field it needs (BG15 part 2a),
/// and a tile type its renderer (BG15 part 13).
fn settings_of(kind: &str) -> Value {
    if kind == "media" {
        return json!({
            "fields": [{ "field_name": "file", "field_type": "File", "label": "File" }],
            "media": { "source": "file", "source_field": "file" },
            "moderation": true
        });
    }
    // A tile type names its renderer (BG15 part 13).
    if kind == "tile" {
        return json!({ "fields": [], "tile": { "renderer": "text" }, "moderation": true });
    }
    json!({ "fields": [], "moderation": true })
}

async fn seed(app: &TestApp) -> Seed {
    seed_of(app, (DEFAULT_TENANT_ID, Uuid::nil())).await
}

/// [`seed`] with its items on a site, by an author: `(site, author)`.
async fn seed_of(app: &TestApp, home: (Uuid, Uuid)) -> Seed {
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
        if kind == "profile" {
            // A second type of the kind is refused.
            types.push((kind, "profile".to_string()));
            continue;
        }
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
        common::ship_type(&app.db, &name).await;
        app.state
            .content_types()
            .replace(&name, &name, None, settings)
            .await
            .ok();
        types.push((kind, name));
    }
    let mut seed = Seed {
        stamp,
        types,
        ids: Vec::new(),
    };
    for kind in KINDS {
        let (name, pool) = (seed.type_of(kind), &app.db);
        // A comment is on an item, here the draft; a translation is of one,
        // here the tag of its own status.
        let (on_live, on_draft) = match kind {
            "comment" => {
                let (_, draft) = seed.ids_of("content");
                (Some((draft, "en")), Some((draft, "en")))
            }
            "translation" => {
                let (live, draft) = seed.ids_of("tag");
                (Some((live, "it")), Some((draft, "it")))
            }
            _ => (None, None),
        };
        // An account has one profile: the published one is the author's own when
        // the seed has one, in place of the one it was made with.
        let (mut by_live, mut by_draft) = (home, home);
        if kind == "profile" {
            if home.1.is_nil() {
                by_live.1 = account_without_a_profile(app, home.0).await;
            } else {
                sqlx::query("DELETE FROM item WHERE author_id = $1 AND kind = 4")
                    .bind(home.1)
                    .execute(pool)
                    .await
                    .expect("make room for the seeded profile");
            }
            by_draft.1 = account_without_a_profile(app, home.0).await;
        }
        let (title, draft) = (seed.published(kind), seed.draft(kind));
        let live = insert_item_on(pool, by_live, on_live, name, &title, 1, 1).await;
        let draft = insert_item_on(pool, by_draft, on_draft, name, &draft, 0, 0).await;
        seed.ids.push((kind, live, draft));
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
        let _ = sqlx::query("DELETE FROM site_gather_query WHERE query_id = $1")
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
        // On connections of its own: the writes held back may have every one of the
        // shared pool, and the count would wait for them and they for the lock.
        let own = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with(pool.connect_options().as_ref().clone())
            .await
            .unwrap();
        for (what, sql) in [
            ("count_all", "SELECT COUNT(*) FROM item WHERE kind = 0"),
            (
                "count_published",
                "SELECT COUNT(*) FROM item WHERE kind = 0 AND status = 1 \
                 AND stage_id = '0193a5a0-0000-7000-8000-000000000001'",
            ),
        ] {
            let mut lock = own.begin().await.unwrap();
            sqlx::query("LOCK TABLE item IN SHARE MODE")
                .execute(&mut *lock)
                .await
                .unwrap();
            let expected: i64 = sqlx::query_scalar(sql).fetch_one(&mut *lock).await.unwrap();
            let counted = if what == "count_all" {
                Item::count_all(&own).await.unwrap()
            } else {
                Item::count_published(&own).await.unwrap()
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
        // One engine and one compiled module for the kinds.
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
            ("translation", 8),
        ];
        for (kind, code) in codes {
            let id = Uuid::now_v7();
            let (host, language) = seed.another_on(kind);
            let author = match kind {
                "profile" => account_without_a_profile(app, DEFAULT_TENANT_ID).await,
                _ => Uuid::nil(),
            };
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields, kind, host_id, language) \
                 VALUES ($1, $2, 'raw', 1, $3, 1, 1, $4, '{}', 0, $5, $6)",
            )
            .bind(id)
            .bind(seed.type_of(kind))
            .bind(author)
            .bind(LIVE_STAGE_ID)
            .bind(host)
            .bind(language)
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
fn the_search_vector_is_empty_for_form_tag_profile_and_comment_items() {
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
                "content" => assert!(len > 0, "{kind} must be searchable"),
                // Every comment type is stored with `has_page` off, whatever its
                // writer says (this one says nothing).
                "comment" => assert_eq!(len, 0, "no comment type has pages to find"),
                // For the media library's words filter. Search still returns none:
                // media_library_test asks it.
                "media" => assert!(len > 0, "a media item has its words"),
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

// =============================================================================
// Every other listing is content only (BG11 part 5b)
// =============================================================================

/// A site nothing else uses, removed with everything on it when the test ends,
/// so a listing's count over it is exact whatever the shared database holds.
async fn own_site(app: &TestApp) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(format!("k5b-{}", id.simple()))
        .execute(&app.db)
        .await
        .expect("create a site");
    let (db, state) = (app.db.clone(), app.state.clone());
    common::defer_cleanup(move || async move {
        for sql in [
            "UPDATE item SET current_revision_id = NULL WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&db).await;
        }
        // The one cached list a request on the site leaves.
        let key = trovato_kernel::cache::CacheLayer::tenant_stage_key(
            &format!("sitemap:items:{SITEMAP_SIZE}:"),
            Some(id),
            Some(LIVE_STAGE_ID),
        );
        state.cache().invalidate(&key).await;
    });
    id
}

/// The chunk size the sitemap test asks for: more than the site holds.
const SITEMAP_SIZE: usize = 100;

/// `fut` inside site `tenant`'s request scope, boxed to keep the test's stack
/// small.
async fn on<F: std::future::Future>(tenant: Uuid, fut: F) -> F::Output {
    trovato_kernel::tenant_scope::scope(
        trovato_kernel::tenant_scope::Scope {
            tenant,
            network_host: false,
        },
        Box::pin(fut),
    )
    .await
}

/// The permissions of an author who also browses media, so an item of kind
/// media left out of a listing was left out by its kind, not by access.
const AUTHOR: [&str; 6] = [
    "access content",
    "edit own content",
    "view any content",
    "edit any content",
    "access media overview",
    "use stages",
];

/// The id of an [`author`] whose account is on `site`, whose items only an
/// account of the site may own. Made after the site, so removed before it.
async fn author_on(app: &TestApp, site: Uuid) -> Uuid {
    let (id, _) = author(app).await;
    app.put_account_on_tenant(id, site).await;
    id
}

/// An account of the test's own, holding [`AUTHOR`]. Made before the items it
/// writes, so their cleanup runs first.
async fn author(app: &TestApp) -> (Uuid, String) {
    let (id, cookies) = common::user_holding(app, "k5b_author", &AUTHOR).await;
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM user_roles WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&db).await;
        }
    });
    (id, cookies)
}

fn author_context(id: Uuid) -> UserContext {
    UserContext::authenticated(id, AUTHOR.map(String::from).to_vec())
}

/// Have the published content item use the published media item, so the media
/// rule opens the media item to whoever may view the content item: what makes
/// a listing for an anonymous visitor a test of the kind and not of access.
async fn use_the_media_item(app: &TestApp, seed: &Seed) {
    sqlx::query(
        "INSERT INTO item_reference \
         (target_id, source_id, field, stage_id, source_live_published, tenant_id) \
         SELECT $1, id, 'k5b', stage_id, TRUE, tenant_id FROM item WHERE id = $2",
    )
    .bind(seed.ids_of("media").0)
    .bind(seed.ids_of("content").0)
    .execute(&app.db)
    .await
    .expect("reference the media item");
}

/// The sitemap lists content alone, whatever the visitor could open.
#[test]
fn the_sitemap_lists_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let site = own_site(app).await;
        let seed = seed_of(app, (site, Uuid::nil())).await;
        use_the_media_item(app, &seed).await;
        let response = on(
            site,
            trovato_kernel::routes::sitemap::chunk_xml(&app.state, 1, SITEMAP_SIZE),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&body).into_owned();
        assert!(
            body.contains(&seed.ids_of("content").0.to_string()),
            "{body}"
        );
        for kind in seed.non_content() {
            let (live, draft) = seed.ids_of(kind);
            for id in [live, draft] {
                assert!(!body.contains(&id.to_string()), "{kind} is listed: {body}");
            }
        }
        assert!(body.contains("<loc>"), "{body}");
    });
}

/// The static search index, a file any visitor downloads, holds content alone:
/// a media item the visitor may view through the content using it is not in it.
#[test]
fn the_static_search_index_holds_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        use_the_media_item(app, &seed).await;
        let ids: Vec<Uuid> = seed
            .ids
            .iter()
            .flat_map(|(_, live, draft)| [*live, *draft])
            .collect();
        let documents =
            trovato_kernel::cron::indexable_documents_for(&app.db, app.state.items(), Some(&ids))
                .await
                .expect("read the documents");
        let found: Vec<Uuid> = documents.iter().map(|d| d.id).collect();
        assert_eq!(found, [seed.ids_of("content").0], "content alone");
    });
}

/// A write to an item queues it for the static index when it is content, and
/// so does a change to its type's search settings: read inside the writing
/// transaction, which no drain sees into.
#[test]
fn the_static_index_queue_takes_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        for kind in KINDS {
            let (live, _) = seed.ids_of(kind);
            let expect = i64::from(kind == "content");
            let mut tx = app.db.begin().await.unwrap();
            let queued = async |tx: &mut sqlx::PgConnection| -> i64 {
                sqlx::query_scalar("SELECT COUNT(*) FROM search_index_queue WHERE item_id = $1")
                    .bind(live)
                    .fetch_one(tx)
                    .await
                    .unwrap()
            };
            let clear = async |tx: &mut sqlx::PgConnection| {
                sqlx::query("DELETE FROM search_index_queue WHERE item_id = $1")
                    .bind(live)
                    .execute(tx)
                    .await
                    .unwrap();
            };
            clear(&mut tx).await;
            sqlx::query("UPDATE item SET title = title || ' edited' WHERE id = $1")
                .bind(live)
                .execute(&mut *tx)
                .await
                .unwrap();
            assert_eq!(queued(&mut tx).await, expect, "{kind}: an update");
            clear(&mut tx).await;
            trovato_kernel::search::index_queue::enqueue_type(
                &mut *tx,
                None,
                seed.type_of(kind),
                "k5b",
            )
            .await
            .expect("queue the type");
            assert_eq!(queued(&mut tx).await, expect, "{kind}: its type");
            clear(&mut tx).await;
            // A new row, then the row's delete.
            let new = Uuid::now_v7();
            let (host, language) = seed.another_on(kind);
            sqlx::query(
                "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                 stage_id, fields, host_id, language) \
                 VALUES ($1, $2, 'k5b new', 1, $3, 1, 1, $4, '{}'::jsonb, $5, $6)",
            )
            .bind(new)
            .bind(seed.type_of(kind))
            .bind(Uuid::nil())
            .bind(LIVE_STAGE_ID)
            .bind(host)
            .bind(language)
            .execute(&mut *tx)
            .await
            .unwrap();
            for (what, sql) in [
                ("an insert", ""),
                ("a delete", "DELETE FROM item WHERE id = $1"),
            ] {
                if !sql.is_empty() {
                    sqlx::query("DELETE FROM search_index_queue WHERE item_id = $1")
                        .bind(new)
                        .execute(&mut *tx)
                        .await
                        .unwrap();
                    sqlx::query(sql).bind(new).execute(&mut *tx).await.unwrap();
                }
                let n: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM search_index_queue WHERE item_id = $1",
                )
                .bind(new)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                assert_eq!(n, expect, "{kind}: {what}");
            }
            tx.rollback().await.unwrap();
        }
    });
}

/// Search finds content alone for an anonymous visitor, an author and an
/// administrator, in the results, the total and the types offered.
#[test]
fn search_finds_content_only_whoever_asks() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let site = own_site(app).await;
        let writer = author_on(app, site).await;
        let seed = seed_of(app, (site, writer)).await;
        let ids: Vec<Uuid> = seed
            .ids
            .iter()
            .flat_map(|(_, live, draft)| [*live, *draft])
            .collect();
        // Every kind has a vector here, so only the statement leaves one out.
        sqlx::query(
            "UPDATE item SET search_vector = to_tsvector('english', title) WHERE id = ANY($1)",
        )
        .bind(&ids)
        .execute(&app.db)
        .await
        .unwrap();
        let (live, draft) = seed.ids_of("content");
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["access content".to_string()];
        let administrator = UserContext::administrator(writer, vec!["administer site".to_string()]);
        for (who, viewer, expect) in [
            ("an anonymous visitor", anonymous, vec![live]),
            ("an author", author_context(writer), vec![live, draft]),
            ("an administrator", administrator, vec![live, draft]),
        ] {
            let (found, types) = on(site, async {
                let visibility = app
                    .state
                    .items()
                    .search_visibility(&viewer, &[LIVE_STAGE_ID])
                    .await;
                let search = app.state.search();
                (
                    search
                        .search_unrecorded(&seed.stamp, &visibility, 50, 0)
                        .await
                        .expect("search"),
                    search
                        .filterable_types(&seed.stamp, &visibility)
                        .await
                        .expect("types"),
                )
            })
            .await;
            let mut got: Vec<Uuid> = found.results.iter().map(|r| r.id).collect();
            got.sort();
            assert_eq!(got, expect, "{who}: content alone");
            assert_eq!(found.total, expect.len() as i64, "{who}: the total");
            assert_eq!(types, [seed.type_of("content")], "{who}: the types");
        }
    });
}

/// The dashboard's own content panel, the count of unpublished items and the
/// model's by author listing hold content alone, for an author and for an
/// administrator; an anonymous visitor has no panel.
#[test]
fn the_dashboard_and_the_counts_hold_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let site = own_site(app).await;
        let writer = author_on(app, site).await;
        let seed = seed_of(app, (site, writer)).await;
        on(site, async {
            let state = &app.state;
            for viewer in [
                author_context(writer),
                UserContext::administrator(writer, vec!["administer site".to_string()]),
            ] {
                let who = if viewer.is_admin() {
                    "an administrator"
                } else {
                    "an author"
                };
                let panels = trovato_kernel::routes::admin_dashboard::panels(state, &viewer).await;
                let own = panels
                    .iter()
                    .find(|p| p.key == "content")
                    .unwrap_or_else(|| panic!("{who} has a content panel"));
                let text = serde_json::to_string(own).unwrap();
                only_content(&seed, &text, who, true);
                assert_eq!(own.rows.len(), 2, "{who}: {text}");
                assert_eq!(own.summary.count, Some(2), "{who}: the count: {text}");
                assert_eq!(own.summary.args["unpublished"], "1", "{who}: {text}");

                let line = trovato_kernel::routes::admin_nav::status_line(
                    trovato_kernel::routes::admin_nav::Status::Unpublished,
                    &viewer,
                    state,
                )
                .await
                .unwrap_or_else(|| panic!("{who} sees the unpublished count"));
                assert_eq!(line.message.count, Some(1), "{who}: unpublished content");
            }
            let nobody =
                trovato_kernel::routes::admin_dashboard::panels(state, &UserContext::anonymous())
                    .await;
            assert!(nobody.iter().all(|p| p.key != "content"));

            let by_author = Item::list_by_author(state.db(), writer).await.unwrap();
            let titles: Vec<&str> = by_author.iter().map(|i| i.title.as_str()).collect();
            only_content(&seed, &titles.join("\n"), "list_by_author", true);
            assert_eq!(by_author.len(), 2);
            assert_eq!(Item::count_by_author(state.db(), writer).await.unwrap(), 2);
        })
        .await;
    });
}

/// The report of images with no text alternative in rich text is about
/// content; a media item's own text alternative has its section there.
#[test]
fn the_accessibility_report_lists_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        // The report shows the newest findings alone, so these are made newer
        // than any another test leaves.
        sqlx::query("UPDATE item SET changed = 32503680000 WHERE title LIKE '%' || $1")
            .bind(&seed.stamp)
            .execute(&app.db)
            .await
            .unwrap();
        for (_, live, draft) in &seed.ids {
            for id in [live, draft] {
                sqlx::query(
                    "INSERT INTO item_accessibility (item_id, images_missing_alt) VALUES ($1, 3) \
                     ON CONFLICT (item_id) DO UPDATE SET images_missing_alt = 3",
                )
                .bind(id)
                .execute(&app.db)
                .await
                .unwrap();
            }
        }
        let cookies = admin_cookies(app).await;
        let (status, html) = get_as(app, &cookies, "/admin/reports/accessibility").await;
        assert_eq!(status, StatusCode::OK);
        only_content(&seed, &html, "the accessibility report", true);
    });
}

// -- autocomplete -------------------------------------------------------------

/// The titles the autocomplete suggests for `query` (the address after `?`).
async fn suggested(app: &TestApp, cookies: &str, query: &str) -> Vec<String> {
    let uri = format!("/api/v1/items/autocomplete?{query}");
    let (status, body) = get_as(app, cookies, &uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    let page: Value = serde_json::from_str(&body).unwrap();
    page["data"]
        .as_array()
        .unwrap_or_else(|| panic!("{uri}: {body}"))
        .iter()
        .map(|i| i["title"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// The autocomplete suggests content alone, whoever asks and whatever type
/// they name. A reference field whose declared target is a media or a tag
/// type is still answered, for a viewer who may browse that kind.
#[test]
fn the_autocomplete_suggests_content_unless_a_field_targets_another_kind() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let (writer, author_cookies) = author(app).await;
        let seed = seed_of(app, (DEFAULT_TENANT_ID, writer)).await;
        use_the_media_item(app, &seed).await;
        let admin_cookies = admin_cookies(app).await;
        let (plain, plain_cookies) =
            common::user_holding(app, "k5b_plain", &["access content"]).await;
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM user_roles WHERE user_id = $1",
                "DELETE FROM users WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(plain).execute(&db).await;
            }
        });
        let viewers = [
            ("an anonymous visitor", ""),
            ("a member", plain_cookies.as_str()),
            ("an author", author_cookies.as_str()),
            ("an administrator", admin_cookies.as_str()),
        ];
        let live = |kind: &str| vec![seed.published(kind)];
        // By the whole title: the type of profiles is every test's.
        let asked = |kind: &str| {
            format!(
                "type={}&q={}",
                seed.type_of(kind),
                seed.published(kind).replace(' ', "%20")
            )
        };
        for (who, cookies) in viewers {
            for kind in KINDS {
                let got = suggested(app, cookies, &asked(kind)).await;
                let expect = if kind == "content" {
                    live("content")
                } else {
                    Vec::new()
                };
                assert_eq!(got, expect, "{who}: type of kind {kind}, no field");
            }
        }

        // A content type with one reference field per kind.
        let holder = format!("k5b_ref_{}", &seed.stamp[seed.stamp.len() - 12..]);
        forget_types(app, vec![holder.clone()]);
        let fields: Vec<Value> = KINDS
            .iter()
            .map(|kind| {
                json!({
                    "field_name": format!("field_{kind}"),
                    "field_type": { "RecordReference": seed.type_of(kind) },
                    "label": kind,
                })
            })
            .collect();
        app.state
            .content_types()
            .replace(&holder, &holder, None, json!({ "fields": fields }))
            .await
            .expect("make the type");
        let ask =
            |kind: &str, field: &str| format!("{}&item_type={holder}&field={field}", asked(kind));
        for (who, cookies) in viewers {
            for kind in KINDS {
                let got = suggested(app, cookies, &ask(kind, &format!("field_{kind}"))).await;
                let expect = match (kind, who) {
                    ("content", _) => live(kind),
                    // `access media overview` browses media, as the
                    // administrator does; seeing one used is not browsing.
                    ("media", "an author" | "an administrator") => live(kind),
                    // A translation is suggested to nobody: its original is. Nor is
                    // a profile, which no field refers to: its account is one.
                    ("translation" | "profile", _) => Vec::new(),
                    // The Kind step opens the rest to the administrator alone.
                    (_, "an administrator") => live(kind),
                    _ => Vec::new(),
                };
                assert_eq!(got, expect, "{who}: a field targeting kind {kind}");
            }
            // The field must target the type asked for.
            for field in ["field_content", "field_tag", "no_such_field"] {
                let got = suggested(app, cookies, &ask("media", field)).await;
                assert!(got.is_empty(), "{who}: media through {field}: {got:?}");
            }
        }
    });
}

// =============================================================================
// `/item/{id}` of another kind (BG11 part 5b, decision 2)
// =============================================================================

/// [`get_as`] with the address the answer redirects to.
async fn answer(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        location,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// An item that is not content has no page of its own: 404 to a visitor, an
/// author and the administrator, published or not, and the answer says
/// nothing a missing item's would not. A profile's goes to its account's page
/// for the administrator, who may see it. (The seeded comment and tag have no
/// page to redirect to: no host, no term.)
#[test]
fn an_item_of_another_kind_has_no_page() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let (_, author_cookies) = author(app).await;
        let seed = seed(app).await;
        use_the_media_item(app, &seed).await;
        let admin_cookies = admin_cookies(app).await;
        for (who, cookies) in [
            ("an anonymous visitor", ""),
            ("an author", author_cookies.as_str()),
            ("an administrator", admin_cookies.as_str()),
        ] {
            let missing = Uuid::now_v7();
            let (status, _, nothing) = answer(app, cookies, &format!("/item/{missing}")).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            for kind in seed.non_content() {
                let (live, draft) = seed.ids_of(kind);
                for id in [live, draft] {
                    let (status, location, body) =
                        answer(app, cookies, &format!("/item/{id}")).await;
                    if kind == "profile" && who == "an administrator" {
                        assert_eq!(status, StatusCode::MOVED_PERMANENTLY, "{body}");
                        assert!(location.starts_with("/user/"), "{location}");
                        continue;
                    }
                    assert_eq!(
                        (status, location.as_str()),
                        (StatusCode::NOT_FOUND, ""),
                        "{who}: a {kind} item"
                    );
                    assert!(!body.contains(&seed.stamp), "{who}: {kind} is named");
                    assert_eq!(
                        body.contains("Item not found"),
                        nothing.contains("Item not found"),
                        "{who}: {kind} answers as a missing item does"
                    );
                }
            }
            let (status, _, body) =
                answer(app, cookies, &format!("/item/{}", seed.ids_of("content").0)).await;
            assert_eq!(status, StatusCode::OK, "{who}: content keeps its page");
            assert!(body.contains(&seed.published("content")));
        }
    });
}

/// The JSON address returns a media item to whoever may see it, as before, a
/// tile item to who may open the tile screens (here the administrator alone,
/// BG15 part 13), and nobody a form item, nor a tag with no page to go to; a
/// profile's sends the administrator to the account's page.
#[test]
fn the_json_address_returns_media_and_no_other_kind() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let (_, author_cookies) = author(app).await;
        let seed = seed(app).await;
        let admin_cookies = admin_cookies(app).await;
        for (who, cookies) in [
            ("an anonymous visitor", ""),
            ("an author", author_cookies.as_str()),
            ("an administrator", admin_cookies.as_str()),
        ] {
            for kind in seed.non_content() {
                let (live, draft) = seed.ids_of(kind);
                for id in [live, draft] {
                    let (status, _, body) =
                        answer(app, cookies, &format!("/api/v1/item/{id}")).await;
                    let manages_tiles = who == "an administrator";
                    let expect = if (kind == "media" && !cookies.is_empty())
                        || (kind == "tile" && manages_tiles)
                    {
                        StatusCode::OK
                    } else if kind == "profile" && who == "an administrator" {
                        StatusCode::MOVED_PERMANENTLY
                    } else {
                        StatusCode::NOT_FOUND
                    };
                    assert_eq!(status, expect, "{who}: a {kind} item: {body}");
                }
            }
        }
    });
}

/// The edit, delete and revision addresses of a media item keep working, and
/// a save lands on a page that is there.
#[test]
fn a_media_items_edit_delete_and_revision_pages_keep_working() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let cookies = admin_cookies(app).await;
        let (media, _) = seed.ids_of("media");
        // The seeded revision is the item's current one, as a save makes it.
        sqlx::query(
            "UPDATE item SET current_revision_id = \
             (SELECT id FROM item_revision WHERE item_id = $1) WHERE id = $1",
        )
        .bind(media)
        .execute(&app.db)
        .await
        .unwrap();
        app.state.items().invalidate(media);
        for page in ["edit", "delete", "revisions"] {
            let (status, _, body) = answer(app, &cookies, &format!("/item/{media}/{page}")).await;
            assert_eq!(status, StatusCode::OK, "{page}: {body}");
            assert!(
                !body.contains(&format!(r#"href="/item/{media}""#)),
                "{page} links to the page a media item no longer has"
            );
        }
        // With no draft ahead, the latest version is the item's own, shown
        // there: also to someone who may read the latest and not the history.
        let (_, latest_only) = common::user_holding(
            app,
            "k5b_latest",
            &[
                "access content",
                "access media overview",
                "view latest version",
            ],
        )
        .await;
        let (status, _, _) = answer(app, &latest_only, &format!("/item/{media}/revisions")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "not the history");
        for cookies in [&cookies, &latest_only] {
            let (status, _, body) = answer(app, cookies, &format!("/item/{media}/latest")).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(body.contains(&seed.published("media")), "{body}");
            assert!(body.contains("This is the current version of"), "{body}");
        }

        let (_, _, html) = answer(app, &cookies, &format!("/item/{media}/edit")).await;
        let form_id = format!("item_edit_{}", seed.type_of("media"));
        let mut fields = common::form_fields(&html, &form_id);
        for (name, value) in [("title", "k5b saved"), ("status", "1")] {
            if !fields.contains(&format!("{name}=")) {
                fields.push_str(&format!("&{name}={}", value.replace(' ', "+")));
            }
        }
        let response = app
            .request_with_cookies(
                Request::post(format!("/item/{media}/edit"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(fields))
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(status.is_redirection(), "the save: {status}");
        let (status, _, _) = answer(app, &cookies, &location).await;
        assert_eq!(status, StatusCode::OK, "the save lands on {location}");
    });
}

/// A comment's address redirects to the comment's own while the viewer may
/// read it, and is 404 to anyone who may not.
#[test]
fn a_comments_item_address_redirects_to_the_comment() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let seed = seed(app).await;
        let host = seed.ids_of("content").0;
        sqlx::query("UPDATE item SET comment_mode = 'open' WHERE id = $1")
            .bind(host)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(host);
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE host_id = $1")
                .bind(host)
                .execute(&pool)
                .await;
        });
        let mut ids = Vec::new();
        for status in [1, 0] {
            let id = app
                .state
                .items()
                .create_comment(
                    trovato_kernel::content::comment_kind::NewComment {
                        host_id: host,
                        parent_id: None,
                        subject: None,
                        body: Some(format!("k5b {}", seed.stamp)),
                        body_format: None,
                    },
                    &admin(),
                )
                .await
                .expect("comment on the item")
                .comment
                .id;
            app.state
                .items()
                .update_comment(
                    id,
                    trovato_kernel::content::comment_kind::CommentChange {
                        status: Some(status),
                        ..Default::default()
                    },
                    &admin(),
                )
                .await
                .expect("set its status");
            ids.push(id);
        }
        let cookies = admin_cookies(app).await;
        let (public, held) = (ids[0], ids[1]);
        for (who, cookies, id, seen) in [
            ("an anonymous visitor", "", public, true),
            ("an administrator", cookies.as_str(), public, true),
            ("an anonymous visitor", "", held, false),
            ("an administrator", cookies.as_str(), held, true),
        ] {
            for (from, to) in [
                (format!("/item/{id}"), format!("/comment/{id}")),
                (
                    format!("/api/v1/item/{id}"),
                    format!("/api/v1/comment/{id}"),
                ),
            ] {
                let (status, location, body) = answer(app, cookies, &from).await;
                let expect = if seen {
                    (StatusCode::MOVED_PERMANENTLY, to.as_str())
                } else {
                    (StatusCode::NOT_FOUND, "")
                };
                assert_eq!((status, location.as_str()), expect, "{who}: {from}: {body}");
            }
        }
    });
}

/// A profile's address redirects to its account's page and a tag's to the
/// term's own page, for a viewer who may see the item (the administrator,
/// until the kinds have rules of their own); 404 to anyone else.
#[test]
fn a_profiles_and_a_tags_item_address_redirect_to_their_pages() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let (writer, author_cookies) = author(app).await;
        let seed = seed_of(app, (DEFAULT_TENANT_ID, writer)).await;
        let cookies = admin_cookies(app).await;

        // A term of the tag item's id, in a category a route lists.
        let (tag, _) = seed.ids_of("tag");
        let category = format!("k5bc{}", &seed.stamp[seed.stamp.len() - 12..]);
        sqlx::query("INSERT INTO category (id, label, hierarchy, weight) VALUES ($1, $1, 0, 0)")
            .bind(&category)
            .execute(&app.db)
            .await
            .expect("make a category");
        let pool = app.db.clone();
        let owned = category.clone();
        common::defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE category_id = $1",
                "DELETE FROM category WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
            }
        });
        let slug = format!("slug-{category}");
        // The term is the tag item itself since BG11 part 13: it is put in
        // the category, with its slug, unpublished, so that only the
        // administrator may see it (a published tag is everyone's to see).
        sqlx::query(
            "UPDATE item SET category_id = $2, status = 0, \
             fields = fields || jsonb_build_object('slug', $3::text) WHERE id = $1",
        )
        .bind(tag)
        .bind(&category)
        .bind(&slug)
        .execute(&app.db)
        .await
        .expect("make the term");

        // Without a route, the term has no page of its own: its address goes
        // to its category's page, the category's tag list, for the
        // administrator, who may open it (BG11 part 13). Anyone else learns
        // nothing.
        app.ensure_plugin_enabled("trovato_categories").await;
        let (status, location, _) = answer(app, &cookies, &format!("/item/{tag}")).await;
        assert_eq!(
            (status, location.as_str()),
            (
                StatusCode::MOVED_PERMANENTLY,
                format!("/admin/structure/categories/{category}/tags").as_str()
            ),
            "a term with no page"
        );
        for (who, cookies) in [("a visitor", ""), ("its author", author_cookies.as_str())] {
            let (status, location, _) = answer(app, cookies, &format!("/item/{tag}")).await;
            assert_eq!(
                (status, location.as_str()),
                (StatusCode::NOT_FOUND, ""),
                "{who} learns nothing of a term with no page"
            );
        }

        let query_id = format!("k5b_tag_{}", seed.stamp);
        let mut query = gather_over_stamp(&seed, &query_id, None);
        query.display.routes = serde_json::from_value(json!([{
            "path": format!("/{category}/{{slug}}"),
            "params": [{ "segment": "slug", "param": "topic", "tag_category": category }]
        }]))
        .expect("a route");
        register(app, &query).await;

        let (profile, _) = seed.ids_of("profile");
        let term_page = format!("/{category}/{slug}");
        let profile_page = format!("/user/{writer}");
        for (from, to) in [
            (format!("/item/{tag}"), &term_page),
            (format!("/api/v1/item/{tag}"), &term_page),
            (format!("/item/{profile}"), &profile_page),
            (format!("/api/v1/item/{profile}"), &profile_page),
        ] {
            let (status, location, _) = answer(app, &cookies, &from).await;
            assert_eq!(
                (status, location.as_str()),
                (StatusCode::MOVED_PERMANENTLY, to.as_str()),
                "the administrator"
            );
            for (who, cookies) in [("a visitor", ""), ("its author", author_cookies.as_str())] {
                let (status, location, _) = answer(app, cookies, &from).await;
                if who == "its author" && *to == profile_page {
                    // Their own profile is at their own page.
                    assert_eq!(
                        (status, location.as_str()),
                        (StatusCode::MOVED_PERMANENTLY, to.as_str()),
                        "{who}"
                    );
                    continue;
                }
                assert_eq!(
                    (status, location.as_str()),
                    (StatusCode::NOT_FOUND, ""),
                    "{who} learns nothing of {to}"
                );
            }
        }

        // An alias written straight to the table that names another host is
        // not followed off the site.
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created) \
             VALUES ($1, $2, '//evil.example' || $2, 'en', $3, 1)",
        )
        .bind(Uuid::now_v7())
        .bind(&term_page)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("store the alias");
        let (pool, owned) = (app.db.clone(), term_page.clone());
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                .bind(&owned)
                .execute(&pool)
                .await;
        });
        for from in [format!("/item/{tag}"), format!("/api/v1/item/{tag}")] {
            let (status, location, _) = answer(app, &cookies, &from).await;
            assert_eq!(
                (status, location.as_str()),
                (StatusCode::NOT_FOUND, ""),
                "{from}"
            );
        }
    });
}

/// A logged miss on another kind's address stays logged: the page is still
/// not there. Content's is cleared once the item is.
#[test]
fn a_logged_miss_on_another_kinds_address_is_not_resolved() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let seed = seed(app).await;
        let paths: Vec<String> = seed
            .ids
            .iter()
            .map(|(_, live, _)| format!("/item/{live}"))
            .collect();
        for path in &paths {
            sqlx::query(
                "INSERT INTO not_found_log (path, language, first_seen, last_seen) \
                 VALUES ($1, 'en', 1, 1)",
            )
            .bind(path)
            .execute(&app.db)
            .await
            .expect("log a miss");
        }
        let (pool, owned) = (app.db.clone(), paths.clone());
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM not_found_log WHERE path = ANY($1)")
                .bind(&owned)
                .execute(&pool)
                .await;
        });
        trovato_kernel::middleware::not_found_log::clear_resolved_among(&app.db, false, &paths)
            .await
            .expect("clear what resolves");
        let mut left: Vec<String> =
            sqlx::query_scalar("SELECT path FROM not_found_log WHERE path = ANY($1)")
                .bind(&paths)
                .fetch_all(&app.db)
                .await
                .unwrap();
        left.sort();
        let mut expect: Vec<String> = seed
            .non_content()
            .map(|kind| format!("/item/{}", seed.ids_of(kind).0))
            .collect();
        expect.sort();
        assert_eq!(left, expect);
    });
}

// =============================================================================
// Stages (BG11 part 5b, decision 7)
// =============================================================================

fn update(title: Option<&str>, stage_id: Option<Uuid>) -> trovato_kernel::models::UpdateItem {
    trovato_kernel::models::UpdateItem {
        title: title.map(String::from),
        status: None,
        promote: None,
        sticky: None,
        fields: None,
        log: None,
        stage_id,
        author_id: None,
        created: None,
    }
}

/// The one refusal, whatever the way of saving.
fn live_only(kind: &str) -> String {
    format!("{kind} items are Live only: a {kind} item cannot be saved in a stage or moved to one")
}

/// Only content is saved in a stage or moved to one. Every other kind is
/// refused with a message that names it, and nothing is written; a media
/// item's keeps the words it had.
#[test]
fn a_stage_takes_content_only() {
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let stage = common::create_test_stage(app, "k5b").await;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM stage_item_revision WHERE stage_id = $1",
                "DELETE FROM item WHERE stage_id = $1",
                "DELETE FROM stage_config WHERE tag_id = $1",
                "DELETE FROM category_tag WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(stage).execute(&pool).await;
            }
        });
        let seed = seed(app).await;
        let items = app.state.items();
        // A comment item is one on a host, which stays on Live here.
        let host = insert_item_of(
            &app.db,
            (DEFAULT_TENANT_ID, Uuid::nil()),
            seed.type_of("content"),
            "k5b host",
            1,
            0,
        )
        .await;
        sqlx::query("UPDATE item SET comment_mode = 'open' WHERE id = $1")
            .bind(host)
            .execute(&app.db)
            .await
            .unwrap();
        let comment = items
            .create_comment(
                trovato_kernel::content::comment_kind::NewComment {
                    host_id: host,
                    parent_id: None,
                    subject: None,
                    body: Some("k5b in a stage".to_string()),
                    body_format: None,
                },
                &admin(),
            )
            .await
            .expect("comment on the host")
            .comment
            .id;
        for kind in KINDS {
            let live = match kind {
                "comment" => comment,
                _ => seed.ids_of(kind).0,
            };
            let edit = items
                .update_in_stage(live, update(Some("staged"), None), stage, &admin())
                .await;
            let moved = items
                .update(live, update(None, Some(stage)), &admin())
                .await;
            let created = items
                .create(
                    trovato_kernel::models::CreateItem {
                        item_type: seed.type_of(kind).to_string(),
                        title: format!("STAGED {kind} {}", seed.stamp),
                        author_id: Uuid::nil(),
                        status: Some(1),
                        promote: Some(0),
                        sticky: Some(0),
                        fields: Some(json!({})),
                        stage_id: Some(stage),
                        language: Some("en".to_string()),
                        log: None,
                    },
                    &admin(),
                )
                .await;
            if kind == "content" {
                edit.expect("content is edited in a stage");
                moved.expect("content is moved to a stage");
                created.expect("content is made in a stage");
                continue;
            }
            if kind == "translation" {
                // No door for items finds one.
                assert!(edit.expect("asked").is_none() && moved.expect("asked").is_none());
                created.expect_err(kind);
                continue;
            }
            let mut refusals = vec![
                ("an edit", edit.map(|_| ()).expect_err(kind)),
                ("a move", moved.map(|_| ()).expect_err(kind)),
            ];
            let created = created.map(|_| ()).expect_err(kind);
            // A comment is refused before its stage: it names no host. And a
            // profile: it is made with its account alone.
            if kind != "comment" && kind != "profile" {
                refusals.push(("a create", created));
            }
            for (what, error) in refusals {
                let text = format!("{error:#}");
                assert_eq!(text, live_only(kind), "{what}");
            }
            let (row, pending, made): (Uuid, i64, i64) = sqlx::query_as(
                "SELECT stage_id, \
                 (SELECT COUNT(*) FROM stage_item_revision WHERE item_id = $1), \
                 (SELECT COUNT(*) FROM item WHERE type = $2 AND stage_id = $3) \
                 FROM item WHERE id = $1",
            )
            .bind(live)
            .bind(seed.type_of(kind))
            .bind(stage)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert_eq!(
                (row, pending, made),
                (LIVE_STAGE_ID, 0, 0),
                "{kind}: nothing was written"
            );
        }
    });
}

/// `save-item` called by an administrator's plugin: the host's answer code.
async fn plugin_saves(app: &TestApp, payload: &Value) -> i32 {
    let engine = wasmtime::Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: wasmtime::Linker<trovato_kernel::plugin::PluginState> =
        wasmtime::Linker::new(&engine);
    trovato_kernel::host::register_all(&mut linker).unwrap();
    let probe = QUERY_ITEMS_PROBE.replace("query-items", "save-item");
    let module = wasmtime::Module::new(&engine, probe).unwrap();
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new());
    services.set_item_service(app.state.items());
    let state = trovato_kernel::plugin::PluginState::with_db_policy(
        RequestState::new(admin(), services),
        "item_probe".to_string(),
        Arc::new(trovato_kernel::plugin::DbPolicy::default()),
        trovato_kernel::plugin::limits::ResourceLimits::default(),
    );
    let mut store = wasmtime::Store::new(&engine, state);
    let instance = linker.instantiate_async(&mut store, &module).await.unwrap();
    let memory = instance.get_memory(&mut store, "memory").unwrap();
    let payload = payload.to_string();
    memory.write(&mut store, 0, payload.as_bytes()).unwrap();
    let run = instance
        .get_typed_func::<i32, i32>(&mut store, "run")
        .unwrap();
    run.call_async(&mut store, payload.len() as i32)
        .await
        .unwrap()
}

/// The refusal reaches whoever saved, by the tool behind the forms, the API
/// and MCP, on both edit forms, over JSON and from a plugin; and a refused
/// save changes nothing, the retention window that comes with it included.
#[test]
fn every_way_to_save_says_an_item_is_live_only() {
    use trovato_kernel::tools::{Channel, Mode, Principal, ToolError};
    run_test(async {
        KIND_REGISTRY.hold_shared().await;
        let app = shared_app().await;
        let stage = common::create_test_stage(app, "k5b").await;
        let machine_name: String =
            sqlx::query_scalar("SELECT machine_name FROM stage_config WHERE tag_id = $1")
                .bind(stage)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM stage_config WHERE tag_id = $1",
                "DELETE FROM category_tag WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(stage).execute(&pool).await;
            }
        });
        let seed = seed(app).await;
        let cookies = admin_cookies(app).await;
        let user: Uuid = sqlx::query_scalar(
            "SELECT id FROM users WHERE name LIKE 'k5a_adm%' ORDER BY created DESC, id DESC LIMIT 1",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();

        for kind in ["media", "tag"] {
            let (id, _) = seed.ids_of(kind);
            // The tool: an edit in the stage, and a move that asks for a new
            // retention window with it.
            for input in [
                json!({ "id": id, "title": "staged", "write_stage": stage }),
                json!({ "id": id, "stage_id": stage, "retention_days": 30 }),
            ] {
                let refused = trovato_kernel::tools::invoke(
                    &app.state,
                    &Principal::session(user),
                    Channel::Api,
                    "item_update",
                    input.clone(),
                    Mode::Execute,
                )
                .await
                .map(|out| out.into_value());
                match refused {
                    Err(ToolError::Conflict { message, .. }) => {
                        assert_eq!(message, live_only(kind), "{input}");
                    }
                    other => panic!("{kind}: {input}: {other:?}"),
                }
            }
            let code = plugin_saves(app, &json!({ "id": id, "stage": machine_name })).await;
            assert_eq!(
                code,
                trovato_sdk::host_errors::ERR_ITEM_INVALID_FIELDS,
                "{kind}: a plugin"
            );
        }

        // The forms and the JSON body save in the stage the session is in.
        let (media, _) = seed.ids_of("media");
        let form_id = format!("item_edit_{}", seed.type_of("media"));
        let mut posts = Vec::new();
        for page in [
            format!("/item/{media}/edit"),
            format!("/admin/content/{media}/edit"),
        ] {
            let (status, _, html) = answer(app, &cookies, &page).await;
            assert_eq!(status, StatusCode::OK, "{page}: {html}");
            let mut fields = common::form_fields(&html, &form_id);
            if !fields.contains("title=") {
                fields.push_str("&title=staged");
            }
            posts.push((page, "application/x-www-form-urlencoded", fields));
        }
        let (_, _, html) = answer(app, &cookies, "/user/profile").await;
        let at = html.find("csrf-token").expect("the page's token");
        let token = html[at..]
            .split("content=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap()
            .to_string();
        let switch = Request::post("/admin/stage/switch")
            .header("content-type", "application/json")
            .header("x-csrf-token", &token)
            .body(Body::from(json!({ "stage_id": stage }).to_string()))
            .unwrap();
        let switched = app.request_with_cookies(switch, &cookies).await.status();
        assert_eq!(switched, StatusCode::OK, "the session is in the stage");
        let (_, _, html) = answer(app, &cookies, "/user/profile").await;
        let at = html.find("csrf-token").expect("the page's token");
        let token = html[at..]
            .split("content=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap()
            .to_string();
        posts.push((
            format!("/item/{media}/edit"),
            "application/json",
            json!({ "title": "staged" }).to_string(),
        ));
        for (page, content_type, body) in posts {
            let request = Request::post(&page)
                .header("content-type", content_type)
                .header("x-csrf-token", &token)
                .body(Body::from(body))
                .unwrap();
            let response = app.request_with_cookies(request, &cookies).await;
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
                .await
                .unwrap();
            let text = String::from_utf8_lossy(&bytes).into_owned();
            assert!(
                status.is_client_error() || status == StatusCode::OK,
                "{page} as {content_type}: {status}: {text}"
            );
            assert!(
                text.contains(&live_only("media")),
                "{page} as {content_type}: {status}: {text}"
            );
        }

        for kind in ["media", "tag"] {
            let (title, on, window, pending): (String, Uuid, Option<i32>, i64) = sqlx::query_as(
                "SELECT title, stage_id, retention_days, \
                 (SELECT COUNT(*) FROM stage_item_revision WHERE item_id = $1) \
                 FROM item WHERE id = $1",
            )
            .bind(seed.ids_of(kind).0)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert_eq!(
                (title, on, window, pending),
                (seed.published(kind), LIVE_STAGE_ID, None, 0),
                "{kind}: nothing was written"
            );
        }
    });
}
